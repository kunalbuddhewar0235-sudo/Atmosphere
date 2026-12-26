//! Single-host-thread cooperative FIFO scheduling for Rust guest processes.
//!
//! This is a bounded round-robin execution policy, not Horizon KScheduler.
//! It deliberately omits priority selection, affinity enforcement, timer
//! preemption, timeout queues and parallel guest execution. Nonzero SVCs are
//! surfaced or dispatched only through the verified Rust SVC registry.

use std::collections::{BTreeMap, VecDeque};

use crate::a64_block_cache::{A64BlockCache, BasicBlockCacheStats};
use crate::a64_cpu::{A64Cpu, CpuExit};
use crate::guest_process::{
    GuestProcessError, GuestProcessSession, GuestProcessState, GuestThreadStartError,
    GuestThreadState,
};
use crate::guest_gpu_memory_map::GuestGpuMemoryMap;
use crate::maxwell_command_processor::MaxwellCommandProcessorState;
use crate::horizon_svc::{
    make_guest_svc_context, GuestSvcDisposition, GuestSvcDispatcher, GuestSvcResult, HorizonSvcId,
    HorizonThreadSvcResult, HorizonMemorySvcResult, GuestThreadSvcRuntime,
};
use crate::guest_sync_runtime::GuestSyncRuntime;
use crate::guest_sync_abi::{GuestSyncSvcAbi, HorizonSyncSvcId};
use crate::horizon_ipc::GuestIpcRuntime;
use crate::guest_memory::{
    MemoryError, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_PERMISSION_LOCKED,
};

/// Bound queue-maintenance work performed before a guest execution slice.
pub const MAX_READY_QUEUE_ENTRIES_VISITED_PER_TURN: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GuestSchedulerDisposition {
    Idle = 0,
    InvalidBudget = 1,
    ProcessNotReady = 2,
    ProcessStopped = 3,
    ProcessFaulted = 4,
    SliceBudgetYield = 5,
    KernelServiceBoundary = 6,
    ServiceHandled = 7,
    ServiceRejected = 8,
    ThreadBlocked = 9,
    ThreadExited = 10,
    QueueMaintenancePending = 11,
    QueueAdmissionFailed = 12,
    InvariantFailure = 13,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueResult {
    Queued,
    Duplicate,
    ProcessNotReady,
    ThreadNotFound,
    ThreadNotReady,
    AllocationFailure,
    TicketExhausted,
    RollbackFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestSchedulerStep {
    pub disposition: GuestSchedulerDisposition,
    pub thread_id: u64,
    pub cpu_exit: Option<CpuExit>,
    pub svc_result: Option<GuestSvcResult>,
    pub requeued: bool,
}

impl GuestSchedulerStep {
    fn new(
        disposition: GuestSchedulerDisposition,
        thread_id: u64,
        cpu_exit: Option<CpuExit>,
        svc_result: Option<GuestSvcResult>,
        requeued: bool,
    ) -> Self {
        Self {
            disposition,
            thread_id,
            cpu_exit,
            svc_result,
            requeued,
        }
    }

    fn idle(disposition: GuestSchedulerDisposition) -> Self {
        Self::new(disposition, 0, None, None, false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QueueEntry {
    thread_id: u64,
    thread_incarnation: u64,
    ticket: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveEntry {
    thread_incarnation: u64,
    ticket: u64,
}

/// One cooperative scheduler belongs to one GuestProcessSession.
///
/// The ticket map provides O(log n) duplicate checks and invalidates cancelled
/// FIFO entries without shifting the queue. Thread incarnations ensure that a
/// removed thread ID cannot accidentally authorize a newer thread to consume
/// an older queued entry. A scheduler reset is automatic when the process
/// lifecycle generation changes.
pub struct GuestRoundRobinScheduler {
    ready: VecDeque<QueueEntry>,
    active: BTreeMap<u64, ActiveEntry>,
    cpus: BTreeMap<u64, (u64, A64Cpu)>,
    block_cache: A64BlockCache,
    next_ticket: u64,
    observed_lifecycle_generation: u64,
    last_running_thread: Option<(u64, u64)>,
}

impl Default for GuestRoundRobinScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestRoundRobinScheduler {
    pub fn new() -> Self {
        Self {
            ready: VecDeque::new(),
            active: BTreeMap::new(),
            cpus: BTreeMap::new(),
            block_cache: A64BlockCache::new(),
            next_ticket: 1,
            observed_lifecycle_generation: 0,
            last_running_thread: None,
        }
    }

    /// Return live basic-block cache and ARM64 JIT telemetry counters.
    pub fn block_cache_stats(&self) -> BasicBlockCacheStats {
        self.block_cache.stats()
    }

    /// Admit exactly one Ready thread at the FIFO tail.
    pub fn enqueue_ready_thread(
        &mut self,
        process: &GuestProcessSession,
        thread_id: u64,
    ) -> EnqueueResult {
        self.synchronize_lifecycle_generation(process);

        if process.state() != GuestProcessState::Ready {
            return EnqueueResult::ProcessNotReady;
        }
        let Some(record) = process.thread(thread_id) else {
            return EnqueueResult::ThreadNotFound;
        };
        if record.state != GuestThreadState::Ready {
            return EnqueueResult::ThreadNotReady;
        }

        if let Some(existing) = self.active.get(&thread_id).copied() {
            if existing.thread_incarnation == record.incarnation {
                return EnqueueResult::Duplicate;
            }
            // The ID was removed and reused. Retire the old ticket; its
            // physical queue entry will be skipped when it reaches the head.
            self.active.remove(&thread_id);
        }

        if self.ready.try_reserve(1).is_err() {
            return EnqueueResult::AllocationFailure;
        }
        let Some(ticket) = self.allocate_ticket() else {
            return EnqueueResult::TicketExhausted;
        };
        self.ready.push_back(QueueEntry {
            thread_id,
            thread_incarnation: record.incarnation,
            ticket,
        });
        self.active.insert(
            thread_id,
            ActiveEntry {
                thread_incarnation: record.incarnation,
                ticket,
            },
        );
        EnqueueResult::Queued
    }

    /// Atomically wake a blocked thread and admit it to the ready FIFO.
    /// If allocation or ticket reservation fails, restore Blocked state so the
    /// process never advertises a Ready thread that the scheduler cannot run.
    pub fn wake_blocked_thread(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
    ) -> EnqueueResult {
        self.synchronize_lifecycle_generation(process);
        if process.state() != GuestProcessState::Ready {
            return EnqueueResult::ProcessNotReady;
        }
        match process.resume_thread(thread_id) {
            Ok(()) => {}
            Err(GuestProcessError::ThreadNotFound) => return EnqueueResult::ThreadNotFound,
            Err(GuestProcessError::InvalidThreadState) => return EnqueueResult::ThreadNotReady,
            Err(_) => return EnqueueResult::ProcessNotReady,
        }

        let admission = self.enqueue_ready_thread(process, thread_id);
        if matches!(admission, EnqueueResult::Queued | EnqueueResult::Duplicate) {
            return admission;
        }
        if process.rollback_resumed_thread(thread_id).is_err() {
            return EnqueueResult::RollbackFailed;
        }
        admission
    }

    /// Cancel active membership. The physical FIFO entry becomes a tombstone
    /// and is removed incrementally by a later scheduler turn.
    pub fn cancel_ready_thread(&mut self, thread_id: u64) -> bool {
        self.active.remove(&thread_id).is_some()
    }

    pub fn contains(&self, thread_id: u64) -> bool {
        self.active.contains_key(&thread_id)
    }

    /// Number of currently active, admitted thread IDs.
    pub fn pending_thread_count(&self) -> usize {
        self.active.len()
    }

    /// Includes stale ticket tombstones awaiting incremental removal.
    pub fn ready_queue_entry_count(&self) -> usize {
        self.ready.len()
    }

    /// Run at most one bounded interpreter slice without interpreting SVCs.
    /// A real SVC is returned to the caller as a kernel-service boundary and
    /// the thread is not automatically requeued.
    pub fn run_next_slice(
        &mut self,
        process: &mut GuestProcessSession,
        instruction_budget: u64,
    ) -> GuestSchedulerStep {
        self.run_next_slice_internal(
            process, instruction_budget, None, false, None, None, None, None, None,
        )
    }

    /// Dispatch only services registered in the generic verified registry.
    /// Process-scoped StartThread is not intercepted on this path.
    pub fn run_next_slice_with_services(
        &mut self,
        process: &mut GuestProcessSession,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
    ) -> GuestSchedulerStep {
        self.run_next_slice_internal(
            process, instruction_budget, Some(dispatcher), false, None, None, None, None, None,
        )
    }

    /// Dispatch process-scoped SVCs that require mutable session state.
    /// A newly-started thread is admitted before the caller is requeued.
    pub fn run_next_slice_with_process_services(
        &mut self,
        process: &mut GuestProcessSession,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
    ) -> GuestSchedulerStep {
        self.run_next_slice_internal(
            process, instruction_budget, Some(dispatcher), true, None, None, None, None, None,
        )
    }

    /// Run with process-scoped thread services, including transactional
    /// CreateThread (0x08) and StartThread (0x09). The runtime owns the
    /// authenticated NPDM policy, secure entropy provider and process resource
    /// manager for this one process.
    pub fn run_next_slice_with_thread_services(
        &mut self,
        process: &mut GuestProcessSession,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
        thread_services: &mut GuestThreadSvcRuntime<'_>,
    ) -> GuestSchedulerStep {
        self.run_next_slice_internal(
            process,
            instruction_budget,
            Some(dispatcher),
            true,
            Some(thread_services),
            None,
            None,
            None,
            None,
        )
    }

    /// Run with the Rust synchronization-object runtime. Event SVCs are
    /// intercepted before the generic verified dispatcher; unsupported sync
    /// SVCs continue through the registered dispatcher.
    pub fn run_next_slice_with_sync_services(
        &mut self,
        process: &mut GuestProcessSession,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
        sync_services: &mut GuestSyncRuntime,
    ) -> GuestSchedulerStep {
        self.run_next_slice_internal(
            process,
            instruction_budget,
            Some(dispatcher),
            false,
            None,
            Some(sync_services),
            None,
            None,
            None,
        )
    }

    /// Run with process-scoped SVC dispatch and synchronization services,
    /// without requiring authenticated CreateThread resource policy. This is
    /// used by the bounded static-ELF process runtime; CreateThread remains
    /// fail-closed unless a verified GuestThreadSvcRuntime is supplied.
    pub fn run_next_slice_with_process_and_sync_services(
        &mut self,
        process: &mut GuestProcessSession,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
        sync_services: &mut GuestSyncRuntime,
    ) -> GuestSchedulerStep {
        self.run_next_slice_internal(
            process,
            instruction_budget,
            Some(dispatcher),
            true,
            None,
            Some(sync_services),
            None,
            None,
            None,
        )
    }

    /// Combined process/thread and synchronization dispatch. This keeps
    /// CreateThread/StartThread and event-handle services available to the
    /// same guest process execution loop.
    pub fn run_next_slice_with_thread_and_sync_services(
        &mut self,
        process: &mut GuestProcessSession,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
        thread_services: &mut GuestThreadSvcRuntime<'_>,
        sync_services: &mut GuestSyncRuntime,
    ) -> GuestSchedulerStep {
        self.run_next_slice_internal(
            process,
            instruction_budget,
            Some(dispatcher),
            true,
            Some(thread_services),
            Some(sync_services),
            None,
            None,
            None,
        )
    }

    /// Guest execution with authenticated thread creation, synchronization,
    /// named-port/CMIF IPC, shared-memory SVCs and guest HID publication.
    // This integration entry point binds all independent guest execution services to one turn.
    #[allow(clippy::too_many_arguments)]
    pub fn run_next_slice_with_thread_sync_and_ipc_services(
        &mut self,
        process: &mut GuestProcessSession,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
        thread_services: &mut GuestThreadSvcRuntime<'_>,
        sync_services: &mut GuestSyncRuntime,
        ipc_services: &mut GuestIpcRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
    ) -> GuestSchedulerStep {
        self.run_next_slice_internal(
            process,
            instruction_budget,
            Some(dispatcher),
            true,
            Some(thread_services),
            Some(sync_services),
            Some(ipc_services),
            Some(gpu_memory_map),
            Some(maxwell),
        )
    }

    // Internal scheduler fan-in preserves explicit optional service ownership and dispatch order.
    #[allow(clippy::too_many_arguments)]
    fn run_next_slice_internal(
        &mut self,
        process: &mut GuestProcessSession,
        instruction_budget: u64,
        dispatcher: Option<&GuestSvcDispatcher>,
        process_services: bool,
        thread_services: Option<&mut GuestThreadSvcRuntime<'_>>,
        sync_services: Option<&mut GuestSyncRuntime>,
        ipc_services: Option<&mut GuestIpcRuntime>,
        ipc_gpu_memory_map: Option<&mut GuestGpuMemoryMap>,
        ipc_maxwell: Option<&mut MaxwellCommandProcessorState>,
    ) -> GuestSchedulerStep {
        let mut thread_services = thread_services;
        let mut sync_services = sync_services;
        let mut ipc_services = ipc_services;
        let mut ipc_gpu_memory_map = ipc_gpu_memory_map;
        let mut ipc_maxwell = ipc_maxwell;
        self.synchronize_lifecycle_generation(process);

        if instruction_budget == 0 {
            return GuestSchedulerStep::idle(GuestSchedulerDisposition::InvalidBudget);
        }

        match process.state() {
            GuestProcessState::Stopped => {
                if let Some(runtime) = thread_services.as_deref_mut() {
                    if runtime.retire_terminal_process_resources(process).is_err() {
                        self.clear_all();
                        return GuestSchedulerStep::idle(GuestSchedulerDisposition::InvariantFailure);
                    }
                }
                if let Some(runtime) = sync_services.as_deref_mut() {
                    runtime.notify_terminal_threads(process);
                }
                self.clear_all();
                return GuestSchedulerStep::idle(GuestSchedulerDisposition::ProcessStopped);
            }
            GuestProcessState::Faulted => {
                if let Some(runtime) = thread_services.as_deref_mut() {
                    if runtime.retire_terminal_process_resources(process).is_err() {
                        self.clear_all();
                        return GuestSchedulerStep::idle(GuestSchedulerDisposition::InvariantFailure);
                    }
                }
                if let Some(runtime) = sync_services.as_deref_mut() {
                    runtime.notify_terminal_threads(process);
                }
                self.clear_all();
                return GuestSchedulerStep::idle(GuestSchedulerDisposition::ProcessFaulted);
            }
            GuestProcessState::Ready => {}
            GuestProcessState::Empty
            | GuestProcessState::Created
            | GuestProcessState::Loading
            | GuestProcessState::Running
            | GuestProcessState::Stopping => {
                self.clear_all();
                return GuestSchedulerStep::idle(GuestSchedulerDisposition::ProcessNotReady);
            }
        }

        if let Some(runtime) = sync_services.as_deref_mut() {
            if let Err(disposition) = self.drain_sync_completions(process, runtime) {
                return GuestSchedulerStep::idle(disposition);
            }
        }

        let candidates_at_turn_start = self.active.len();
        let mut active_entries_processed = 0usize;
        let mut queue_entries_visited = 0usize;

        while !self.ready.is_empty() {
            if queue_entries_visited >= MAX_READY_QUEUE_ENTRIES_VISITED_PER_TURN {
                return GuestSchedulerStep::idle(
                    GuestSchedulerDisposition::QueueMaintenancePending,
                );
            }

            let Some(entry) = self.ready.pop_front() else {
                break;
            };
            queue_entries_visited += 1;

            let Some(active) = self.active.get(&entry.thread_id).copied() else {
                continue;
            };
            if active.ticket != entry.ticket
                || active.thread_incarnation != entry.thread_incarnation
            {
                continue;
            }
            // Entries admitted by an earlier turn are the only candidates
            // eligible now. Preserve any later ticket without running it twice.
            if active_entries_processed >= candidates_at_turn_start {
                self.ready.push_front(entry);
                break;
            }
            self.active.remove(&entry.thread_id);
            active_entries_processed += 1;

            let Some(record) = process.thread(entry.thread_id).cloned() else {
                self.remove_cpu_if_incarnation(
                    entry.thread_id,
                    entry.thread_incarnation,
                );
                continue;
            };
            if record.incarnation != entry.thread_incarnation
                || record.state != GuestThreadState::Ready
            {
                self.remove_cpu_if_incarnation(
                    entry.thread_id,
                    entry.thread_incarnation,
                );
                continue;
            }

            if !process.has_address_space()
                || process.start_thread(entry.thread_id).is_err()
            {
                return GuestSchedulerStep::new(
                    GuestSchedulerDisposition::InvariantFailure,
                    entry.thread_id,
                    None,
                    None,
                    false,
                );
            }

            // Model one synchronous guest execution slot. Switching between
            // thread incarnations clears the prior local exclusive monitor;
            // consecutive slices of the same thread retain its interpreter
            // state and monitor until a switch or SVC boundary.
            let running_key = (entry.thread_id, entry.thread_incarnation);
            if self.last_running_thread != Some(running_key) {
                if let Some((previous_id, previous_incarnation)) =
                    self.last_running_thread
                {
                    if let Some((incarnation, cpu)) = self.cpus.get_mut(&previous_id) {
                        if *incarnation == previous_incarnation {
                            cpu.clear_exclusive_state();
                        }
                    }
                }
            }
            self.last_running_thread = Some(running_key);

            let (mut cpu_state, cpu_exit) = {
                let cpu_entry = self
                    .cpus
                    .entry(entry.thread_id)
                    .or_insert_with(|| (entry.thread_incarnation, A64Cpu::default()));
                if cpu_entry.0 != entry.thread_incarnation {
                    *cpu_entry = (entry.thread_incarnation, A64Cpu::default());
                }
                cpu_entry.1.state = record.context.clone();

                let Some(memory) = process.address_space_mut() else {
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::InvariantFailure,
                        entry.thread_id,
                        None,
                        None,
                        false,
                    );
                };
                let exit = self
                    .block_cache
                    .run_slice(&mut cpu_entry.1, memory, instruction_budget);
                (cpu_entry.1.state.clone(), exit)
            };

            let pending_svc_context =
                make_guest_svc_context(&cpu_exit, entry.thread_id, &cpu_state);

            if let Some((incarnation, cpu)) = self.cpus.get_mut(&entry.thread_id) {
                if *incarnation == entry.thread_incarnation {
                    cpu.state = cpu_state.clone();
                    if matches!(cpu_exit, CpuExit::SupervisorCall { .. }) {
                        cpu.clear_exclusive_state();
                    }
                }
            }

            if process
                .save_thread_exit(entry.thread_id, cpu_state.clone(), cpu_exit.clone())
                .is_err()
            {
                return GuestSchedulerStep::new(
                    GuestSchedulerDisposition::InvariantFailure,
                    entry.thread_id,
                    Some(cpu_exit),
                    None,
                    false,
                );
            }

            let mut svc_context_and_result = None;
            let mut started_thread_id = None;
            if let (Some(dispatcher), Some((svc_number, mut context))) =
                (dispatcher, pending_svc_context)
            {
                // StartThread is process-scoped: the generic registry cannot
                // capture the mutable process session, so it is reachable only
                // through the explicit process-services entry point.
                let svc_number_u32 = u32::from(svc_number);
                let ipc_result = match (
                    ipc_services.as_deref_mut(),
                    ipc_gpu_memory_map.as_deref_mut(),
                    ipc_maxwell.as_deref_mut(),
                    sync_services.as_deref_mut(),
                ) {
                    (Some(runtime), Some(gpu_memory_map), Some(maxwell), Some(sync_runtime)) => {
                        runtime.dispatch_svc(
                            process,
                            entry.thread_id,
                            svc_number_u32,
                            &mut context,
                            sync_runtime,
                            gpu_memory_map,
                            maxwell,
                        )
                    }
                    _ => None,
                };
                let sync_result = if ipc_result.is_none() {
                    sync_services.as_deref_mut().and_then(|runtime| {
                        runtime.dispatch_event_svc(process, svc_number_u32, &mut context)
                    })
                } else {
                    None
                };
                if svc_number_u32 == HorizonSyncSvcId::CloseHandle as u32
                    && sync_result.is_some()
                {
                    if let (Some(runtime), Some(sync_runtime)) = (
                        ipc_services.as_deref_mut(),
                        sync_services.as_deref_mut(),
                    ) {
                        runtime.reconcile_closed_handles(process, sync_runtime);
                    }
                }
                let result = if let Some(result) = ipc_result {
                    result
                } else if let Some(result) = sync_result {
                    result
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::SetHeapSize as u32
                {
                    // Switch SVC 0x01 ABI: X1 is the requested heap size; on
                    // success X1 is replaced with the fixed process heap base.
                    const HEAP_ALIGNMENT: u64 = 0x20_0000;
                    const MAXIMUM_HEAP_SIZE: u64 = 4 * 1024 * 1024 * 1024;
                    let requested_size = context.x[1];
                    let code = if requested_size > MAXIMUM_HEAP_SIZE
                        || !requested_size.is_multiple_of(HEAP_ALIGNMENT)
                    {
                        context.x[1] = 0;
                        HorizonMemorySvcResult::InvalidSize
                    } else {
                        match process.set_heap_size(requested_size) {
                            Ok(base) => {
                                context.x[1] = base;
                                HorizonMemorySvcResult::Success
                            }
                            Err(MemoryError::BudgetExceeded) => {
                                context.x[1] = 0;
                                HorizonMemorySvcResult::LimitReached
                            }
                            Err(MemoryError::AllocationFailure
                                | MemoryError::BackingBudgetExceeded) => {
                                context.x[1] = 0;
                                HorizonMemorySvcResult::OutOfResource
                            }
                            Err(MemoryError::OverlappingMapping
                                | MemoryError::MissingMapping
                                | MemoryError::PermissionLocked
                                | MemoryError::InvalidInput
                                | MemoryError::AddressOverflow
                                | MemoryError::PermissionDenied
                                | MemoryError::VersionExhausted
                                | MemoryError::MappingGenerationExhausted
                                | MemoryError::StaleMappingIdentity
                                | MemoryError::UnalignedProtection
                                | MemoryError::InvalidMemoryAttribute
                                | MemoryError::EmptyMapping) => {
                                context.x[1] = 0;
                                HorizonMemorySvcResult::InvalidCurrentMemory
                            }
                        }
                    };
                    context.x[0] = code as u64;
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::QueryMemory as u32
                {
                    // Atmosphère kern_svc_query_memory.cpp QueryMemory64:
                    // X0=MemoryInfo*, X1=PageInfo*, X2=address. The output
                    // layouts are 40 bytes and 4 bytes respectively.
                    const MEMORY_INFO_SIZE: usize = 40;
                    const PAGE_INFO_SIZE: usize = 4;
                    let info_pointer = context.x[0];
                    let page_pointer = context.x[1];
                    let address = context.x[2];
                    let code = if info_pointer == 0 || page_pointer == 0 {
                        HorizonMemorySvcResult::InvalidPointer
                    } else {
                        match process.address_space_mut() {
                            Some(memory) => {
                                if !memory.validate_write(info_pointer, MEMORY_INFO_SIZE)
                                    || !memory.validate_write(page_pointer, PAGE_INFO_SIZE)
                                {
                                    HorizonMemorySvcResult::InvalidPointer
                                } else {
                                    let info = memory.query_info(address);
                                    let mut encoded = [0u8; MEMORY_INFO_SIZE];
                                    encoded[0..8].copy_from_slice(&info.base_address.to_le_bytes());
                                    encoded[8..16].copy_from_slice(&info.size.to_le_bytes());
                                    encoded[16..20].copy_from_slice(&info.state.to_le_bytes());
                                    encoded[20..24].copy_from_slice(&info.attribute.to_le_bytes());
                                    encoded[24..28].copy_from_slice(&info.permission.to_le_bytes());
                                    encoded[28..32].copy_from_slice(&info.ipc_count.to_le_bytes());
                                    encoded[32..36].copy_from_slice(&info.device_count.to_le_bytes());
                                    encoded[36..40].copy_from_slice(&info.padding.to_le_bytes());
                                    let page_info_flags = 0u32.to_le_bytes();
                                    match memory.write(info_pointer, &encoded)
                                        .and_then(|()| memory.write(page_pointer, &page_info_flags))
                                    {
                                        Ok(()) => HorizonMemorySvcResult::Success,
                                        Err(MemoryError::AllocationFailure
                                            | MemoryError::BackingBudgetExceeded
                                            | MemoryError::BudgetExceeded) =>
                                            HorizonMemorySvcResult::OutOfResource,
                                        Err(_) => HorizonMemorySvcResult::InvalidPointer,
                                    }
                                }
                            }
                            None => HorizonMemorySvcResult::InvalidPointer,
                        }
                    };
                    context.x[0] = code as u64;
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::SetMemoryPermission as u32
                {
                    // Atmosphere kern_svc_memory.cpp SetMemoryPermission64:
                    // X0=address, X1=size, W2=Permission_None/Read/ReadWrite.
                    let address = context.x[0];
                    let size = context.x[1];
                    let permission = context.x[2];
                    let code = if !address.is_multiple_of(PAGE_SIZE as u64) {
                        HorizonMemorySvcResult::InvalidAddress
                    } else if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64) {
                        HorizonMemorySvcResult::InvalidSize
                    } else if address.checked_add(size).is_none_or(|end| end <= address) {
                        HorizonMemorySvcResult::InvalidCurrentMemory
                    } else {
                        let permissions = match permission {
                            0 => Some(crate::guest_memory::Permissions::default()),
                            1 => Some(crate::guest_memory::Permissions::READ),
                            3 => Some(crate::guest_memory::Permissions::READ_WRITE),
                            _ => None,
                        };
                        match permissions {
                            None => HorizonMemorySvcResult::InvalidNewMemoryPermission,
                            Some(permissions) => match usize::try_from(size) {
                                Ok(length) => match process.address_space_mut() {
                                    Some(memory) => match memory.protect(address, length, permissions) {
                                        Ok(()) => HorizonMemorySvcResult::Success,
                                        Err(MemoryError::AllocationFailure) =>
                                            HorizonMemorySvcResult::OutOfResource,
                                        Err(_) => HorizonMemorySvcResult::InvalidCurrentMemory,
                                    },
                                    None => HorizonMemorySvcResult::InvalidCurrentMemory,
                                },
                                Err(_) => HorizonMemorySvcResult::InvalidSize,
                            },
                        }
                    };
                    context.x[0] = code as u64;
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::MapMemory as u32
                {
                    // Atmosphere kern_svc_memory.cpp MapMemory64:
                    // X0=destination, X1=source, X2=size; X0 returns Result.
                    let destination = context.x[0];
                    let source = context.x[1];
                    let size = context.x[2];
                    let code = if !destination.is_multiple_of(PAGE_SIZE as u64)
                        || !source.is_multiple_of(PAGE_SIZE as u64)
                    {
                        HorizonMemorySvcResult::InvalidAddress
                    } else if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64) {
                        HorizonMemorySvcResult::InvalidSize
                    } else if destination.checked_add(size).is_none_or(|end| end <= destination)
                        || source.checked_add(size).is_none_or(|end| end <= source)
                    {
                        HorizonMemorySvcResult::InvalidCurrentMemory
                    } else {
                        match process.map_memory(destination, source, size) {
                            Ok(()) => HorizonMemorySvcResult::Success,
                            Err(MemoryError::OverlappingMapping) =>
                                HorizonMemorySvcResult::InvalidMemoryRegion,
                            Err(MemoryError::AllocationFailure
                                | MemoryError::BackingBudgetExceeded
                                | MemoryError::BudgetExceeded) =>
                                HorizonMemorySvcResult::OutOfResource,
                            Err(MemoryError::EmptyMapping
                                | MemoryError::AddressOverflow
                                | MemoryError::MissingMapping
                                | MemoryError::PermissionDenied
                                | MemoryError::InvalidInput
                                | MemoryError::VersionExhausted
                                | MemoryError::MappingGenerationExhausted
                                | MemoryError::StaleMappingIdentity
                                | MemoryError::UnalignedProtection
                                | MemoryError::PermissionLocked
                                | MemoryError::InvalidMemoryAttribute) =>
                                HorizonMemorySvcResult::InvalidCurrentMemory,
                        }
                    };
                    context.x[0] = code as u64;
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::UnmapMemory as u32
                {
                    // Atmosphere kern_svc_memory.cpp UnmapMemory64 uses the
                    // same destination/source/size register order as MapMemory.
                    let destination = context.x[0];
                    let source = context.x[1];
                    let size = context.x[2];
                    let code = if !destination.is_multiple_of(PAGE_SIZE as u64)
                        || !source.is_multiple_of(PAGE_SIZE as u64)
                    {
                        HorizonMemorySvcResult::InvalidAddress
                    } else if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64) {
                        HorizonMemorySvcResult::InvalidSize
                    } else if destination.checked_add(size).is_none_or(|end| end <= destination)
                        || source.checked_add(size).is_none_or(|end| end <= source)
                    {
                        HorizonMemorySvcResult::InvalidCurrentMemory
                    } else {
                        match process.unmap_memory(destination, source, size) {
                            Ok(()) => HorizonMemorySvcResult::Success,
                            Err(MemoryError::StaleMappingIdentity
                                | MemoryError::OverlappingMapping) =>
                                HorizonMemorySvcResult::InvalidMemoryRegion,
                            Err(MemoryError::AllocationFailure
                                | MemoryError::BackingBudgetExceeded
                                | MemoryError::BudgetExceeded) =>
                                HorizonMemorySvcResult::OutOfResource,
                            Err(MemoryError::EmptyMapping
                                | MemoryError::AddressOverflow
                                | MemoryError::MissingMapping
                                | MemoryError::PermissionDenied
                                | MemoryError::InvalidInput
                                | MemoryError::VersionExhausted
                                | MemoryError::MappingGenerationExhausted
                                | MemoryError::UnalignedProtection
                                | MemoryError::PermissionLocked
                                | MemoryError::InvalidMemoryAttribute) =>
                                HorizonMemorySvcResult::InvalidCurrentMemory,
                        }
                    };
                    context.x[0] = code as u64;
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::SetMemoryAttribute as u32
                {
                    // Atmosphere kern_svc_memory.cpp: SetMemoryAttribute64
                    // ABI x0=address, x1=size, w2=mask, w3=attribute.
                    let address = context.x[0];
                    let size = context.x[1];
                    let mask = context.x[2] as u32;
                    let attribute = context.x[3] as u32;
                    let code = if !address.is_multiple_of(PAGE_SIZE as u64) {
                        HorizonMemorySvcResult::InvalidAddress
                    } else if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64) {
                        HorizonMemorySvcResult::InvalidSize
                    } else if address.checked_add(size).is_none_or(|end| end <= address) {
                        HorizonMemorySvcResult::InvalidCurrentMemory
                    } else if (mask | attribute) != mask
                        || (mask | attribute | (MEMORY_ATTRIBUTE_UNCACHED | MEMORY_ATTRIBUTE_PERMISSION_LOCKED))
                            != (MEMORY_ATTRIBUTE_UNCACHED | MEMORY_ATTRIBUTE_PERMISSION_LOCKED)
                        || (mask & MEMORY_ATTRIBUTE_PERMISSION_LOCKED)
                            != (attribute & MEMORY_ATTRIBUTE_PERMISSION_LOCKED)
                    {
                        HorizonMemorySvcResult::InvalidCombination
                    } else {
                        match usize::try_from(size) {
                            Ok(size) => match process.address_space_mut() {
                                Some(memory) => match memory.set_memory_attribute(
                                    address, size, mask, attribute,
                                ) {
                                    Ok(()) => HorizonMemorySvcResult::Success,
                                    Err(MemoryError::MissingMapping
                                        | MemoryError::AddressOverflow) =>
                                        HorizonMemorySvcResult::InvalidCurrentMemory,
                                    Err(MemoryError::InvalidMemoryAttribute
                                        | MemoryError::PermissionLocked
                                        | MemoryError::InvalidInput) =>
                                        HorizonMemorySvcResult::InvalidCurrentMemory,
                                    Err(_) => HorizonMemorySvcResult::InvalidCurrentMemory,
                                },
                                None => HorizonMemorySvcResult::InvalidCurrentMemory,
                            },
                            Err(_) => HorizonMemorySvcResult::InvalidSize,
                        }
                    };
                    context.x[0] = code as u64;
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::CreateTransferMemory as u32
                {
                    // Atmosphère CreateTransferMemory64 ABI:
                    // X0=out handle pointer, X1=source VA, X2=size, W3=owner permission.
                    let output_pointer = context.x[0];
                    let source = context.x[1];
                    let size = context.x[2];
                    let permission = context.x[3];
                    let code = if output_pointer == 0 {
                        HorizonMemorySvcResult::InvalidPointer as u32
                    } else if !source.is_multiple_of(PAGE_SIZE as u64) || source == 0 {
                        HorizonMemorySvcResult::InvalidAddress as u32
                    } else if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64) {
                        HorizonMemorySvcResult::InvalidSize as u32
                    } else if source.checked_add(size).is_none_or(|end| end <= source) {
                        HorizonMemorySvcResult::InvalidCurrentMemory as u32
                    } else if !matches!(permission, 0 | 1 | 3) {
                        HorizonMemorySvcResult::InvalidNewMemoryPermission as u32
                    } else if !process.address_space().is_some_and(|memory| {
                        memory.validate_write(output_pointer, core::mem::size_of::<u32>())
                    }) {
                        HorizonMemorySvcResult::InvalidPointer as u32
                    } else {
                        match process.create_transfer_memory(source, size, permission as u32) {
                            Ok(handle) => {
                                let encoded_handle = handle.to_le_bytes();
                                let write_result = process.address_space_mut()
                                    .ok_or(MemoryError::MissingMapping)
                                    .and_then(|memory| memory.write(output_pointer, &encoded_handle));
                                match write_result {
                                    Ok(()) => HorizonMemorySvcResult::Success as u32,
                                    Err(MemoryError::AllocationFailure
                                        | MemoryError::BackingBudgetExceeded
                                        | MemoryError::BudgetExceeded) => {
                                        let _ = process.close_handle(handle);
                                        HorizonMemorySvcResult::OutOfResource as u32
                                    }
                                    Err(_) => {
                                        let _ = process.close_handle(handle);
                                        HorizonMemorySvcResult::InvalidPointer as u32
                                    }
                                }
                            }
                            Err(GuestProcessError::InvalidTransferMemoryPermission) =>
                                HorizonMemorySvcResult::InvalidNewMemoryPermission as u32,
                            Err(GuestProcessError::Handle(
                                crate::guest_handles::GuestHandleError::OutOfHandles,
                            )) => HorizonThreadSvcResult::OutOfHandles as u32,
                            Err(GuestProcessError::InvalidTransferMemory) =>
                                HorizonMemorySvcResult::InvalidCurrentMemory as u32,
                            Err(GuestProcessError::InvalidState) =>
                                HorizonThreadSvcResult::InvalidState as u32,
                            Err(_) => HorizonMemorySvcResult::OutOfResource as u32,
                        }
                    };
                    context.x[0] = u64::from(code);
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::MapTransferMemory as u32
                {
                    // Atmosphère MapTransferMemory64 ABI:
                    // X0=transfer handle, X1=destination VA, X2=size, W3=map permission.
                    let handle = u32::try_from(context.x[0]).ok();
                    let destination = context.x[1];
                    let size = context.x[2];
                    let permission = context.x[3];
                    let code = if !destination.is_multiple_of(PAGE_SIZE as u64) || destination == 0 {
                        HorizonMemorySvcResult::InvalidAddress as u32
                    } else if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64) {
                        HorizonMemorySvcResult::InvalidSize as u32
                    } else if destination.checked_add(size).is_none_or(|end| end <= destination) {
                        HorizonMemorySvcResult::InvalidCurrentMemory as u32
                    } else if !matches!(permission, 0 | 1 | 3) {
                        HorizonThreadSvcResult::InvalidState as u32
                    } else if let Some(handle) = handle {
                        match process.map_transfer_memory(handle, destination, size, permission as u32) {
                            Ok(_) => HorizonMemorySvcResult::Success as u32,
                            Err(GuestProcessError::InvalidTransferMemoryPermission) =>
                                HorizonThreadSvcResult::InvalidState as u32,
                            Err(GuestProcessError::Handle(
                                crate::guest_handles::GuestHandleError::OutOfHandles,
                            )) => HorizonThreadSvcResult::OutOfHandles as u32,
                            Err(GuestProcessError::Handle(_)) =>
                                HorizonThreadSvcResult::InvalidHandle as u32,
                            Err(GuestProcessError::InvalidTransferMemory) =>
                                HorizonMemorySvcResult::InvalidMemoryRegion as u32,
                            Err(GuestProcessError::InvalidState) =>
                                HorizonThreadSvcResult::InvalidState as u32,
                            Err(_) => HorizonMemorySvcResult::OutOfResource as u32,
                        }
                    } else {
                        HorizonThreadSvcResult::InvalidHandle as u32
                    };
                    context.x[0] = u64::from(code);
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::UnmapTransferMemory as u32
                {
                    // Atmosphère UnmapTransferMemory64 ABI:
                    // X0=transfer handle, X1=destination VA, X2=size.
                    let handle = u32::try_from(context.x[0]).ok();
                    let destination = context.x[1];
                    let size = context.x[2];
                    let code = if !destination.is_multiple_of(PAGE_SIZE as u64) || destination == 0 {
                        HorizonMemorySvcResult::InvalidAddress as u32
                    } else if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64) {
                        HorizonMemorySvcResult::InvalidSize as u32
                    } else if destination.checked_add(size).is_none_or(|end| end <= destination) {
                        HorizonMemorySvcResult::InvalidCurrentMemory as u32
                    } else if let Some(handle) = handle {
                        match process.unmap_transfer_memory(handle, destination, size) {
                            Ok(()) => HorizonMemorySvcResult::Success as u32,
                            Err(GuestProcessError::Handle(_)) =>
                                HorizonThreadSvcResult::InvalidHandle as u32,
                            Err(GuestProcessError::InvalidTransferMemory) =>
                                HorizonMemorySvcResult::InvalidMemoryRegion as u32,
                            Err(GuestProcessError::InvalidState) =>
                                HorizonThreadSvcResult::InvalidState as u32,
                            Err(_) => HorizonMemorySvcResult::InvalidCurrentMemory as u32,
                        }
                    } else {
                        HorizonThreadSvcResult::InvalidHandle as u32
                    };
                    context.x[0] = u64::from(code);
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::GetThreadPriority as u32
                {
                    // Reject nonzero upper bits instead of allowing a truncated handle
                    // to alias another live 32-bit guest handle.
                    let output_address = context.x[0];
                    let result_code = match u32::try_from(context.x[1]) {
                        Ok(thread_handle) => match process.resolve_thread_handle(thread_handle) {
                            Ok(thread_id) => match process.thread(thread_id).map(|thread| thread.priority) {
                                Some(priority) => match process.address_space_mut() {
                                    Some(memory) if memory.validate_write(output_address, 4) => {
                                        if memory.write(output_address, &priority.to_le_bytes()).is_ok() {
                                            HorizonThreadSvcResult::Success
                                        } else {
                                            HorizonThreadSvcResult::InvalidPointer
                                        }
                                    }
                                    _ => HorizonThreadSvcResult::InvalidPointer,
                                },
                                None => HorizonThreadSvcResult::InvalidHandle,
                            },
                            Err(_) => HorizonThreadSvcResult::InvalidHandle,
                        },
                        Err(_) => HorizonThreadSvcResult::InvalidHandle,
                    };
                    context.x[0] = result_code as u32 as u64;
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::GetThreadId as u32
                {
                    // Resolve only an exact 32-bit typed handle; never truncate X1.
                    let output_address = context.x[0];
                    let result_code = match u32::try_from(context.x[1]) {
                        Ok(thread_handle) => match process.resolve_thread_handle(thread_handle) {
                            Ok(thread_id) => match process.address_space_mut() {
                                Some(memory) if memory.validate_write(output_address, 8) => {
                                    if memory.write(output_address, &thread_id.to_le_bytes()).is_ok() {
                                        HorizonThreadSvcResult::Success
                                    } else {
                                        HorizonThreadSvcResult::InvalidPointer
                                    }
                                }
                                _ => HorizonThreadSvcResult::InvalidPointer,
                            },
                            Err(_) => HorizonThreadSvcResult::InvalidHandle,
                        },
                        Err(_) => HorizonThreadSvcResult::InvalidHandle,
                    };
                    context.x[0] = result_code as u32 as u64;
                    GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number: u32::from(svc_number),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::CreateThread as u32
                {
                    match thread_services.as_deref_mut() {
                        Some(runtime) => runtime.dispatch_create_thread(process, &mut context),
                        None => dispatcher.dispatch(u32::from(svc_number), &mut context),
                    }
                } else if process_services
                    && u32::from(svc_number) == HorizonSvcId::StartThread as u32
                {
                    let (thread_handle, start_result) = match u32::try_from(context.x[0]) {
                        Ok(thread_handle) => (
                            thread_handle,
                            match thread_services.as_deref_mut() {
                                Some(runtime) => runtime.start_created_thread(process, thread_handle),
                                None => process.start_created_thread_from_handle(thread_handle),
                            },
                        ),
                        Err(_) => (0, Err(GuestThreadStartError::InvalidHandle)),
                    };
                    match start_result {
                        Ok(target_thread_id) => {
                            match self.enqueue_ready_thread(process, target_thread_id) {
                                EnqueueResult::Queued | EnqueueResult::Duplicate => {
                                    context.x[0] = HorizonThreadSvcResult::Success as u64;
                                    started_thread_id = Some(target_thread_id);
                                    GuestSvcResult {
                                        disposition: GuestSvcDisposition::Handled,
                                        svc_number: u32::from(svc_number),
                                    }
                                }
                                EnqueueResult::AllocationFailure
                                | EnqueueResult::TicketExhausted => {
                                    let rollback = match thread_services.as_deref_mut() {
                                        Some(runtime) => runtime
                                            .rollback_started_thread_after_admission_failure(
                                                process, target_thread_id, thread_handle,
                                            ),
                                        None => process.rollback_started_thread(target_thread_id)
                                            .map_err(crate::guest_thread_transaction::GuestThreadTransactionError::Process),
                                    };
                                    let rollback_failed = rollback.is_err();
                                    let stop_failed = process.request_stop().is_err();
                                    if stop_failed || (rollback_failed && thread_services.is_none()) {
                                        return GuestSchedulerStep::new(
                                            GuestSchedulerDisposition::InvariantFailure,
                                            entry.thread_id,
                                            Some(cpu_exit),
                                            None,
                                            false,
                                        );
                                    }
                                    if let Some(runtime) = thread_services.as_deref_mut() {
                                        if runtime.retire_terminal_process_resources(process).is_err() {
                                            self.clear_all();
                                            return GuestSchedulerStep::new(
                                                GuestSchedulerDisposition::InvariantFailure,
                                                entry.thread_id,
                                                Some(cpu_exit),
                                                None,
                                                false,
                                            );
                                        }
                                    }
                                    self.clear_all();
                                    return GuestSchedulerStep::new(
                                        GuestSchedulerDisposition::QueueAdmissionFailed,
                                        entry.thread_id,
                                        Some(cpu_exit),
                                        None,
                                        false,
                                    );
                                }
                                _ => {
                                    let rollback = match thread_services.as_deref_mut() {
                                        Some(runtime) => runtime
                                            .rollback_started_thread_after_admission_failure(
                                                process, target_thread_id, thread_handle,
                                            ),
                                        None => process.rollback_started_thread(target_thread_id)
                                            .map_err(crate::guest_thread_transaction::GuestThreadTransactionError::Process),
                                    };
                                    let rollback_failed = rollback.is_err();
                                    let stop_failed = process.request_stop().is_err();
                                    if stop_failed || (rollback_failed && thread_services.is_none()) {
                                        return GuestSchedulerStep::new(
                                            GuestSchedulerDisposition::InvariantFailure,
                                            entry.thread_id,
                                            Some(cpu_exit),
                                            None,
                                            false,
                                        );
                                    }
                                    if let Some(runtime) = thread_services.as_deref_mut() {
                                        if runtime.retire_terminal_process_resources(process).is_err() {
                                            self.clear_all();
                                            return GuestSchedulerStep::new(
                                                GuestSchedulerDisposition::InvariantFailure,
                                                entry.thread_id,
                                                Some(cpu_exit),
                                                None,
                                                false,
                                            );
                                        }
                                    }
                                    self.clear_all();
                                    return GuestSchedulerStep::new(
                                        GuestSchedulerDisposition::InvariantFailure,
                                        entry.thread_id,
                                        Some(cpu_exit),
                                        None,
                                        false,
                                    );
                                }
                            }
                        }
                        Err(GuestThreadStartError::InvalidHandle) => {
                            context.x[0] = HorizonThreadSvcResult::InvalidHandle as u64;
                            GuestSvcResult {
                                disposition: GuestSvcDisposition::Handled,
                                svc_number: u32::from(svc_number),
                            }
                        }
                        Err(GuestThreadStartError::InvalidState) => {
                            context.x[0] = HorizonThreadSvcResult::InvalidState as u64;
                            GuestSvcResult {
                                disposition: GuestSvcDisposition::Handled,
                                svc_number: u32::from(svc_number),
                            }
                        }
                    }
                } else {
                    dispatcher.dispatch(u32::from(svc_number), &mut context)
                };

                if matches!(
                    result.disposition,
                    GuestSvcDisposition::Handled
                        | GuestSvcDisposition::Blocked
                        | GuestSvcDisposition::ThreadExit
                        | GuestSvcDisposition::ProcessExit
                ) {
                    cpu_state.x[..8].copy_from_slice(&context.x);
                    cpu_state.pc = context.pc;
                    cpu_state.sp = context.sp;
                    cpu_state.pstate = context.pstate;
                    if let Some((incarnation, cpu)) = self.cpus.get_mut(&entry.thread_id) {
                        if *incarnation == entry.thread_incarnation {
                            cpu.state = cpu_state.clone();
                        }
                    }
                }
                svc_context_and_result = Some((context, result));
            }

            let svc_result = if let Some((context, result)) = svc_context_and_result {
                if matches!(
                    result.disposition,
                    GuestSvcDisposition::Unsupported | GuestSvcDisposition::Invalid
                ) {
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::ServiceRejected,
                        entry.thread_id,
                        Some(cpu_exit),
                        Some(result),
                        false,
                    );
                }
                if process
                    .apply_svc_result(
                        entry.thread_id,
                        &context,
                        &cpu_exit,
                        result,
                    )
                    .is_err()
                {
                    if let Some(target_thread_id) = started_thread_id {
                        self.cancel_ready_thread(target_thread_id);
                        if process.rollback_started_thread(target_thread_id).is_err()
                            || process.request_stop().is_err()
                        {
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::InvariantFailure,
                                entry.thread_id,
                                Some(cpu_exit),
                                Some(result),
                                false,
                            );
                        }
                        if let Some(runtime) = thread_services.as_deref_mut() {
                            if runtime.retire_terminal_process_resources(process).is_err() {
                                self.clear_all();
                                return GuestSchedulerStep::new(
                                    GuestSchedulerDisposition::InvariantFailure,
                                    entry.thread_id,
                                    Some(cpu_exit),
                                    Some(result),
                                    false,
                                );
                            }
                        }
                        self.clear_all();
                    }
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::InvariantFailure,
                        entry.thread_id,
                        Some(cpu_exit),
                        Some(result),
                        false,
                    );
                }
                Some(result)
            } else {
                None
            };

            if let Some(runtime) = sync_services.as_deref_mut() {
                if process.state() == GuestProcessState::Ready
                    && process.thread(entry.thread_id).is_some_and(|thread| {
                        matches!(thread.state, GuestThreadState::Exited | GuestThreadState::Faulted)
                    })
                {
                    runtime.notify_thread_terminal(process, entry.thread_id);
                }
                if let Err(disposition) = self.drain_sync_completions(process, runtime) {
                    return GuestSchedulerStep::new(
                        disposition,
                        entry.thread_id,
                        Some(cpu_exit),
                        svc_result,
                        false,
                    );
                }
            }

            match process.state() {
                GuestProcessState::Stopped => {
                    if let Some(runtime) = thread_services.as_deref_mut() {
                        if runtime.retire_terminal_process_resources(process).is_err() {
                            self.clear_all();
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::InvariantFailure,
                                entry.thread_id,
                                Some(cpu_exit),
                                svc_result,
                                false,
                            );
                        }
                    }
                    if let Some(runtime) = sync_services.as_deref_mut() {
                        runtime.notify_terminal_threads(process);
                    }
                    self.clear_all();
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::ProcessStopped,
                        entry.thread_id,
                        Some(cpu_exit),
                        svc_result,
                        false,
                    );
                }
                GuestProcessState::Faulted => {
                    if let Some(runtime) = thread_services.as_deref_mut() {
                        if runtime.retire_terminal_process_resources(process).is_err() {
                            self.clear_all();
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::InvariantFailure,
                                entry.thread_id,
                                Some(cpu_exit),
                                svc_result,
                                false,
                            );
                        }
                    }
                    if let Some(runtime) = sync_services.as_deref_mut() {
                        runtime.notify_terminal_threads(process);
                    }
                    self.clear_all();
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::ProcessFaulted,
                        entry.thread_id,
                        Some(cpu_exit),
                        svc_result,
                        false,
                    );
                }
                GuestProcessState::Ready => {}
                _ => {
                    self.clear_all();
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::InvariantFailure,
                        entry.thread_id,
                        Some(cpu_exit),
                        svc_result,
                        false,
                    );
                }
            }

            let Some(after_state) = process.thread(entry.thread_id).map(|record| record.state) else {
                return GuestSchedulerStep::new(
                    GuestSchedulerDisposition::InvariantFailure,
                    entry.thread_id,
                    Some(cpu_exit),
                    svc_result,
                    false,
                );
            };

            match after_state {
                GuestThreadState::Faulted => {
                    if let Some(runtime) = thread_services.as_deref_mut() {
                        if runtime.retire_terminal_process_resources(process).is_err() {
                            self.clear_all();
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::InvariantFailure,
                                entry.thread_id,
                                Some(cpu_exit),
                                svc_result,
                                false,
                            );
                        }
                    }
                    if let Some(runtime) = sync_services.as_deref_mut() {
                        runtime.notify_terminal_threads(process);
                    }
                    self.clear_all();
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::ProcessFaulted,
                        entry.thread_id,
                        Some(cpu_exit),
                        svc_result,
                        false,
                    );
                }
                GuestThreadState::Exited => {
                    self.cpus.remove(&entry.thread_id);
                    if self.last_running_thread == Some(running_key) {
                        self.last_running_thread = None;
                    }
                    if let Some(runtime) = thread_services.as_deref_mut() {
                        if runtime.retire_terminal_thread_resources(process, entry.thread_id).is_err() {
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::InvariantFailure,
                                entry.thread_id,
                                Some(cpu_exit),
                                svc_result,
                                false,
                            );
                        }
                    }
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::ThreadExited,
                        entry.thread_id,
                        Some(cpu_exit),
                        svc_result,
                        false,
                    );
                }
                GuestThreadState::Blocked => {
                    if let Some((incarnation, cpu)) = self.cpus.get_mut(&entry.thread_id) {
                        if *incarnation == entry.thread_incarnation {
                            cpu.clear_exclusive_state();
                        }
                    }
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::ThreadBlocked,
                        entry.thread_id,
                        Some(cpu_exit),
                        svc_result,
                        false,
                    );
                }
                GuestThreadState::Running | GuestThreadState::Initialized => {
                    return GuestSchedulerStep::new(
                        GuestSchedulerDisposition::InvariantFailure,
                        entry.thread_id,
                        Some(cpu_exit),
                        svc_result,
                        false,
                    );
                }
                GuestThreadState::Ready => {
                    let disposition = match (&cpu_exit, svc_result) {
                        (CpuExit::SliceBudgetExhausted, None) => {
                            GuestSchedulerDisposition::SliceBudgetYield
                        }
                        (CpuExit::SupervisorCall { .. }, None) => {
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::KernelServiceBoundary,
                                entry.thread_id,
                                Some(cpu_exit),
                                None,
                                false,
                            );
                        }
                        (CpuExit::SupervisorCall { .. }, Some(result))
                            if result.disposition == GuestSvcDisposition::Handled =>
                        {
                            GuestSchedulerDisposition::ServiceHandled
                        }
                        (CpuExit::SupervisorCall { .. }, Some(_)) => {
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::InvariantFailure,
                                entry.thread_id,
                                Some(cpu_exit),
                                svc_result,
                                false,
                            );
                        }
                        _ => {
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::InvariantFailure,
                                entry.thread_id,
                                Some(cpu_exit),
                                svc_result,
                                false,
                            );
                        }
                    };

                    match self.enqueue_ready_thread(process, entry.thread_id) {
                        EnqueueResult::Queued => {
                            return GuestSchedulerStep::new(
                                disposition,
                                entry.thread_id,
                                Some(cpu_exit),
                                svc_result,
                                true,
                            );
                        }
                        EnqueueResult::AllocationFailure => {
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::QueueAdmissionFailed,
                                entry.thread_id,
                                Some(cpu_exit),
                                svc_result,
                                false,
                            );
                        }
                        _ => {
                            return GuestSchedulerStep::new(
                                GuestSchedulerDisposition::InvariantFailure,
                                entry.thread_id,
                                Some(cpu_exit),
                                svc_result,
                                false,
                            );
                        }
                    }
                }
            }
        }

        if !self.ready.is_empty() {
            return GuestSchedulerStep::idle(
                GuestSchedulerDisposition::QueueMaintenancePending,
            );
        }
        GuestSchedulerStep::idle(GuestSchedulerDisposition::Idle)
    }

    fn drain_sync_completions(
        &mut self,
        process: &mut GuestProcessSession,
        runtime: &mut GuestSyncRuntime,
    ) -> Result<(), GuestSchedulerDisposition> {
        loop {
            let Some(completion) = runtime.peek_completion() else {
                runtime.prune_orphan_process_wait_objects(process);
                return Ok(());
            };
            let Some(record) = process.thread(completion.thread_id) else {
                if !runtime.acknowledge_completion(completion.sequence) {
                    return Err(GuestSchedulerDisposition::InvariantFailure);
                }
                continue;
            };
            if record.state != GuestThreadState::Blocked {
                // The target may have terminated while a timeout/cancel was
                // queued. Discard the now-stale completion rather than reviving
                // a terminal thread.
                if !runtime.acknowledge_completion(completion.sequence) {
                    return Err(GuestSchedulerDisposition::InvariantFailure);
                }
                continue;
            }

            let mut context = record.context.clone();
            let index_written = process.address_space_mut().is_some_and(|memory| {
                GuestSyncSvcAbi::write_wait_index(
                    memory,
                    completion.output_index_address,
                    completion.index,
                )
            });
            let result = if index_written {
                completion.result
            } else {
                crate::guest_sync_abi::GuestSyncSvcResult::InvalidPointer
            };
            context.x[0] = result as u32 as u64;
            process.resume_thread_with_context(completion.thread_id, context)
                .map_err(|_| GuestSchedulerDisposition::InvariantFailure)?;

            match self.enqueue_ready_thread(process, completion.thread_id) {
                EnqueueResult::Queued | EnqueueResult::Duplicate => {}
                EnqueueResult::AllocationFailure | EnqueueResult::TicketExhausted => {
                    process.rollback_resumed_thread(completion.thread_id)
                        .map_err(|_| GuestSchedulerDisposition::InvariantFailure)?;
                    // Keep the completion at the head. The next sync-aware
                    // scheduler turn retries admission; rewriting the result
                    // index is idempotent.
                    return Err(GuestSchedulerDisposition::QueueAdmissionFailed);
                }
                _ => {
                    process.rollback_resumed_thread(completion.thread_id)
                        .map_err(|_| GuestSchedulerDisposition::InvariantFailure)?;
                    return Err(GuestSchedulerDisposition::InvariantFailure);
                }
            }
            if !runtime.acknowledge_completion(completion.sequence) {
                return Err(GuestSchedulerDisposition::InvariantFailure);
            }
        }
    }

    fn allocate_ticket(&mut self) -> Option<u64> {
        let ticket = self.next_ticket;
        self.next_ticket = ticket.checked_add(1)?;
        Some(ticket)
    }

    fn synchronize_lifecycle_generation(&mut self, process: &GuestProcessSession) {
        let generation = process.lifecycle_generation();
        if generation != self.observed_lifecycle_generation {
            self.clear_all();
            self.observed_lifecycle_generation = generation;
        }
    }

    fn remove_cpu_if_incarnation(&mut self, thread_id: u64, incarnation: u64) {
        if self
            .cpus
            .get(&thread_id)
            .is_some_and(|(stored_incarnation, _)| *stored_incarnation == incarnation)
        {
            self.cpus.remove(&thread_id);
        }
        if self.last_running_thread == Some((thread_id, incarnation)) {
            self.last_running_thread = None;
        }
    }

    fn clear_all(&mut self) {
        self.ready.clear();
        self.active.clear();
        self.cpus.clear();
        self.block_cache.clear();
        self.last_running_thread = None;
    }

    pub fn abi_self_check() -> bool {
        MAX_READY_QUEUE_ENTRIES_VISITED_PER_TURN > 0
            && GuestSchedulerDisposition::Idle as u8 == 0
            && GuestSchedulerDisposition::InvariantFailure as u8 == 13
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a64_cpu::A64State;
    use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};
    use crate::guest_process::GuestThreadState;
    use crate::guest_sync_abi::GuestSyncSvcResult;
    use crate::guest_thread_create::AuthenticatedGuestThreadCreatePolicy;
    use crate::guest_thread_transaction::GuestThreadResourceManager;
    use crate::horizon_svc::{
        register_core_guest_svc_handlers, GuestThreadSvcRuntime,
    };

    const NOP: u32 = 0xD503_201F;

    fn svc(number: u16) -> u32 {
        0xD400_0001 | (u32::from(number) << 5)
    }

    struct TestThreadEntropy;

    impl crate::guest_thread_create::GuestThreadEntropySource for TestThreadEntropy {
        fn fill_secure_random(&mut self, output: &mut [u8]) -> Result<(), ()> {
            output.fill(0x5A);
            Ok(())
        }
    }

    fn authenticated_test_metadata() -> crate::npdm::AuthenticatedNpdmMetadata {
        let image = crate::npdm::signed_npdm_fixture_for_tests();
        let modulus = crate::npdm::test_npdm_trust_modulus_for_tests();
        crate::npdm::authenticate_npdm_with_trust_modulus_for_tests(
            &image, &modulus, 0,
        ).unwrap()
    }

    fn authenticated_test_thread_policy(
        metadata: &crate::npdm::AuthenticatedNpdmMetadata,
    ) -> AuthenticatedGuestThreadCreatePolicy {
        AuthenticatedGuestThreadCreatePolicy::from_authenticated_npdm(
            metadata, metadata.program_id(),
        ).unwrap()
    }

    fn ready_process_for_create_thread(
        output_pointer: u64,
        metadata: &crate::npdm::AuthenticatedNpdmMetadata,
    ) -> GuestProcessSession {
        let mut memory = GuestMemory::new((PAGE_SIZE * 32) as u64).unwrap();
        let code = [svc(HorizonSvcId::CreateThread as u16), NOP]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code),
        ).unwrap();
        memory.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.bind_authenticated_program_metadata(metadata).unwrap();
        process.finish_loading().unwrap();
        let context = A64State {
            pc: 0x1000,
            sp: 0x9000,
            ..A64State::default()
        };
        process.add_thread(1, context, GuestThreadState::Ready, 20, 2).unwrap();
        let mut caller = process.thread(1).unwrap().context.clone();
        caller.x[0] = output_pointer;
        caller.x[1] = 0x1000;
        caller.x[2] = 0xABCD_1234;
        caller.x[3] = 0x9000;
        caller.x[4] = 20;
        caller.x[5] = (-2i32) as u32 as u64;
        process.update_ready_thread_context(1, caller).unwrap();
        process
    }

    fn ready_process_with_created_child(
        metadata: &crate::npdm::AuthenticatedNpdmMetadata,
        resources: &mut GuestThreadResourceManager,
    ) -> (GuestProcessSession, u32, u64) {
        let mut code = [NOP; 0x40 / 4];
        code[0] = svc(HorizonSvcId::StartThread as u16);
        code[0x20 / 4] = svc(HorizonSvcId::ExitThread as u16);
        let code_bytes = code.iter()
            .flat_map(|instruction| instruction.to_le_bytes())
            .collect::<Vec<_>>();

        let mut memory = GuestMemory::new((PAGE_SIZE * 32) as u64).unwrap();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code_bytes),
        ).unwrap();
        memory.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.bind_authenticated_program_metadata(metadata).unwrap();
        process.finish_loading().unwrap();
        let main_context = A64State {
            pc: 0x1000,
            sp: 0x9000,
            ..A64State::default()
        };
        process.add_thread(1, main_context, GuestThreadState::Ready, 20, 2).unwrap();

        let policy = authenticated_test_thread_policy(metadata);
        let plan = policy.resolve(crate::guest_thread_create::GuestThreadCreateRequest {
            output_handle_pointer: 0x8100,
            entry_pc: 0x1020,
            argument: 0x8877_6655,
            stack_top: 0x9000,
            priority: 20,
            requested_core: (-2i32) as u32,
        }).unwrap();
        let mut entropy = TestThreadEntropy;
        let child = resources.create_next_initialized_thread(
            &mut process, 1, plan, &mut entropy,
        ).unwrap();
        resources.publish_output_handle(&mut process, plan, child).unwrap();

        let mut caller = process.thread(1).unwrap().context.clone();
        caller.x[0] = u64::from(child.handle);
        process.update_ready_thread_context(1, caller).unwrap();
        (process, child.handle, child.thread_id)
    }

    fn ready_process_for_event_svc(
        metadata: &crate::npdm::AuthenticatedNpdmMetadata,
    ) -> GuestProcessSession {
        let code = [
            svc(crate::guest_sync_abi::HorizonSyncSvcId::CreateEvent as u16),
            svc(crate::guest_sync_abi::HorizonSyncSvcId::SignalEvent as u16),
            svc(crate::guest_sync_abi::HorizonSyncSvcId::ResetSignal as u16),
            svc(crate::guest_sync_abi::HorizonSyncSvcId::ClearEvent as u16),
            svc(crate::guest_sync_abi::HorizonSyncSvcId::CloseHandle as u16),
            svc(crate::guest_sync_abi::HorizonSyncSvcId::CloseHandle as u16),
            NOP,
        ];
        let bytes = code.into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        let mut memory = GuestMemory::new((PAGE_SIZE * 32) as u64).unwrap();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&bytes),
        ).unwrap();
        memory.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.bind_authenticated_program_metadata(metadata).unwrap();
        process.finish_loading().unwrap();
        let mut context = A64State {
            pc: 0x1000,
            sp: 0x9000,
            ..A64State::default()
        };
        context.x[0] = 0x8100;
        context.x[1] = 0x8104;
        process.add_thread(1, context, GuestThreadState::Ready, 20, 0).unwrap();
        process
    }

    fn ready_process_with_waiter_and_signaler() -> (
        GuestProcessSession,
        GuestSyncRuntime,
        u32,
        u32,
    ) {
        let mut code = vec![NOP; 16];
        code[0] = svc(crate::guest_sync_abi::HorizonSyncSvcId::SignalEvent as u16);
        code[8] = svc(crate::guest_sync_abi::HorizonSyncSvcId::WaitSynchronization as u16);
        let bytes = code.into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        let mut memory = GuestMemory::new((PAGE_SIZE * 32) as u64).unwrap();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&bytes),
        ).unwrap();
        memory.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut sync_runtime = GuestSyncRuntime::new();
        let (write_handle, read_handle) =
            sync_runtime.create_event_pair(&mut process, false).unwrap();
        process.address_space_mut().unwrap()
            .write(0x8110, &read_handle.to_le_bytes()).unwrap();

        let mut signal_context = A64State {
            pc: 0x1000,
            sp: 0x9000,
            ..A64State::default()
        };
        signal_context.x[0] = u64::from(write_handle);
        process.add_thread(1, signal_context, GuestThreadState::Ready, 20, 0).unwrap();

        let mut wait_context = A64State {
            pc: 0x1020,
            sp: 0x9000,
            ..A64State::default()
        };
        wait_context.x[0] = 0x8100;
        wait_context.x[1] = 0x8110;
        wait_context.x[2] = 1;
        wait_context.x[3] = (-1i64) as u64;
        process.add_thread(2, wait_context, GuestThreadState::Ready, 20, 0).unwrap();

        (process, sync_runtime, write_handle, read_handle)
    }

    fn ready_process_with_thread_waiter_and_exiting_target() -> (
        GuestProcessSession,
        GuestSyncRuntime,
        u32,
    ) {
        let mut code = vec![NOP; 16];
        code[0] = svc(crate::horizon_svc::HorizonSvcId::ExitThread as u16);
        code[0x20 / 4] =
            svc(crate::guest_sync_abi::HorizonSyncSvcId::WaitSynchronization as u16);
        let bytes = code.into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        let mut memory = GuestMemory::new((PAGE_SIZE * 32) as u64).unwrap();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&bytes),
        ).unwrap();
        memory.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let target_context = A64State {
            pc: 0x1000,
            sp: 0x9000,
            ..A64State::default()
        };
        process.add_thread(1, target_context, GuestThreadState::Ready, 20, 0).unwrap();
        let target_handle = process.register_thread_handle(1).unwrap();
        process.address_space_mut().unwrap()
            .write(0x8110, &target_handle.to_le_bytes()).unwrap();

        let mut waiter_context = A64State {
            pc: 0x1020,
            sp: 0x9000,
            ..A64State::default()
        };
        waiter_context.x[0] = 0x8100;
        waiter_context.x[1] = 0x8110;
        waiter_context.x[2] = 1;
        waiter_context.x[3] = (-1i64) as u64;
        process.add_thread(2, waiter_context, GuestThreadState::Ready, 20, 0).unwrap();

        (process, GuestSyncRuntime::new(), target_handle)
    }

    fn ready_process_with_external_process_wait() -> (
        GuestProcessSession,
        GuestProcessSession,
        GuestSyncRuntime,
    ) {
        let code = [
            svc(crate::guest_sync_abi::HorizonSyncSvcId::WaitSynchronization as u16),
            NOP,
        ];
        let bytes = code.into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        let mut memory = GuestMemory::new((PAGE_SIZE * 32) as u64).unwrap();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&bytes),
        ).unwrap();
        memory.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut waiter = GuestProcessSession::new();
        waiter.create(memory).unwrap();
        waiter.bind_address_space_owner(0x46).unwrap();
        waiter.begin_loading().unwrap();
        waiter.finish_loading().unwrap();

        let mut target_memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        target_memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut target = GuestProcessSession::new();
        target.create(target_memory).unwrap();
        target.bind_address_space_owner(0x47).unwrap();
        target.begin_loading().unwrap();
        target.finish_loading().unwrap();

        let mut sync_runtime = GuestSyncRuntime::new();
        let process_handle = sync_runtime
            .register_process_wait_handle(&mut waiter, &target)
            .unwrap();
        waiter.address_space_mut().unwrap()
            .write(0x8110, &process_handle.to_le_bytes()).unwrap();

        let mut context = A64State {
            pc: 0x1000,
            sp: 0x9000,
            ..A64State::default()
        };
        context.x[0] = 0x8100;
        context.x[1] = 0x8110;
        context.x[2] = 1;
        context.x[3] = (-1i64) as u64;
        waiter.add_thread(1, context, GuestThreadState::Ready, 20, 0).unwrap();

        (waiter, target, sync_runtime)
    }

    fn ready_process(program: &[u32], thread_ids: &[u64]) -> GuestProcessSession {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let code: Vec<u8> = program
            .iter()
            .flat_map(|instruction| instruction.to_le_bytes())
            .collect();
        memory
            .map(
                0x1000,
                PAGE_SIZE,
                Permissions::READ_EXECUTE,
                Some(&code),
            )
            .unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        for &id in thread_ids {
            let context = A64State {
                pc: 0x1000,
                sp: 0x8000,
                ..A64State::default()
            };
            process
                .add_thread(id, context, GuestThreadState::Ready, 32, 0)
                .unwrap();
        }
        process
    }

    #[test]
    fn set_heap_size_svc_maps_sparse_heap_and_returns_kernel_selected_base() {
        const MIB: u64 = 1024 * 1024;
        let mut memory = GuestMemory::new(8 * MIB).unwrap();
        let code = [svc(HorizonSvcId::SetHeapSize as u16), NOP]
            .into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code),
        ).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let mut context = A64State { pc: 0x1000, sp: 0x8000, ..A64State::default() };
        context.x[1] = 2 * MIB;
        process.add_thread(1, context, GuestThreadState::Ready, 20, 0).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let step = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(step.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(step.svc_result.map(|result| result.svc_number), Some(HorizonSvcId::SetHeapSize as u32));
        let thread = process.thread(1).unwrap();
        assert_eq!(thread.context.x[0], HorizonMemorySvcResult::Success as u64);
        let heap_base = thread.context.x[1];
        assert!(heap_base >= 0x8000_0000);
        assert_eq!(heap_base % 0x20_0000, 0);
        assert_eq!(process.heap_region(), Some((heap_base, 2 * MIB)));

        process.address_space_mut().unwrap().write(heap_base, b"svcheap").unwrap();
        assert_eq!(process.set_heap_size(4 * MIB), Ok(heap_base));
        let mut bytes = [0u8; 7];
        process.address_space().unwrap().read(heap_base, &mut bytes).unwrap();
        assert_eq!(&bytes, b"svcheap");
    }

    #[test]
    fn transfer_memory_svc_creates_maps_and_unmaps_shared_guest_pages() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 32) as u64).unwrap();
        let code = [
            svc(HorizonSvcId::CreateTransferMemory as u16),
            svc(HorizonSvcId::MapTransferMemory as u16),
            svc(HorizonSvcId::UnmapTransferMemory as u16),
            NOP,
        ].into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code),
        ).unwrap();
        memory.map(
            0x2000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"transfer"),
        ).unwrap();
        memory.map(
            0x9000, PAGE_SIZE, Permissions::READ_WRITE, None,
        ).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let mut context = A64State {
            pc: 0x1000,
            sp: 0x8000,
            ..A64State::default()
        };
        context.x[0] = 0x9000; // output handle
        context.x[1] = 0x2000; // source mapping
        context.x[2] = PAGE_SIZE as u64;
        context.x[3] = 3; // owner RW
        process.add_thread(1, context, GuestThreadState::Ready, 20, 0).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let created = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(created.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::Success as u64,
        );
        let mut handle_bytes = [0u8; 4];
        process.address_space().unwrap().read(0x9000, &mut handle_bytes).unwrap();
        let handle = u32::from_le_bytes(handle_bytes);
        assert_ne!(handle, 0);

        // Map into a separate VMA with owner permission reduced to read-only.
        let mut map_context = process.thread(1).unwrap().context.clone();
        map_context.x[0] = u64::from(handle);
        map_context.x[1] = 0x4000;
        map_context.x[2] = PAGE_SIZE as u64;
        map_context.x[3] = 3; // Must match the owner permission captured at creation.
        process.update_ready_thread_context(1, map_context).unwrap();
        let mapped = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(mapped.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::Success as u64,
        );
        let mut bytes = [0u8; 8];
        process.address_space().unwrap().read(0x4000, &mut bytes).unwrap();
        assert_eq!(&bytes, b"transfer");
        process.address_space_mut().unwrap().write(0x4000, b"changed!").unwrap();
        process.address_space().unwrap().read(0x2000, &mut bytes).unwrap();
        assert_eq!(&bytes, b"changed!");

        let mut unmap_context = process.thread(1).unwrap().context.clone();
        unmap_context.x[0] = u64::from(handle);
        unmap_context.x[1] = 0x4000;
        unmap_context.x[2] = PAGE_SIZE as u64;
        process.update_ready_thread_context(1, unmap_context).unwrap();
        let unmapped = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(unmapped.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::Success as u64,
        );
        process.address_space().unwrap().read(0x2000, &mut bytes).unwrap();
        assert_eq!(&bytes, b"changed!");
        assert_eq!(
            process.address_space().unwrap().read(0x4000, &mut [0u8; 1]),
            Err(MemoryError::MissingMapping),
        );
        process.close_handle(handle).unwrap();
    }

    #[test]
    fn query_memory_svc_reports_mapped_and_free_ranges_and_rejects_bad_outputs() {
        const CODE_BASE: u64 = crate::guest_memory::USER_ADDRESS_SPACE_START + 0x1000;
        const OUTPUT_BASE: u64 = crate::guest_memory::USER_ADDRESS_SPACE_START + 0x1_0000;
        const INFO_POINTER: u64 = OUTPUT_BASE;
        const PAGE_POINTER: u64 = OUTPUT_BASE + 0x40;

        let mut memory = GuestMemory::new((PAGE_SIZE * 32) as u64).unwrap();
        let code = [
            svc(HorizonSvcId::QueryMemory as u16),
            svc(HorizonSvcId::QueryMemory as u16),
            svc(HorizonSvcId::QueryMemory as u16),
            NOP,
        ].into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        memory.map(
            CODE_BASE, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code),
        ).unwrap();
        memory.map(
            OUTPUT_BASE, PAGE_SIZE, Permissions::READ_WRITE, None,
        ).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let mut context = A64State {
            pc: CODE_BASE,
            sp: 0x8000,
            ..A64State::default()
        };
        context.x[0] = INFO_POINTER;
        context.x[1] = PAGE_POINTER;
        context.x[2] = CODE_BASE;
        process.add_thread(1, context, GuestThreadState::Ready, 20, 0).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let mapped = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(mapped.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            mapped.svc_result.map(|result| result.svc_number),
            Some(HorizonSvcId::QueryMemory as u32),
        );
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::Success as u64,
        );
        let mut encoded = [0u8; 40];
        process.address_space().unwrap().read(INFO_POINTER, &mut encoded).unwrap();
        assert_eq!(u64::from_le_bytes(encoded[0..8].try_into().unwrap()), CODE_BASE);
        assert_eq!(u64::from_le_bytes(encoded[8..16].try_into().unwrap()), PAGE_SIZE as u64);
        assert_eq!(u32::from_le_bytes(encoded[16..20].try_into().unwrap()), crate::guest_memory::MEMORY_STATE_CODE);
        assert_eq!(u32::from_le_bytes(encoded[20..24].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(encoded[24..28].try_into().unwrap()), 5); // User R|X
        assert_eq!(u32::from_le_bytes(encoded[28..32].try_into().unwrap()), 0);
        let mut page_flags = [0u8; 4];
        process.address_space().unwrap().read(PAGE_POINTER, &mut page_flags).unwrap();
        assert_eq!(u32::from_le_bytes(page_flags), 0);

        // The next SVC asks about an unmapped address in the gap before the
        // output buffer. QueryMemory returns the enclosing free block.
        let mut next = process.thread(1).unwrap().context.clone();
        next.x[0] = INFO_POINTER;
        next.x[1] = PAGE_POINTER;
        next.x[2] = CODE_BASE + 0x2000;
        process.update_ready_thread_context(1, next).unwrap();
        let free = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(free.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::Success as u64,
        );
        process.address_space().unwrap().read(INFO_POINTER, &mut encoded).unwrap();
        assert_eq!(u64::from_le_bytes(encoded[0..8].try_into().unwrap()), CODE_BASE + PAGE_SIZE as u64);
        assert_eq!(u64::from_le_bytes(encoded[8..16].try_into().unwrap()), OUTPUT_BASE - (CODE_BASE + PAGE_SIZE as u64));
        assert_eq!(u32::from_le_bytes(encoded[16..20].try_into().unwrap()), crate::guest_memory::MEMORY_STATE_FREE);
        assert_eq!(u32::from_le_bytes(encoded[24..28].try_into().unwrap()), 0);

        // Invalid output pointers fail with the source-defined InvalidPointer result.
        let mut invalid = process.thread(1).unwrap().context.clone();
        invalid.x[0] = 0x5000;
        invalid.x[1] = 0x6000;
        invalid.x[2] = CODE_BASE;
        process.update_ready_thread_context(1, invalid).unwrap();
        let rejected = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(rejected.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::InvalidPointer as u64,
        );
    }

    #[test]
    fn set_memory_permission_svc_applies_read_only_and_rejects_invalid_permission() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        let code = [
            svc(HorizonSvcId::SetMemoryPermission as u16),
            svc(HorizonSvcId::SetMemoryPermission as u16),
            NOP,
        ].into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code),
        ).unwrap();
        memory.map(
            0x2000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"permission"),
        ).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let mut context = A64State {
            pc: 0x1000,
            sp: 0x8000,
            ..A64State::default()
        };
        context.x[0] = 0x2000;
        context.x[1] = PAGE_SIZE as u64;
        context.x[2] = 1; // MemoryPermission_Read
        process.add_thread(1, context, GuestThreadState::Ready, 20, 0).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let protected = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(protected.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::Success as u64,
        );
        let mut bytes = [0u8; 10];
        process.address_space().unwrap().read(0x2000, &mut bytes).unwrap();
        assert_eq!(&bytes, b"permission");
        assert_eq!(
            process.address_space_mut().unwrap().write(0x2000, b"x"),
            Err(MemoryError::PermissionDenied),
        );

        let mut invalid = process.thread(1).unwrap().context.clone();
        invalid.x[0] = 0x2000;
        invalid.x[1] = PAGE_SIZE as u64;
        invalid.x[2] = 2; // Execute-only is not accepted by SetMemoryPermission.
        process.update_ready_thread_context(1, invalid).unwrap();
        let rejected = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(rejected.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::InvalidNewMemoryPermission as u64,
        );
    }

    #[test]
    fn map_memory_svc_aliases_source_and_unmap_memory_restores_it() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 16) as u64).unwrap();
        let code = [
            svc(HorizonSvcId::MapMemory as u16),
            svc(HorizonSvcId::UnmapMemory as u16),
            NOP,
        ].into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        memory.map(
            0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code),
        ).unwrap();
        memory.map(
            0x2000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"svc-map-memory"),
        ).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let mut context = A64State {
            pc: 0x1000,
            sp: 0x8000,
            ..A64State::default()
        };
        context.x[0] = 0x4000; // destination
        context.x[1] = 0x2000; // source
        context.x[2] = PAGE_SIZE as u64;
        process.add_thread(1, context, GuestThreadState::Ready, 20, 0).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let mapped = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(mapped.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            mapped.svc_result.map(|result| result.svc_number),
            Some(HorizonSvcId::MapMemory as u32),
        );
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::Success as u64,
        );
        let mut source_bytes = [0u8; 14];
        assert_eq!(
            process.address_space().unwrap().read(0x2000, &mut source_bytes),
            Err(MemoryError::PermissionDenied),
        );
        process.address_space().unwrap().read(0x4000, &mut source_bytes).unwrap();
        assert_eq!(&source_bytes, b"svc-map-memory");

        let mut unmap_context = process.thread(1).unwrap().context.clone();
        unmap_context.x[0] = 0x4000;
        unmap_context.x[1] = 0x2000;
        unmap_context.x[2] = PAGE_SIZE as u64;
        process.update_ready_thread_context(1, unmap_context).unwrap();
        let unmapped = scheduler.run_next_slice_with_process_services(
            &mut process, 1, &dispatcher,
        );
        assert_eq!(unmapped.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            unmapped.svc_result.map(|result| result.svc_number),
            Some(HorizonSvcId::UnmapMemory as u32),
        );
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonMemorySvcResult::Success as u64,
        );
        process.address_space().unwrap().read(0x2000, &mut source_bytes).unwrap();
        assert_eq!(&source_bytes, b"svc-map-memory");
        assert_eq!(
            process.address_space().unwrap().read(0x4000, &mut [0u8; 1]),
            Err(MemoryError::MissingMapping),
        );
    }

    #[test]
    fn start_thread_svc_rejects_values_with_high_bits_set() {
        let metadata = authenticated_test_metadata();
        let mut resources = GuestThreadResourceManager::new().unwrap();
        let (mut process, handle, child_id) =
            ready_process_with_created_child(&metadata, &mut resources);
        let mut caller = process.thread(1).unwrap().context.clone();
        caller.x[0] = (1_u64 << 32) | u64::from(handle);
        process.update_ready_thread_context(1, caller).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let mut entropy = TestThreadEntropy;
        let mut runtime = GuestThreadSvcRuntime::new(
            &mut resources,
            authenticated_test_thread_policy(&metadata),
            &mut entropy,
        );

        let step = scheduler.run_next_slice_with_thread_services(
            &mut process, 1, &dispatcher, &mut runtime,
        );
        assert_eq!(step.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonThreadSvcResult::InvalidHandle as u64
        );
        assert_eq!(
            process.thread(child_id).unwrap().state,
            GuestThreadState::Initialized
        );
        // The calling main thread is re-queued; the rejected child is not.
        assert_eq!(scheduler.pending_thread_count(), 1);
        assert_eq!(resources.processor_slots_in_use(), 1);
        assert_eq!(resources.thread_local_region_count(), 1);
    }

    #[test]
    fn start_thread_then_exit_retires_processor_and_tls_resources() {
        let metadata = authenticated_test_metadata();
        let mut resources = GuestThreadResourceManager::new().unwrap();
        let (mut process, handle, child_id) =
            ready_process_with_created_child(&metadata, &mut resources);
        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let mut entropy = TestThreadEntropy;
        let mut runtime = GuestThreadSvcRuntime::new(
            &mut resources,
            authenticated_test_thread_policy(&metadata),
            &mut entropy,
        );

        let start = scheduler.run_next_slice_with_thread_services(
            &mut process, 1, &dispatcher, &mut runtime,
        );
        assert_eq!(start.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(process.thread(child_id).unwrap().state, GuestThreadState::Ready);

        // StartThread enqueues the child ahead of the caller; its entry point is
        // SVC ExitThread, whose terminal boundary must retire the child's leases.
        let exit = scheduler.run_next_slice_with_thread_services(
            &mut process, 1, &dispatcher, &mut runtime,
        );
        assert_eq!(exit.disposition, GuestSchedulerDisposition::ThreadExited);
        assert_eq!(exit.thread_id, child_id);
        let record = process.thread(child_id).unwrap();
        assert_eq!(record.state, GuestThreadState::Exited);
        assert_eq!(record.processor_slot, None);
        assert_eq!(record.thread_local_region, None);
        assert_eq!(resources.processor_slots_in_use(), 0);
        assert_eq!(resources.thread_local_region_count(), 0);
        assert_eq!(process.address_space().unwrap().thread_local_region_count(), 0);

        assert_eq!(process.resolve_thread_handle(handle), Ok(child_id));
        process.close_handle(handle).unwrap();
        process.remove_exited_thread(child_id).unwrap();
    }

    #[test]
    fn start_thread_queue_admission_failure_releases_child_resources_and_stops_process() {
        let metadata = authenticated_test_metadata();
        let mut resources = GuestThreadResourceManager::new().unwrap();
        let (mut process, handle, child_id) =
            ready_process_with_created_child(&metadata, &mut resources);
        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        // Force the next FIFO ticket allocation to fail after StartThread has
        // transitioned the child to Ready.
        scheduler.next_ticket = u64::MAX;

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let mut entropy = TestThreadEntropy;
        let mut runtime = GuestThreadSvcRuntime::new(
            &mut resources,
            authenticated_test_thread_policy(&metadata),
            &mut entropy,
        );

        let step = scheduler.run_next_slice_with_thread_services(
            &mut process, 1, &dispatcher, &mut runtime,
        );
        assert_eq!(step.disposition, GuestSchedulerDisposition::QueueAdmissionFailed);
        assert_eq!(process.state(), GuestProcessState::Stopped);
        let record = process.thread(child_id).unwrap();
        assert_eq!(record.state, GuestThreadState::Exited);
        assert_eq!(record.processor_slot, None);
        assert_eq!(record.thread_local_region, None);
        assert_eq!(resources.processor_slots_in_use(), 0);
        assert_eq!(resources.thread_local_region_count(), 0);
        assert_eq!(process.address_space().unwrap().thread_local_region_count(), 0);
        assert_eq!(process.handle_count(), 0);
        assert_eq!(
            process.resolve_thread_handle(handle),
            Err(crate::guest_process::GuestProcessError::Handle(
                crate::guest_handles::GuestHandleError::InvalidHandle,
            ))
        );
    }

    #[test]
    fn create_thread_svc_dispatches_transaction_and_publishes_handle_last() {
        let metadata = authenticated_test_metadata();
        let policy = authenticated_test_thread_policy(&metadata);
        let mut process = ready_process_for_create_thread(0x8100, &metadata);
        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let mut resources = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestThreadEntropy;
        let mut thread_services = GuestThreadSvcRuntime::new(
            &mut resources, policy, &mut entropy,
        );

        let step = scheduler.run_next_slice_with_thread_services(
            &mut process, 1, &dispatcher, &mut thread_services,
        );

        assert_eq!(step.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(step.thread_id, 1);
        assert_eq!(
            step.svc_result,
            Some(GuestSvcResult {
                disposition: GuestSvcDisposition::Handled,
                svc_number: HorizonSvcId::CreateThread as u32,
            })
        );
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Initialized);
        assert_eq!(process.thread(2).unwrap().ideal_core_id, 2);
        assert_eq!(process.thread(2).unwrap().priority, 20);
        assert_eq!(process.thread(2).unwrap().context.pc, 0x1000);
        assert_eq!(process.thread(2).unwrap().context.sp, 0x9000);
        assert_eq!(process.thread(2).unwrap().context.x[0], 0xABCD_1234);
        assert_eq!(process.thread(2).unwrap().context.x[18] & 1, 1);
        assert_eq!(process.thread(2).unwrap().context.tpidrro_el0
            % crate::guest_memory::THREAD_LOCAL_REGION_SIZE as u64, 0);
        assert_eq!(process.thread(1).unwrap().context.x[0], 0);
        assert_eq!(scheduler.pending_thread_count(), 1);

        let mut output = [0u8; 4];
        process.address_space().unwrap().read(0x8100, &mut output).unwrap();
        let handle = u32::from_le_bytes(output);
        assert_ne!(handle, 0);
        assert_eq!(process.resolve_thread_handle(handle), Ok(2));

        let tls = process.thread(2).unwrap().thread_local_region.unwrap();
        let mut tls_handle = [0u8; 4];
        process.address_space().unwrap().read(
            tls + crate::guest_memory::THREAD_LOCAL_REGION_THREAD_HANDLE_OFFSET as u64,
            &mut tls_handle,
        ).unwrap();
        assert_eq!(u32::from_le_bytes(tls_handle), handle);

        assert_eq!(resources.processor_slots_in_use(), 1);
        assert_eq!(resources.thread_local_region_count(), 1);
    }

    #[test]
    fn create_thread_svc_preserves_core_then_priority_error_precedence() {
        let metadata = authenticated_test_metadata();
        let mut process = ready_process_for_create_thread(0x8100, &metadata);
        let mut resources = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestThreadEntropy;
        let mut runtime = GuestThreadSvcRuntime::new(
            &mut resources, authenticated_test_thread_policy(&metadata), &mut entropy,
        );
        let mut context = crate::horizon_svc::GuestSvcContext {
            thread_id: 1,
            pc: 0x1004,
            sp: 0x9000,
            pstate: 0,
            x: [0x8100, 0x1000, 0x77, 0x9000, 0xFFFF, 3, 0, 0],
        };

        let invalid_core = runtime.dispatch_create_thread(&mut process, &mut context);
        assert_eq!(context.x[0], HorizonThreadSvcResult::InvalidCoreId as u64);
        assert_eq!(invalid_core.disposition, GuestSvcDisposition::Handled);

        context.x[5] = 2;
        context.x[1] = 0;
        let invalid_priority = runtime.dispatch_create_thread(&mut process, &mut context);
        assert_eq!(context.x[0], HorizonThreadSvcResult::InvalidPriority as u64);
        assert_eq!(invalid_priority.disposition, GuestSvcDisposition::Handled);
        assert_eq!(resources.processor_slots_in_use(), 0);
    }

    #[test]
    fn create_thread_svc_rejects_high_bits_in_core_and_priority_arguments() {
        let metadata = authenticated_test_metadata();
        let policy = authenticated_test_thread_policy(&metadata);
        let mut process = ready_process_for_create_thread(0x8100, &metadata);
        let mut resources = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestThreadEntropy;
        let mut runtime = GuestThreadSvcRuntime::new(
            &mut resources, policy, &mut entropy,
        );
        let mut context = crate::horizon_svc::GuestSvcContext {
            thread_id: 1,
            pc: 0x1004,
            sp: 0x9000,
            pstate: 0,
            x: [0x8100, 0x1000, 0x77, 0x9000, 20, (1_u64 << 32) | 2, 0, 0],
        };

        let invalid_core = runtime.dispatch_create_thread(&mut process, &mut context);
        assert_eq!(context.x[0], HorizonThreadSvcResult::InvalidCoreId as u64);
        assert_eq!(invalid_core.disposition, GuestSvcDisposition::Handled);
        assert_eq!(process.thread_count(), 1);

        context.x[0] = 0x8100;
        context.x[4] = (1_u64 << 32) | 20;
        context.x[5] = 2;
        let invalid_priority = runtime.dispatch_create_thread(&mut process, &mut context);
        assert_eq!(context.x[0], HorizonThreadSvcResult::InvalidPriority as u64);
        assert_eq!(invalid_priority.disposition, GuestSvcDisposition::Handled);
        assert_eq!(process.thread_count(), 1);

        assert_eq!(resources.processor_slots_in_use(), 0);
        assert_eq!(resources.thread_local_region_count(), 0);
    }

    #[test]
    fn create_thread_svc_bad_late_output_pointer_rolls_back_every_child_resource() {
        let metadata = authenticated_test_metadata();
        let mut process = ready_process_for_create_thread(0xDEAD_0000, &metadata);
        let mut resources = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestThreadEntropy;
        let mut runtime = GuestThreadSvcRuntime::new(
            &mut resources, authenticated_test_thread_policy(&metadata), &mut entropy,
        );
        let mut context = crate::horizon_svc::GuestSvcContext {
            thread_id: 1,
            pc: 0x1004,
            sp: 0x9000,
            pstate: 0,
            x: [0xDEAD_0000, 0x1000, 0x77, 0x9000, 20, 2, 0, 0],
        };

        let result = runtime.dispatch_create_thread(&mut process, &mut context);
        assert_eq!(result.disposition, GuestSvcDisposition::Handled);
        assert_eq!(context.x[0], HorizonThreadSvcResult::InvalidPointer as u64);
        assert_eq!(process.thread(2), None);
        assert_eq!(process.handle_count(), 0);
        assert_eq!(resources.processor_slots_in_use(), 0);
        assert_eq!(resources.thread_local_region_count(), 0);
        assert_eq!(process.address_space().unwrap().thread_local_region_count(), 0);
    }

    #[test]
    fn start_thread_svc_resolves_handle_and_admits_target_before_requeueing_caller() {
        let mut process = ready_process(&[svc(HorizonSvcId::StartThread as u16), NOP], &[1]);
        let target_context = A64State {
            pc: 0x1004,
            sp: 0x9000,
            ..A64State::default()
        };
        process
            .add_thread(2, target_context, GuestThreadState::Initialized, 28, 1)
            .unwrap();
        let target_handle = process.register_thread_handle(2).unwrap();
        let mut caller_context = process.thread(1).unwrap().context.clone();
        caller_context.x[0] = u64::from(target_handle);
        process.update_ready_thread_context(1, caller_context).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let started = scheduler.run_next_slice_with_process_services(&mut process, 1, &dispatcher);
        assert_eq!(started.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(started.thread_id, 1);
        assert_eq!(
            started.svc_result,
            Some(GuestSvcResult {
                disposition: GuestSvcDisposition::Handled,
                svc_number: HorizonSvcId::StartThread as u32,
            })
        );
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Ready);
        assert_eq!(process.thread(1).unwrap().context.x[0], 0);
        assert_eq!(scheduler.pending_thread_count(), 2);

        let target_slice = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(target_slice.thread_id, 2);
        assert_eq!(target_slice.disposition, GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(process.thread(2).unwrap().context.pc, 0x1008);
    }

    #[test]
    fn start_thread_svc_rejects_wrong_type_and_preserves_target_state() {
        let mut process = ready_process(&[svc(HorizonSvcId::StartThread as u16)], &[1]);
        process
            .add_thread(
                2,
                A64State { pc: 0x1000, sp: 0x9000, ..A64State::default() },
                GuestThreadState::Initialized,
                28,
                1,
            )
            .unwrap();
        let process_handle = process.register_process_handle().unwrap();
        let mut caller_context = process.thread(1).unwrap().context.clone();
        caller_context.x[0] = u64::from(process_handle);
        process.update_ready_thread_context(1, caller_context).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let rejected = scheduler.run_next_slice_with_process_services(&mut process, 1, &dispatcher);
        assert_eq!(rejected.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            rejected.svc_result.unwrap().disposition,
            GuestSvcDisposition::Handled
        );
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonThreadSvcResult::InvalidHandle as u64
        );
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Initialized);
        assert_eq!(scheduler.pending_thread_count(), 1);
    }

    #[test]
    fn start_thread_svc_returns_invalid_handle_for_closed_handle() {
        let mut process = ready_process(&[svc(HorizonSvcId::StartThread as u16)], &[1]);
        process
            .add_thread(
                2,
                A64State { pc: 0x1000, sp: 0x9000, ..A64State::default() },
                GuestThreadState::Initialized,
                28,
                1,
            )
            .unwrap();
        let handle = process.register_thread_handle(2).unwrap();
        process.close_handle(handle).unwrap();
        let mut caller = process.thread(1).unwrap().context.clone();
        caller.x[0] = u64::from(handle);
        process.update_ready_thread_context(1, caller).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let result = scheduler.run_next_slice_with_process_services(&mut process, 1, &dispatcher);
        assert_eq!(result.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            result.svc_result.unwrap().disposition,
            GuestSvcDisposition::Handled
        );
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonThreadSvcResult::InvalidHandle as u64
        );
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Initialized);
        assert_eq!(scheduler.pending_thread_count(), 1);
    }

    #[test]
    fn start_thread_svc_returns_invalid_state_for_already_ready_target() {
        let mut process = ready_process(&[svc(HorizonSvcId::StartThread as u16)], &[1]);
        process
            .add_thread(
                2,
                A64State { pc: 0x1000, sp: 0x9000, ..A64State::default() },
                GuestThreadState::Initialized,
                28,
                1,
            )
            .unwrap();
        let handle = process.register_thread_handle(2).unwrap();
        process.start_created_thread(2).unwrap();
        let mut caller = process.thread(1).unwrap().context.clone();
        caller.x[0] = u64::from(handle);
        process.update_ready_thread_context(1, caller).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        assert_eq!(scheduler.enqueue_ready_thread(&process, 2), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let result = scheduler.run_next_slice_with_process_services(&mut process, 1, &dispatcher);
        assert_eq!(result.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            process.thread(1).unwrap().context.x[0],
            HorizonThreadSvcResult::InvalidState as u64
        );
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Ready);
        assert_eq!(scheduler.pending_thread_count(), 2);
    }

    #[test]
    fn generic_registry_path_does_not_intercept_process_start_thread() {
        let mut process = ready_process(&[svc(HorizonSvcId::StartThread as u16)], &[1]);
        process
            .add_thread(
                2,
                A64State { pc: 0x1000, sp: 0x9000, ..A64State::default() },
                GuestThreadState::Initialized,
                28,
                1,
            )
            .unwrap();
        let handle = process.register_thread_handle(2).unwrap();
        let mut caller = process.thread(1).unwrap().context.clone();
        caller.x[0] = u64::from(handle);
        process.update_ready_thread_context(1, caller).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let result = scheduler.run_next_slice_with_services(&mut process, 1, &dispatcher);
        assert_eq!(result.disposition, GuestSchedulerDisposition::ServiceRejected);
        assert_eq!(
            result.svc_result.unwrap().disposition,
            GuestSvcDisposition::Unsupported
        );
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Initialized);
        assert_eq!(scheduler.pending_thread_count(), 0);
    }

    #[test]
    fn start_thread_svc_rolls_back_target_when_queue_ticket_is_exhausted() {
        let mut process = ready_process(&[svc(HorizonSvcId::StartThread as u16)], &[1]);
        process
            .add_thread(
                2,
                A64State { pc: 0x1000, sp: 0x9000, ..A64State::default() },
                GuestThreadState::Initialized,
                28,
                1,
            )
            .unwrap();
        let target_handle = process.register_thread_handle(2).unwrap();
        let mut caller_context = process.thread(1).unwrap().context.clone();
        caller_context.x[0] = u64::from(target_handle);
        process.update_ready_thread_context(1, caller_context).unwrap();

        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(scheduler.enqueue_ready_thread(&process, 1), EnqueueResult::Queued);
        scheduler.next_ticket = u64::MAX;
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        let rejected = scheduler.run_next_slice_with_process_services(&mut process, 1, &dispatcher);
        assert_eq!(rejected.disposition, GuestSchedulerDisposition::QueueAdmissionFailed);
        assert_eq!(process.state(), GuestProcessState::Stopped);
        assert_eq!(process.thread(1).unwrap().state, GuestThreadState::Exited);
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Exited);
        assert_eq!(scheduler.pending_thread_count(), 0);
    }

    #[test]
    fn admission_rejects_unknown_and_duplicate_threads() {
        let process = ready_process(&[NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();

        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 99),
            EnqueueResult::ThreadNotFound
        );
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Duplicate
        );
        assert_eq!(scheduler.pending_thread_count(), 1);
    }

    #[test]
    fn ticket_exhaustion_fails_closed_without_admitting_a_thread() {
        let process = ready_process(&[NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        scheduler.next_ticket = u64::MAX;

        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::TicketExhausted
        );
        assert_eq!(scheduler.pending_thread_count(), 0);
        assert_eq!(scheduler.ready_queue_entry_count(), 0);
    }

    #[test]
    fn zero_budget_does_not_start_or_dequeue_a_thread() {
        let mut process = ready_process(&[NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );

        let result = scheduler.run_next_slice(&mut process, 0);
        assert_eq!(result.disposition, GuestSchedulerDisposition::InvalidBudget);
        assert_eq!(process.state(), GuestProcessState::Ready);
        assert_eq!(process.current_thread_id(), None);
        assert_eq!(scheduler.pending_thread_count(), 1);
        assert_eq!(scheduler.ready_queue_entry_count(), 1);
    }

    #[test]
    fn interpreter_slices_rotate_fifo_and_preserve_per_thread_context() {
        let mut process = ready_process(&[NOP, NOP, NOP, NOP], &[1, 2, 3]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        for id in [1, 2, 3] {
            assert_eq!(
                scheduler.enqueue_ready_thread(&process, id),
                EnqueueResult::Queued
            );
        }

        for expected_id in [1, 2, 3, 1] {
            let result = scheduler.run_next_slice(&mut process, 1);
            assert_eq!(result.disposition, GuestSchedulerDisposition::SliceBudgetYield);
            assert_eq!(result.thread_id, expected_id);
            assert!(result.requeued);
            assert_eq!(process.state(), GuestProcessState::Ready);
        }
        assert_eq!(process.thread(1).unwrap().context.pc, 0x1008);
        assert_eq!(process.thread(2).unwrap().context.pc, 0x1004);
        assert_eq!(process.thread(3).unwrap().context.pc, 0x1004);
        assert_eq!(scheduler.pending_thread_count(), 3);
    }

    #[test]
    fn stale_ticket_is_skipped_after_cancellation() {
        let mut process = ready_process(&[NOP, NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );
        assert!(scheduler.cancel_ready_thread(1));
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );

        let result = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(result.disposition, GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(result.thread_id, 1);
        assert_eq!(process.thread(1).unwrap().context.pc, 0x1004);
    }

    #[test]
    fn stale_thread_id_reuse_cannot_consume_the_old_incarnation_ticket() {
        let mut process = ready_process(&[NOP, NOP, NOP], &[7]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 7),
            EnqueueResult::Queued
        );
        let old_incarnation = process.thread(7).unwrap().incarnation;
        process.remove_ready_thread(7).unwrap();

        let context = A64State {
            pc: 0x1004,
            sp: 0x9000,
            ..A64State::default()
        };
        process
            .add_thread(7, context, GuestThreadState::Ready, 32, 0)
            .unwrap();
        assert_ne!(process.thread(7).unwrap().incarnation, old_incarnation);
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 7),
            EnqueueResult::Queued
        );

        let result = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(result.disposition, GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(result.thread_id, 7);
        assert_eq!(process.thread(7).unwrap().context.pc, 0x1008);
    }

    #[test]
    fn stale_queue_maintenance_is_bounded_and_resumable() {
        let mut process = ready_process(&[NOP, NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();

        for _ in 0..20 {
            assert_eq!(
                scheduler.enqueue_ready_thread(&process, 1),
                EnqueueResult::Queued
            );
            assert!(scheduler.cancel_ready_thread(1));
        }
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );
        assert_eq!(scheduler.ready_queue_entry_count(), 21);

        let bounded = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(
            bounded.disposition,
            GuestSchedulerDisposition::QueueMaintenancePending
        );
        assert_eq!(scheduler.pending_thread_count(), 1);
        assert_eq!(scheduler.ready_queue_entry_count(), 5);

        let resumed = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(
            resumed.disposition,
            GuestSchedulerDisposition::SliceBudgetYield
        );
        assert_eq!(resumed.thread_id, 1);
    }

    #[test]
    fn cancelled_entries_are_cleaned_when_no_runnable_threads_remain() {
        let mut process = ready_process(&[NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();

        for _ in 0..(MAX_READY_QUEUE_ENTRIES_VISITED_PER_TURN + 4) {
            assert_eq!(
                scheduler.enqueue_ready_thread(&process, 1),
                EnqueueResult::Queued
            );
            assert!(scheduler.cancel_ready_thread(1));
        }
        assert_eq!(scheduler.pending_thread_count(), 0);
        assert_eq!(
            scheduler.ready_queue_entry_count(),
            MAX_READY_QUEUE_ENTRIES_VISITED_PER_TURN + 4
        );

        let bounded = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(
            bounded.disposition,
            GuestSchedulerDisposition::QueueMaintenancePending
        );
        assert_eq!(scheduler.ready_queue_entry_count(), 4);

        let completed = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(completed.disposition, GuestSchedulerDisposition::Idle);
        assert_eq!(scheduler.ready_queue_entry_count(), 0);
    }

    #[test]
    fn process_lifecycle_generation_discards_old_queue_and_cpu_state() {
        let mut process = ready_process(&[NOP, NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );
        assert_eq!(
            scheduler.run_next_slice(&mut process, 1).disposition,
            GuestSchedulerDisposition::SliceBudgetYield
        );

        process.reset();
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory
            .map(
                0x1000,
                PAGE_SIZE,
                Permissions::READ_EXECUTE,
                Some(&[NOP.to_le_bytes(), NOP.to_le_bytes()].concat()),
            )
            .unwrap();
        process.create(memory).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process
            .add_thread(
                1,
                A64State {
                    pc: 0x1004,
                    sp: 0xA000,
                    ..A64State::default()
                },
                GuestThreadState::Ready,
                32,
                0,
            )
            .unwrap();

        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );
        let result = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(result.disposition, GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(process.thread(1).unwrap().context.pc, 0x1008);
    }

    #[test]
    fn unhandled_svc_is_returned_as_a_kernel_boundary_without_requeue() {
        let mut process = ready_process(&[svc(0x55)], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );

        let result = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(
            result.disposition,
            GuestSchedulerDisposition::KernelServiceBoundary
        );
        assert!(matches!(result.cpu_exit, Some(CpuExit::SupervisorCall { immediate: 0x55 })));
        assert_eq!(scheduler.pending_thread_count(), 0);
        assert_eq!(process.thread(1).unwrap().context.pc, 0x1004);
        assert_eq!(process.state(), GuestProcessState::Ready);
    }

    #[test]
    fn handled_svc_commits_context_and_requeues_the_thread() {
        let mut process = ready_process(&[svc(0x20), NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(dispatcher.register_verified(
            0x20,
            "phase 3.14 deterministic guest scheduler test",
            |context| {
                context.x[0] = 0xC0DE;
                Ok(GuestSvcDisposition::Handled)
            }
        ));
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );

        let result =
            scheduler.run_next_slice_with_services(&mut process, 1, &dispatcher);
        assert_eq!(result.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            result.svc_result.unwrap().disposition,
            GuestSvcDisposition::Handled
        );
        assert!(result.requeued);
        assert_eq!(process.thread(1).unwrap().context.x[0], 0xC0DE);
        assert_eq!(process.thread(1).unwrap().context.pc, 0x1004);
        assert_eq!(scheduler.pending_thread_count(), 1);

        let next = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(next.disposition, GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(process.thread(1).unwrap().context.pc, 0x1008);
    }

    #[test]
    fn unsupported_svc_is_rejected_and_never_implicitly_requeued() {
        let mut process = ready_process(&[svc(0x66), NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        let dispatcher = GuestSvcDispatcher::new();
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );

        let result =
            scheduler.run_next_slice_with_services(&mut process, 1, &dispatcher);
        assert_eq!(result.disposition, GuestSchedulerDisposition::ServiceRejected);
        assert_eq!(
            result.svc_result.unwrap().disposition,
            GuestSvcDisposition::Unsupported
        );
        assert_eq!(scheduler.pending_thread_count(), 0);
        assert_eq!(process.thread(1).unwrap().state, GuestThreadState::Ready);
    }

    #[test]
    fn verified_exit_thread_retires_only_the_selected_thread() {
        let mut process = ready_process(&[svc(0x0A), NOP], &[1, 2]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        process
            .update_ready_thread_context(
                2,
                A64State {
                    pc: 0x1004,
                    sp: 0x8000,
                    ..A64State::default()
                },
            )
            .unwrap();
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 2),
            EnqueueResult::Queued
        );

        let exit = scheduler.run_next_slice_with_services(&mut process, 1, &dispatcher);
        assert_eq!(exit.disposition, GuestSchedulerDisposition::ThreadExited);
        assert_eq!(process.thread(1).unwrap().state, GuestThreadState::Exited);
        assert_eq!(scheduler.pending_thread_count(), 1);

        let next = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(next.thread_id, 2);
        assert_eq!(next.disposition, GuestSchedulerDisposition::SliceBudgetYield);
    }

    #[test]
    fn verified_exit_process_stops_and_clears_all_ready_work() {
        let mut process = ready_process(&[svc(0x07), NOP], &[1, 2]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 2),
            EnqueueResult::Queued
        );

        let exit = scheduler.run_next_slice_with_services(&mut process, 1, &dispatcher);
        assert_eq!(exit.disposition, GuestSchedulerDisposition::ProcessStopped);
        assert_eq!(process.state(), GuestProcessState::Stopped);
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Exited);
        assert_eq!(scheduler.pending_thread_count(), 0);
        assert_eq!(scheduler.ready_queue_entry_count(), 0);
    }

    #[test]
    fn interpreter_fault_is_terminal_and_clears_queued_work() {
        let mut process = ready_process(&[0xFFFF_FFFF], &[1, 2]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        for id in [1, 2] {
            assert_eq!(
                scheduler.enqueue_ready_thread(&process, id),
                EnqueueResult::Queued
            );
        }

        let result = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(result.disposition, GuestSchedulerDisposition::ProcessFaulted);
        assert_eq!(process.state(), GuestProcessState::Faulted);
        assert_eq!(scheduler.pending_thread_count(), 0);
        assert_eq!(scheduler.ready_queue_entry_count(), 0);
    }

    #[test]
    fn blocked_thread_is_not_requeued() {
        let mut process = ready_process(&[svc(0x20), NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(dispatcher.register_verified(
            0x20,
            "phase 3.14 deterministic blocked-thread fixture",
            |_| Ok(GuestSvcDisposition::Blocked)
        ));
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued
        );

        let result =
            scheduler.run_next_slice_with_services(&mut process, 1, &dispatcher);
        assert_eq!(result.disposition, GuestSchedulerDisposition::ThreadBlocked);
        assert_eq!(process.thread(1).unwrap().state, GuestThreadState::Blocked);
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::ThreadNotReady
        );
        assert_eq!(scheduler.pending_thread_count(), 0);
    }

    #[test]
    fn event_svc_dispatch_creates_signals_resets_and_closes_event_pair() {
        let metadata = authenticated_test_metadata();
        let mut process = ready_process_for_event_svc(&metadata);
        let mut scheduler = GuestRoundRobinScheduler::new();
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut resources = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestThreadEntropy;
        let mut thread_runtime = GuestThreadSvcRuntime::new(
            &mut resources,
            authenticated_test_thread_policy(&metadata),
            &mut entropy,
        );
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued,
        );

        let created = scheduler.run_next_slice_with_thread_and_sync_services(
            &mut process, 1, &dispatcher, &mut thread_runtime, &mut sync_runtime,
        );
        assert_eq!(created.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            created.svc_result.unwrap().svc_number,
            crate::guest_sync_abi::HorizonSyncSvcId::CreateEvent as u32,
        );
        assert_eq!(process.thread(1).unwrap().context.x[0], 0);

        let mut handle_bytes = [0u8; 8];
        process.address_space().unwrap().read(0x8100, &mut handle_bytes).unwrap();
        let write_handle = u32::from_le_bytes(handle_bytes[..4].try_into().unwrap());
        let read_handle = u32::from_le_bytes(handle_bytes[4..].try_into().unwrap());
        assert_ne!(write_handle, 0);
        assert_ne!(read_handle, 0);
        assert_ne!(write_handle, read_handle);
        assert_eq!(sync_runtime.endpoint_count(), 2);
        assert_eq!(sync_runtime.signal_count(), 1);

        let mut context = process.thread(1).unwrap().context.clone();
        context.x[0] = u64::from(write_handle);
        process.update_ready_thread_context(1, context).unwrap();
        let signaled = scheduler.run_next_slice_with_thread_and_sync_services(
            &mut process, 1, &dispatcher, &mut thread_runtime, &mut sync_runtime,
        );
        assert_eq!(signaled.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            signaled.svc_result.unwrap().svc_number,
            crate::guest_sync_abi::HorizonSyncSvcId::SignalEvent as u32,
        );
        assert_eq!(sync_runtime.is_signaled(&process, read_handle), Ok(true));

        let mut context = process.thread(1).unwrap().context.clone();
        context.x[0] = u64::from(read_handle);
        process.update_ready_thread_context(1, context).unwrap();
        let reset = scheduler.run_next_slice_with_thread_and_sync_services(
            &mut process, 1, &dispatcher, &mut thread_runtime, &mut sync_runtime,
        );
        assert_eq!(reset.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            reset.svc_result.unwrap().svc_number,
            crate::guest_sync_abi::HorizonSyncSvcId::ResetSignal as u32,
        );
        assert_eq!(sync_runtime.is_signaled(&process, write_handle), Ok(false));

        // ClearEvent accepts the readable endpoint and stays idempotent.
        let clear = scheduler.run_next_slice_with_thread_and_sync_services(
            &mut process, 1, &dispatcher, &mut thread_runtime, &mut sync_runtime,
        );
        assert_eq!(clear.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            clear.svc_result.unwrap().svc_number,
            crate::guest_sync_abi::HorizonSyncSvcId::ClearEvent as u32,
        );
        assert_eq!(sync_runtime.is_signaled(&process, write_handle), Ok(false));

        let mut context = process.thread(1).unwrap().context.clone();
        context.x[0] = u64::from(write_handle);
        process.update_ready_thread_context(1, context).unwrap();
        let close_write = scheduler.run_next_slice_with_thread_and_sync_services(
            &mut process, 1, &dispatcher, &mut thread_runtime, &mut sync_runtime,
        );
        assert_eq!(close_write.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(sync_runtime.endpoint_count(), 1);
        assert_eq!(sync_runtime.signal_count(), 1);

        let mut context = process.thread(1).unwrap().context.clone();
        context.x[0] = u64::from(read_handle);
        process.update_ready_thread_context(1, context).unwrap();
        let close_read = scheduler.run_next_slice_with_thread_and_sync_services(
            &mut process, 1, &dispatcher, &mut thread_runtime, &mut sync_runtime,
        );
        assert_eq!(close_read.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(sync_runtime.endpoint_count(), 0);
        assert_eq!(sync_runtime.signal_count(), 0);
        assert_eq!(process.handle_count(), 0);
    }

    #[test]
    fn blocked_waiter_is_resumed_by_signal_and_requeued_with_guest_result() {
        let (mut process, mut sync_runtime, write_handle, read_handle) =
            ready_process_with_waiter_and_signaler();
        let mut scheduler = GuestRoundRobinScheduler::new();
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 2),
            EnqueueResult::Queued,
        );
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued,
        );

        let wait = scheduler.run_next_slice_with_sync_services(
            &mut process, 1, &dispatcher, &mut sync_runtime,
        );
        assert_eq!(wait.disposition, GuestSchedulerDisposition::ThreadBlocked);
        assert_eq!(
            wait.svc_result.unwrap().svc_number,
            crate::guest_sync_abi::HorizonSyncSvcId::WaitSynchronization as u32,
        );
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Blocked);
        assert_eq!(sync_runtime.pending_wait_count(), 1);

        let signal = scheduler.run_next_slice_with_sync_services(
            &mut process, 1, &dispatcher, &mut sync_runtime,
        );
        assert_eq!(signal.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            signal.svc_result.unwrap().svc_number,
            crate::guest_sync_abi::HorizonSyncSvcId::SignalEvent as u32,
        );
        assert_eq!(sync_runtime.pending_wait_count(), 0);
        assert_eq!(sync_runtime.queued_completion_count(), 0);
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Ready);
        assert_eq!(
            process.thread(2).unwrap().context.x[0],
            GuestSyncSvcResult::Success as u32 as u64,
        );

        let mut index_bytes = [0u8; 4];
        process.address_space().unwrap().read(0x8100, &mut index_bytes).unwrap();
        assert_eq!(i32::from_le_bytes(index_bytes), 0);
        assert_eq!(sync_runtime.is_signaled(&process, read_handle), Ok(true));

        // The completed waiter is admitted before the signaling thread's
        // normal slice requeue, so FIFO selection gives the waiter the next turn.
        let resumed = scheduler.run_next_slice_with_sync_services(
            &mut process, 1, &dispatcher, &mut sync_runtime,
        );
        assert_eq!(resumed.thread_id, 2);
        assert_eq!(resumed.disposition, GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Ready);
        assert_ne!(write_handle, read_handle);
    }

    #[test]
    fn terminal_thread_svc_completes_and_requeues_thread_waiter() {
        let (mut process, mut sync_runtime, target_handle) =
            ready_process_with_thread_waiter_and_exiting_target();
        let mut scheduler = GuestRoundRobinScheduler::new();
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 2),
            EnqueueResult::Queued,
        );
        assert_eq!(
            scheduler.enqueue_ready_thread(&process, 1),
            EnqueueResult::Queued,
        );

        let wait = scheduler.run_next_slice_with_sync_services(
            &mut process, 1, &dispatcher, &mut sync_runtime,
        );
        assert_eq!(wait.disposition, GuestSchedulerDisposition::ThreadBlocked);
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Blocked);
        assert_eq!(sync_runtime.pending_wait_count(), 1);

        let exit = scheduler.run_next_slice_with_sync_services(
            &mut process, 1, &dispatcher, &mut sync_runtime,
        );
        assert_eq!(exit.disposition, GuestSchedulerDisposition::ThreadExited);
        assert_eq!(exit.thread_id, 1);
        assert_eq!(process.thread(1).unwrap().state, GuestThreadState::Exited);
        assert_eq!(sync_runtime.pending_wait_count(), 0);
        assert_eq!(sync_runtime.queued_completion_count(), 0);
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Ready);
        assert_eq!(
            process.thread(2).unwrap().context.x[0],
            GuestSyncSvcResult::Success as u32 as u64,
        );

        let mut index_bytes = [0u8; 4];
        process.address_space().unwrap().read(0x8100, &mut index_bytes).unwrap();
        assert_eq!(i32::from_le_bytes(index_bytes), 0);
        assert_eq!(process.resolve_thread_handle(target_handle), Ok(1));

        let resumed = scheduler.run_next_slice_with_sync_services(
            &mut process, 1, &dispatcher, &mut sync_runtime,
        );
        assert_eq!(resumed.thread_id, 2);
        assert_eq!(resumed.disposition, GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(process.thread(2).unwrap().state, GuestThreadState::Ready);
    }

    #[test]
    fn external_process_terminal_notification_resumes_waiting_guest_thread() {
        let (mut waiter, mut target, mut sync_runtime) =
            ready_process_with_external_process_wait();
        let mut scheduler = GuestRoundRobinScheduler::new();
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        assert_eq!(
            scheduler.enqueue_ready_thread(&waiter, 1),
            EnqueueResult::Queued,
        );

        let blocked = scheduler.run_next_slice_with_sync_services(
            &mut waiter, 1, &dispatcher, &mut sync_runtime,
        );
        assert_eq!(blocked.disposition, GuestSchedulerDisposition::ThreadBlocked);
        assert_eq!(waiter.thread(1).unwrap().state, GuestThreadState::Blocked);
        assert_eq!(sync_runtime.pending_wait_count(), 1);

        target.request_stop().unwrap();
        assert!(sync_runtime.notify_process_terminal(&waiter, &target));
        assert_eq!(sync_runtime.pending_wait_count(), 0);
        assert_eq!(sync_runtime.queued_completion_count(), 1);

        let resumed = scheduler.run_next_slice_with_sync_services(
            &mut waiter, 1, &dispatcher, &mut sync_runtime,
        );
        assert_eq!(resumed.disposition, GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(resumed.thread_id, 1);
        assert_eq!(waiter.thread(1).unwrap().state, GuestThreadState::Ready);
        assert_eq!(
            waiter.thread(1).unwrap().context.x[0],
            GuestSyncSvcResult::Success as u32 as u64,
        );
        let mut index_bytes = [0u8; 4];
        waiter.address_space().unwrap().read(0x8100, &mut index_bytes).unwrap();
        assert_eq!(i32::from_le_bytes(index_bytes), 0);
        assert_eq!(sync_runtime.queued_completion_count(), 0);
    }

    fn make_blocked_process() -> GuestProcessSession {
        let mut process = ready_process(&[NOP], &[1]);
        process.start_thread(1).unwrap();
        process.block_thread(1).unwrap();
        assert_eq!(process.state(), GuestProcessState::Ready);
        assert_eq!(process.thread(1).unwrap().state, GuestThreadState::Blocked);
        process
    }

    #[test]
    fn wake_blocked_thread_atomically_admits_ready_work() {
        let mut process = make_blocked_process();
        let mut scheduler = GuestRoundRobinScheduler::new();

        assert_eq!(
            scheduler.wake_blocked_thread(&mut process, 1),
            EnqueueResult::Queued,
        );
        assert_eq!(process.thread(1).unwrap().state, GuestThreadState::Ready);
        assert!(scheduler.contains(1));
        assert_eq!(scheduler.pending_thread_count(), 1);

        let step = scheduler.run_next_slice(&mut process, 1);
        assert_eq!(step.disposition, GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(step.thread_id, 1);
        assert_eq!(process.thread(1).unwrap().state, GuestThreadState::Ready);
    }

    #[test]
    fn failed_wake_admission_restores_blocked_state() {
        let mut process = make_blocked_process();
        let mut scheduler = GuestRoundRobinScheduler::new();
        // A saturated ticket counter deterministically exercises queue failure
        // after the process has already transitioned Blocked -> Ready.
        scheduler.next_ticket = u64::MAX;

        assert_eq!(
            scheduler.wake_blocked_thread(&mut process, 1),
            EnqueueResult::TicketExhausted,
        );
        assert_eq!(process.thread(1).unwrap().state, GuestThreadState::Blocked);
        assert!(!scheduler.contains(1));
        assert_eq!(scheduler.pending_thread_count(), 0);
        assert_eq!(scheduler.ready_queue_entry_count(), 0);
    }

    #[test]
    fn wake_rejects_non_blocked_or_missing_threads_without_queue_mutation() {
        let mut process = ready_process(&[NOP], &[1]);
        let mut scheduler = GuestRoundRobinScheduler::new();
        assert_eq!(
            scheduler.wake_blocked_thread(&mut process, 1),
            EnqueueResult::ThreadNotReady,
        );
        assert_eq!(
            scheduler.wake_blocked_thread(&mut process, 99),
            EnqueueResult::ThreadNotFound,
        );
        assert_eq!(scheduler.pending_thread_count(), 0);
    }

    #[test]
    fn abi_layout_and_scheduler_bounds_are_stable() {
        assert!(GuestRoundRobinScheduler::abi_self_check());
        assert_eq!(
            core::mem::size_of::<GuestSchedulerDisposition>(),
            core::mem::size_of::<u8>()
        );
        assert_eq!(MAX_READY_QUEUE_ENTRIES_VISITED_PER_TURN, 16);
    }
}
