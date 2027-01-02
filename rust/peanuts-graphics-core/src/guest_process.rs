//! Rust-owned guest-process and thread lifecycle bookkeeping.
//!
//! This layer owns saved AArch64 thread contexts and guest address-space
//! lifetime. It deliberately does not schedule, execute or preempt threads;
//! those responsibilities belong to the later cooperative scheduler layer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_GUEST_ADDRESS_SPACE_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_GUEST_TRANSFER_MEMORY_ID: AtomicU64 = AtomicU64::new(1);

use crate::a64_cpu::{A64State, CpuExit};
use crate::guest_memory::{
    GuestMemory, GuestMemoryRegionIdentity, GuestMemorySharedRegion, MemoryError, Permissions,
    PAGE_SIZE,
};
use crate::guest_thread_resources::{
    GuestThreadLocalRegionProvider, GuestThreadResourceError,
};
use crate::npdm::AuthenticatedNpdmMetadata;
use crate::guest_handles::{
    GuestHandle, GuestHandleError, GuestHandleObject, GuestHandleTable, GuestHandleType,
};
use crate::horizon_svc::{GuestSvcDisposition, GuestSvcResult, GuestSvcContext};

/// Priority/core limits mirror the repository's Horizon thread SVC ABI:
/// priorities 0..=63 and four virtual cores.
pub const HIGHEST_THREAD_PRIORITY: i32 = 0;
pub const LOWEST_THREAD_PRIORITY: i32 = 63;
pub const VIRTUAL_CORE_COUNT: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GuestProcessState {
    Empty = 0,
    Created = 1,
    Loading = 2,
    Ready = 3,
    Running = 4,
    Stopping = 5,
    Stopped = 6,
    Faulted = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GuestThreadState {
    Initialized = 0,
    Ready = 1,
    Running = 2,
    Blocked = 3,
    Exited = 4,
    Faulted = 5,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestThreadRecord {
    pub id: u64,
    /// Monotonic session-local identity; changes when a thread ID is reused.
    pub incarnation: u64,
    pub context: A64State,
    pub state: GuestThreadState,
    pub priority: i32,
    pub ideal_core_id: i32,
    pub last_exit: Option<CpuExit>,
    /// Reserved host-side processor slot, present only while execution resources are leased.
    pub processor_slot: Option<usize>,
    /// Guest TPIDRRO_EL0 thread-local region owned by the resource manager.
    pub thread_local_region: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestThreadStartError {
    InvalidHandle,
    InvalidState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestProcessError {
    InvalidState,
    InvalidProcessId,
    InvalidThreadId,
    DuplicateThreadId,
    ThreadIncarnationExhausted,
    ThreadNotFound,
    Handle(GuestHandleError),
    DuplicateThreadHandle,
    DuplicateProcessHandle,
    StaleThreadHandle,
    ThreadHasOpenHandles,
    ThreadResourcesNotRetired,
    InvalidThreadState,
    InvalidPriority,
    InvalidCoreId,
    InvalidExit,
    AddressSpaceNotOwned,
    AddressSpaceStillInUse,
    InvalidTransferMemory,
    InvalidTransferMemoryPermission,
    AllocationFailure,
}

/// Exact, generation-qualified source range retained by a process-owned
/// Horizon transfer-memory object. MapTransferMemory creates shared virtual
/// aliases over the same lazily committed GuestMemory page slots; the captured
/// identity prevents a stale handle from retargeting an unmapped/remapped range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestTransferMemoryInfo {
    pub(crate) object_id: u64,
    pub(crate) address: u64,
    pub(crate) size: u64,
    /// Horizon MemoryPermission bits: read=1, write=2. Execute is never valid.
    pub(crate) permission: u32,
    pub(crate) region: GuestMemoryRegionIdentity,
    /// Originating process incarnation. Only that process must still have the
    /// original mapping; imported aliases use the pinned backing directly.
    pub(crate) source_process_id: u64,
    pub(crate) source_process_generation: u64,
}

/// Cross-process transfer snapshot. The backing holds shared sparse page slots,
/// not a copy of the original guest bytes.
#[derive(Clone, Debug)]
pub(crate) struct GuestTransferMemoryTransfer {
    pub(crate) info: GuestTransferMemoryInfo,
    pub(crate) backing: GuestMemorySharedRegion,
}

/// Sorted per-process thread index with fallible growth. Keeping entries
/// ordered preserves stable thread-ID enumeration while avoiding infallible
/// BTreeMap node allocation.
#[derive(Debug, Default)]
struct GuestThreadMap<V> {
    entries: Vec<(u64, V)>,
}

impl<V> GuestThreadMap<V> {
    fn new() -> Self { Self { entries: Vec::new() } }
    fn len(&self) -> usize { self.entries.len() }
    fn is_empty(&self) -> bool { self.entries.is_empty() }
    fn clear(&mut self) { self.entries.clear() }
    fn contains_key(&self, key: &u64) -> bool {
        self.entries.binary_search_by_key(key, |(id, _)| *id).is_ok()
    }
    fn get(&self, key: &u64) -> Option<&V> {
        let index = self.entries.binary_search_by_key(key, |(id, _)| *id).ok()?;
        Some(&self.entries[index].1)
    }
    fn get_mut(&mut self, key: &u64) -> Option<&mut V> {
        let index = self.entries.binary_search_by_key(key, |(id, _)| *id).ok()?;
        Some(&mut self.entries[index].1)
    }
    fn try_insert(&mut self, key: u64, value: V) -> Result<(), GuestProcessError> {
        self.try_insert_with(key, value, |entries, additional| {
            entries.try_reserve(additional).map_err(|_| ())
        })
    }

    fn try_insert_with(
        &mut self,
        key: u64,
        value: V,
        reserve: impl FnOnce(&mut Vec<(u64, V)>, usize) -> Result<(), ()>,
    ) -> Result<(), GuestProcessError> {
        let index = match self.entries.binary_search_by_key(&key, |(id, _)| *id) {
            Ok(_) => return Err(GuestProcessError::DuplicateThreadId),
            Err(index) => index,
        };
        reserve(&mut self.entries, 1)
            .map_err(|_| GuestProcessError::AllocationFailure)?;
        self.entries.insert(index, (key, value));
        Ok(())
    }
    fn remove(&mut self, key: &u64) -> Option<V> {
        let index = self.entries.binary_search_by_key(key, |(id, _)| *id).ok()?;
        Some(self.entries.remove(index).1)
    }
    fn keys(&self) -> impl Iterator<Item = &u64> {
        self.entries.iter().map(|(id, _)| id)
    }
    fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, value)| value)
    }
    fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.entries.iter_mut().map(|(_, value)| value)
    }
    fn iter(&self) -> impl Iterator<Item = (&u64, &V)> {
        self.entries.iter().map(|(id, value)| (id, value))
    }
}

/// Single-owner process lifecycle and saved-thread-context table.
///
/// This mirrors the narrow responsibilities of the prior session layer:
/// state transitions and context storage only. It is not a Horizon kernel
/// scheduler and does not create host threads.
pub struct GuestProcessSession {
    state: GuestProcessState,
    address_space: Option<GuestMemory>,
    address_space_owner_process_id: u64,
    authenticated_program_id: Option<u64>,
    address_space_identity: u64,
    destroyed_address_space_identity: u64,
    destroyed_address_space_generation: u64,
    lifecycle_generation: u64,
    process_started: bool,
    next_thread_incarnation: u64,
    current_thread_id: Option<u64>,
    threads: GuestThreadMap<GuestThreadRecord>,
    handles: GuestHandleTable,
    transfer_memories: HashMap<u64, GuestTransferMemoryInfo>,
    transfer_memory_backings: HashMap<u64, GuestMemorySharedRegion>,
}

impl Default for GuestProcessSession {
    fn default() -> Self {
        Self::new()
    }
}

/// Bridge the Rust retryable TLR registry to the concrete process-owned guest
/// address space. The manager process identity plus the session lifecycle
/// generation prevents cleanup from crossing a reset/recreated process.
impl GuestThreadLocalRegionProvider for GuestProcessSession {
    fn lifecycle_identity(&self) -> u64 {
        if self.address_space.is_some() && self.address_space_owner_process_id != 0 {
            self.address_space_identity
        } else {
            0
        }
    }

    fn lifecycle_generation(&self) -> u64 {
        self.lifecycle_generation
    }

    fn allocate_thread_local_region(
        &mut self,
    ) -> Result<u64, GuestThreadResourceError> {
        if self.state != GuestProcessState::Ready
            || self.address_space_owner_process_id == 0
        {
            return Err(GuestThreadResourceError::InvalidAddressSpace);
        }
        self.address_space.as_mut()
            .ok_or(GuestThreadResourceError::InvalidAddressSpace)?
            .allocate_thread_local_region()
            .map_err(|error| match error {
                MemoryError::AllocationFailure => GuestThreadResourceError::AllocationFailure,
                MemoryError::BudgetExceeded | MemoryError::BackingBudgetExceeded => {
                    GuestThreadResourceError::OutOfThreadResources
                }
                _ => GuestThreadResourceError::InvariantFailure,
            })
    }

    fn release_thread_local_region(&mut self, address: u64) -> bool {
        self.address_space.as_mut()
            .is_some_and(|memory| memory.release_thread_local_region(address).is_ok())
    }
}


impl GuestProcessSession {
    pub fn new() -> Self {
        Self {
            state: GuestProcessState::Empty,
            address_space: None,
            address_space_owner_process_id: 0,
            authenticated_program_id: None,
            address_space_identity: 0,
            destroyed_address_space_identity: 0,
            destroyed_address_space_generation: 0,
            lifecycle_generation: 0,
            process_started: false,
            next_thread_incarnation: 1,
            current_thread_id: None,
            threads: GuestThreadMap::new(),
            handles: GuestHandleTable::new(),
            transfer_memories: HashMap::new(),
            transfer_memory_backings: HashMap::new(),
        }
    }

    pub fn create(&mut self, address_space: GuestMemory) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Empty || self.address_space.is_some() {
            return Err(GuestProcessError::InvalidState);
        }
        let identity = NEXT_GUEST_ADDRESS_SPACE_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1)
            })
            .map_err(|_| GuestProcessError::InvalidProcessId)?;
        if identity == 0 {
            return Err(GuestProcessError::InvalidProcessId);
        }
        self.advance_lifecycle_generation();
        self.address_space_identity = identity;
        self.address_space = Some(address_space);
        self.state = GuestProcessState::Created;
        Ok(())
    }

    /// Bind the session address space to exactly one manager process.
    /// The owner remains recorded after release until reset for diagnostics.
    pub fn bind_address_space_owner(
        &mut self,
        process_id: u64,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Created
            || self.address_space.is_none()
            || process_id == 0
            || self.address_space_owner_process_id != 0
        {
            return Err(GuestProcessError::InvalidProcessId);
        }
        self.address_space_owner_process_id = process_id;
        Ok(())
    }

    /// Bind an opaque, authenticated NPDM capability to this process before
    /// it becomes Ready. This prevents a thread policy for one title from
    /// being reused against another address space.
    pub fn bind_authenticated_program_metadata(
        &mut self,
        metadata: &AuthenticatedNpdmMetadata,
    ) -> Result<(), GuestProcessError> {
        if !matches!(self.state, GuestProcessState::Created | GuestProcessState::Loading)
            || self.address_space.is_none()
            || !self.threads.is_empty()
            || self.authenticated_program_id.is_some()
            || metadata.program_id() == 0
        {
            return Err(GuestProcessError::InvalidState);
        }
        self.authenticated_program_id = Some(metadata.program_id());
        Ok(())
    }

    pub fn authenticated_program_id(&self) -> Option<u64> {
        self.authenticated_program_id
    }

    pub fn owns_address_space(&self, process_id: u64) -> bool {
        process_id != 0
            && process_id == self.address_space_owner_process_id
            && self.address_space.is_some()
    }

    pub fn address_space_owner_process_id(&self) -> u64 {
        self.address_space_owner_process_id
    }

    pub fn address_space(&self) -> Option<&GuestMemory> {
        self.address_space.as_ref()
    }

    pub(crate) fn memory_pools(&self) -> Option<crate::guest_memory_pools::GuestMemoryPools> {
        self.address_space.as_ref().and_then(GuestMemory::memory_pools)
    }

    pub fn address_space_mut(&mut self) -> Option<&mut GuestMemory> {
        self.address_space.as_mut()
    }

    pub fn has_address_space(&self) -> bool {
        self.address_space.is_some()
    }

    /// Last address-space epoch explicitly destroyed by release_address_space
    /// or reset. Its identity survives until the next successful destruction.
    pub(crate) fn destroyed_address_space_epoch(&self) -> Option<(u64, u64)> {
        if self.destroyed_address_space_identity == 0
            || self.destroyed_address_space_generation == 0
        {
            None
        } else {
            Some((
                self.destroyed_address_space_identity,
                self.destroyed_address_space_generation,
            ))
        }
    }

    pub fn begin_loading(&mut self) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Created {
            return Err(GuestProcessError::InvalidState);
        }
        self.state = GuestProcessState::Loading;
        Ok(())
    }

    pub fn finish_loading(&mut self) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Loading || self.address_space.is_none() {
            return Err(GuestProcessError::InvalidState);
        }
        self.state = GuestProcessState::Ready;
        Ok(())
    }

    pub fn add_thread(
        &mut self,
        id: u64,
        context: A64State,
        initial_state: GuestThreadState,
        priority: i32,
        ideal_core_id: i32,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        if id == 0 {
            return Err(GuestProcessError::InvalidThreadId);
        }
        if self.threads.contains_key(&id) {
            return Err(GuestProcessError::DuplicateThreadId);
        }
        if initial_state != GuestThreadState::Ready
            && initial_state != GuestThreadState::Initialized
        {
            return Err(GuestProcessError::InvalidThreadState);
        }
        if !(HIGHEST_THREAD_PRIORITY..=LOWEST_THREAD_PRIORITY).contains(&priority) {
            return Err(GuestProcessError::InvalidPriority);
        }
        if !(0..VIRTUAL_CORE_COUNT).contains(&ideal_core_id) {
            return Err(GuestProcessError::InvalidCoreId);
        }

        let incarnation = self.next_thread_incarnation;
        self.next_thread_incarnation = self
            .next_thread_incarnation
            .checked_add(1)
            .ok_or(GuestProcessError::ThreadIncarnationExhausted)?;

        self.threads.try_insert(
            id,
            GuestThreadRecord {
                id,
                incarnation,
                context,
                state: initial_state,
                priority,
                ideal_core_id,
                last_exit: None,
                processor_slot: None,
                thread_local_region: None,
            },
        )?;
        Ok(())
    }

    /// Set the two entry arguments of a newly-created Ready thread before it
    /// becomes scheduler-visible. Switch NSO startup requires X0=null and
    /// X1=the guest handle of the main thread.
    pub(crate) fn set_ready_thread_entry_arguments(
        &mut self,
        id: u64,
        argument0: u64,
        argument1: u64,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready || self.current_thread_id.is_some() {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Ready {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.context.x[0] = argument0;
        record.context.x[1] = argument1;
        Ok(())
    }

    /// Roll back a just-created thread before it becomes scheduler-visible.
    pub fn remove_ready_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        self.remove_thread_in_state(id, GuestThreadState::Ready)
    }

    pub fn remove_initialized_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        self.remove_thread_in_state(id, GuestThreadState::Initialized)
    }

    /// Reclaim the session record only after the scheduler observed termination.
    pub fn remove_exited_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        self.remove_thread_in_state(id, GuestThreadState::Exited)
    }

    fn remove_thread_in_state(
        &mut self,
        id: u64,
        expected: GuestThreadState,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != expected || self.current_thread_id == Some(id) {
            return Err(GuestProcessError::InvalidThreadState);
        }
        if self.handles.thread_reference_count(id, record.incarnation) != 0 {
            return Err(GuestProcessError::ThreadHasOpenHandles);
        }
        if record.processor_slot.is_some() || record.thread_local_region.is_some() {
            return Err(GuestProcessError::ThreadResourcesNotRetired);
        }
        self.threads.remove(&id);
        Ok(())
    }

    /// Attach the process executor's processor/TLR lease to an unstarted child.
    /// Resource ownership remains with GuestThreadResourceManager; this record
    /// prevents ordinary session cleanup from bypassing its release protocol.
    pub(crate) fn set_thread_resource_lease(
        &mut self,
        id: u64,
        processor_slot: Option<usize>,
        thread_local_region: Option<u64>,
    ) -> Result<(), GuestProcessError> {
        if !matches!(
            self.state,
            GuestProcessState::Ready
                | GuestProcessState::Stopping
                | GuestProcessState::Stopped
                | GuestProcessState::Faulted
        ) {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        record.processor_slot = processor_slot;
        record.thread_local_region = thread_local_region;
        Ok(())
    }

    /// Clear resource annotations only after the process address space has
    /// actually been destroyed and the external resource ledger is retired.
    pub(crate) fn clear_thread_resource_leases_after_address_space_destroyed(
        &mut self,
    ) -> Result<(), GuestProcessError> {
        if self.address_space.is_some() {
            return Err(GuestProcessError::AddressSpaceStillInUse);
        }
        for record in self.threads.values_mut() {
            record.processor_slot = None;
            record.thread_local_region = None;
        }
        Ok(())
    }

    pub fn contains_thread(&self, id: u64) -> bool {
        self.threads.contains_key(&id)
    }

    pub fn thread(&self, id: u64) -> Option<&GuestThreadRecord> {
        self.threads.get(&id)
    }

    pub fn thread_count(&self) -> usize {
        self.threads.len()
    }

    pub fn live_thread_count(&self) -> usize {
        self.threads
            .values()
            .filter(|record| {
                record.state != GuestThreadState::Exited
                    && record.state != GuestThreadState::Faulted
            })
            .count()
    }

    /// Register one typed process-owned handle for an existing thread.
    /// A thread incarnation is captured so a later reused numeric ID cannot
    /// make an old handle refer to the replacement thread.
    pub fn register_thread_handle(
        &mut self,
        thread_id: u64,
    ) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get(&thread_id).ok_or(GuestProcessError::ThreadNotFound)?;
        if self.handles.thread_reference_count(thread_id, record.incarnation) != 0 {
            return Err(GuestProcessError::DuplicateThreadHandle);
        }
        self.handles
            .insert(GuestHandleObject::Thread {
                thread_id,
                thread_incarnation: record.incarnation,
            })
            .map_err(GuestProcessError::Handle)
    }

    /// Insert a wait-only thread capability imported from another process.
    /// The process generation and thread incarnation prevent recycled IDs from
    /// satisfying a wait for the original remote thread.
    pub fn insert_thread_wait_handle_identity(
        &mut self,
        process_id: u64,
        process_generation: u64,
        thread_id: u64,
        thread_incarnation: u64,
    ) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        if process_id == 0 || process_generation == 0 {
            return Err(GuestProcessError::InvalidProcessId);
        }
        if thread_id == 0 || thread_incarnation == 0 {
            return Err(GuestProcessError::ThreadNotFound);
        }
        self.handles.insert(GuestHandleObject::ThreadWait {
            process_id,
            process_generation,
            thread_id,
            thread_incarnation,
        }).map_err(GuestProcessError::Handle)
    }

    /// Register the process object for the currently bound process generation.
    pub fn register_process_handle(&mut self) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        let process_id = self.address_space_owner_process_id;
        let process_generation = self.process_object_generation();
        if process_id == 0 || process_generation == 0 {
            return Err(GuestProcessError::InvalidProcessId);
        }
        if self.handles.process_reference_count(process_id, process_generation) != 0 {
            return Err(GuestProcessError::DuplicateProcessHandle);
        }
        self.insert_process_handle_identity(process_id, process_generation)
    }

    /// Import a process-object identity supplied by the Rust process
    /// manager. The caller owns this process's handle table; the imported
    /// identity may refer to a different GuestProcessSession.
    pub fn insert_process_handle_identity(
        &mut self,
        process_id: u64,
        process_generation: u64,
    ) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready
            || process_id == 0
            || process_generation == 0
        {
            return Err(GuestProcessError::InvalidProcessId);
        }
        self.handles.insert(GuestHandleObject::Process {
            process_id,
            process_generation,
        }).map_err(GuestProcessError::Handle)
    }

    /// Insert a typed event handle into this process's existing handle table.
    pub fn insert_event_handle(
        &mut self,
        object_id: u64,
    ) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        self.handles.insert(GuestHandleObject::Event { object_id })
            .map_err(GuestProcessError::Handle)
    }

    /// Insert a typed client-session handle into the existing process handle table.
    pub fn insert_session_handle(
        &mut self,
        object_id: u64,
    ) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        self.handles.insert(GuestHandleObject::Session { object_id })
            .map_err(GuestProcessError::Handle)
    }

    /// Insert a typed service-server port handle returned by SM registration.
    pub fn insert_service_port_handle(
        &mut self,
        object_id: u64,
    ) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        self.handles.insert(GuestHandleObject::ServicePort { object_id })
            .map_err(GuestProcessError::Handle)
    }

    /// Insert a typed shared-memory handle. The backing store remains owned by
    /// the process IPC runtime and is selected by this generation-safe object ID.
    pub fn insert_shared_memory_handle(
        &mut self,
        object_id: u64,
    ) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        self.handles.insert(GuestHandleObject::SharedMemory { object_id })
            .map_err(GuestProcessError::Handle)
    }

    /// Create a typed transfer-memory object over an existing page-aligned
    /// readable range. The object captures the backing-region generation so a
    /// later unmap/remap cannot retarget the handle to unrelated memory.
    pub fn create_transfer_memory(
        &mut self,
        address: u64,
        size: u64,
        permission: u32,
    ) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready || self.address_space.is_none() {
            return Err(GuestProcessError::InvalidState);
        }
        if address == 0
            || size == 0
            || address % PAGE_SIZE as u64 != 0
            || size % PAGE_SIZE as u64 != 0
            || permission & !0x3 != 0
            || permission == 0x2
        {
            return Err(if permission & !0x3 != 0 || permission == 0x2 {
                GuestProcessError::InvalidTransferMemoryPermission
            } else {
                GuestProcessError::InvalidTransferMemory
            });
        }
        let length = usize::try_from(size).map_err(|_| GuestProcessError::InvalidTransferMemory)?;
        let memory = self.address_space.as_ref().ok_or(GuestProcessError::InvalidState)?;
        // Transfer-memory permission is a kernel/service ownership policy,
        // not a requirement that the local process can currently read/write
        // the range. In particular libnx initializes nvdrv with Perm_None.
        let region = memory.mapped_region_identity(address, length)
            .map_err(|_| GuestProcessError::InvalidTransferMemory)?;
        let source_process_id = self.address_space_owner_process_id;
        let source_process_generation = self.process_object_generation();
        if source_process_id == 0 || source_process_generation == 0 {
            return Err(GuestProcessError::InvalidState);
        }
        // Reserve both process indexes before exporting shared pages. Once
        // backing is acquired, publication and rollback must be allocation-free.
        self.transfer_memories.try_reserve(1)
            .map_err(|_| GuestProcessError::AllocationFailure)?;
        self.transfer_memory_backings.try_reserve(1)
            .map_err(|_| GuestProcessError::AllocationFailure)?;
        let backing = memory.export_shared_region(address, length, region)
            .map_err(|_| GuestProcessError::InvalidTransferMemory)?;
        let object_id = NEXT_GUEST_TRANSFER_MEMORY_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1)
            })
            .map_err(|_| GuestProcessError::InvalidTransferMemory)?;
        if object_id == 0 {
            return Err(GuestProcessError::InvalidTransferMemory);
        }
        let info = GuestTransferMemoryInfo {
            object_id, address, size, permission, region,
            source_process_id, source_process_generation,
        };
        self.transfer_memories.insert(object_id, info);
        self.transfer_memory_backings.insert(object_id, backing);
        match self.handles.insert(GuestHandleObject::TransferMemory { object_id }) {
            Ok(handle) => Ok(handle),
            Err(error) => {
                self.transfer_memories.remove(&object_id);
                self.transfer_memory_backings.remove(&object_id);
                Err(GuestProcessError::Handle(error))
            }
        }
    }

    /// Resolve a transfer-memory handle and verify that its original backing
    /// range still belongs to the exact mapping captured at creation time.
    pub fn transfer_memory_info(
        &self,
        handle: GuestHandle,
    ) -> Result<GuestTransferMemoryInfo, GuestProcessError> {
        let object = self.handles.get(handle).map_err(GuestProcessError::Handle)?;
        let GuestHandleObject::TransferMemory { object_id } = object else {
            return Err(GuestProcessError::Handle(GuestHandleError::InvalidType));
        };
        let info = self.transfer_memories.get(&object_id).copied()
            .ok_or(GuestProcessError::InvalidTransferMemory)?;
        let length = usize::try_from(info.size)
            .map_err(|_| GuestProcessError::InvalidTransferMemory)?;
        let backing = self.transfer_memory_backings.get(&object_id)
            .ok_or(GuestProcessError::InvalidTransferMemory)?;
        if backing.size() != length {
            return Err(GuestProcessError::InvalidTransferMemory);
        }
        if self.address_space_owner_process_id == info.source_process_id
            && self.process_object_generation() == info.source_process_generation
        {
            let memory = self.address_space.as_ref()
                .ok_or(GuestProcessError::InvalidTransferMemory)?;
            let current = memory.mapped_region_identity(info.address, length)
                .map_err(|_| GuestProcessError::InvalidTransferMemory)?;
            if current != info.region {
                return Err(GuestProcessError::InvalidTransferMemory);
            }
        }
        Ok(info)
    }

    pub(crate) fn export_transfer_memory_handle(
        &self,
        handle: GuestHandle,
    ) -> Result<GuestTransferMemoryTransfer, GuestProcessError> {
        let info = self.transfer_memory_info(handle)?;
        let backing = self.transfer_memory_backings.get(&info.object_id)
            .cloned()
            .ok_or(GuestProcessError::InvalidTransferMemory)?;
        Ok(GuestTransferMemoryTransfer { info, backing })
    }

    pub(crate) fn import_transfer_memory_handle(
        &mut self,
        transfer: &GuestTransferMemoryTransfer,
    ) -> Result<GuestHandle, GuestProcessError> {
        if self.state != GuestProcessState::Ready || self.address_space.is_none()
            || transfer.info.object_id == 0
            || transfer.info.size == 0
            || transfer.info.permission & !0x3 != 0
            || transfer.info.permission == 0x2
            || transfer.info.source_process_id == 0
            || transfer.info.source_process_generation == 0
            || transfer.info.region.generation == 0
            || usize::try_from(transfer.info.size).ok() != Some(transfer.backing.size())
        {
            return Err(GuestProcessError::InvalidTransferMemory);
        }
        let object = GuestHandleObject::TransferMemory { object_id: transfer.info.object_id };
        if let Some(existing) = self.transfer_memory_backings.get(&transfer.info.object_id) {
            if !existing.same_backing(&transfer.backing)
                || self.transfer_memories.get(&transfer.info.object_id) != Some(&transfer.info)
            {
                return Err(GuestProcessError::InvalidTransferMemory);
            }
            return self.handles.insert(object).map_err(GuestProcessError::Handle);
        }
        self.transfer_memories.try_reserve(1)
            .map_err(|_| GuestProcessError::AllocationFailure)?;
        self.transfer_memory_backings.try_reserve(1)
            .map_err(|_| GuestProcessError::AllocationFailure)?;
        self.transfer_memories.insert(transfer.info.object_id, transfer.info);
        self.transfer_memory_backings.insert(transfer.info.object_id, transfer.backing.clone());
        match self.handles.insert(object) {
            Ok(handle) => Ok(handle),
            Err(error) => {
                self.transfer_memories.remove(&transfer.info.object_id);
                self.transfer_memory_backings.remove(&transfer.info.object_id);
                Err(GuestProcessError::Handle(error))
            }
        }
    }

    /// Map a transfer-memory handle into this process using shared physical
    /// page slots. Mapping permissions may only reduce the authority granted
    /// when the transfer-memory object was created.
    pub fn map_transfer_memory(
        &mut self,
        handle: GuestHandle,
        destination: u64,
        size: u64,
        permission: u32,
    ) -> Result<GuestMemoryRegionIdentity, GuestProcessError> {
        let info = self.transfer_memory_info(handle)?;
        if permission & !0x3 != 0 || permission == 0x2
            || permission & !info.permission != 0
            || size != info.size
        {
            return Err(if permission & !0x3 != 0 || permission == 0x2
                || permission & !info.permission != 0
            {
                GuestProcessError::InvalidTransferMemoryPermission
            } else {
                GuestProcessError::InvalidTransferMemory
            });
        }
        let _length = usize::try_from(size)
            .map_err(|_| GuestProcessError::InvalidTransferMemory)?;
        let permissions = match permission {
            0 => Permissions::default(),
            1 => Permissions::READ,
            3 => Permissions::READ_WRITE,
            _ => return Err(GuestProcessError::InvalidTransferMemoryPermission),
        };
        let backing = self.transfer_memory_backings.get(&info.object_id)
            .cloned()
            .ok_or(GuestProcessError::InvalidTransferMemory)?;
        self.address_space.as_mut()
            .ok_or(GuestProcessError::InvalidState)?
            .map_shared_region_alias(destination, &backing, permissions)
            .map_err(|_| GuestProcessError::InvalidTransferMemory)
    }

    pub fn transfer_memory_reference_count(&self, object_id: u64) -> usize {
        if object_id == 0 { return 0; }
        self.handles.object_reference_count(GuestHandleObject::TransferMemory { object_id })
    }

    /// Return the exact 0x200-byte TLS region owned by a live thread.
    pub fn thread_local_region(&self, thread_id: u64) -> Option<u64> {
        self.threads.get(&thread_id)?.thread_local_region
    }

    /// Resolve a live handle without weakening its typed object identity.
    pub fn handle_object(
        &self,
        handle: GuestHandle,
    ) -> Result<GuestHandleObject, GuestProcessError> {
        self.handles.get(handle).map_err(GuestProcessError::Handle)
    }

    /// Number of live aliases to an exact typed object identity.
    pub fn handle_object_reference_count(&self, object: GuestHandleObject) -> usize {
        self.handles.object_reference_count(object)
    }

    /// Duplicate any live object handle. Each alias must be closed separately.
    pub fn duplicate_handle(&mut self, handle: GuestHandle) -> Result<GuestHandle, GuestProcessError> {
        self.handles.duplicate(handle).map_err(GuestProcessError::Handle)
    }

    /// Close a single handle alias. Thread records remain until all aliases
    /// have been closed, even after the thread reaches Exited.
    pub fn close_handle(
        &mut self,
        handle: GuestHandle,
    ) -> Result<GuestHandleObject, GuestProcessError> {
        let object = self.handles.remove(handle).map_err(GuestProcessError::Handle)?;
        if let GuestHandleObject::TransferMemory { object_id } = object {
            if self.handles.object_reference_count(object) == 0 {
                self.transfer_memories.remove(&object_id);
                self.transfer_memory_backings.remove(&object_id);
            }
        }
        Ok(object)
    }

    /// Close a set of distinct handles as one transaction. The handle table
    /// validates all identities and reserves the result vector before release.
    pub fn close_handles_batch(
        &mut self,
        handles: &[GuestHandle],
    ) -> Result<Vec<GuestHandleObject>, GuestProcessError> {
        let objects = self.handles.remove_many(handles)
            .map_err(GuestProcessError::Handle)?;
        for object in objects.iter().copied() {
            if let GuestHandleObject::TransferMemory { object_id } = object {
                if self.handles.object_reference_count(object) == 0 {
                    self.transfer_memories.remove(&object_id);
                    self.transfer_memory_backings.remove(&object_id);
                }
            }
        }
        Ok(objects)
    }

    /// Resolve a thread handle and verify that its captured incarnation still
    /// matches the retained process thread record.
    pub fn resolve_thread_handle(&self, handle: GuestHandle) -> Result<u64, GuestProcessError> {
        let (thread_id, incarnation) = self
            .handles
            .get_thread(handle)
            .map_err(GuestProcessError::Handle)?;
        let record = self.threads.get(&thread_id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.incarnation != incarnation {
            return Err(GuestProcessError::StaleThreadHandle);
        }
        Ok(thread_id)
    }

    pub fn resolve_process_handle(&self, handle: GuestHandle) -> Result<u64, GuestProcessError> {
        let (process_id, generation) = self
            .handles
            .get_process(handle)
            .map_err(GuestProcessError::Handle)?;
        if process_id != self.address_space_owner_process_id
            || generation != self.process_object_generation()
        {
            return Err(GuestProcessError::InvalidProcessId);
        }
        Ok(process_id)
    }

    pub fn find_thread_handle(&self, thread_id: u64) -> Option<GuestHandle> {
        let record = self.threads.get(&thread_id)?;
        self.handles.find_thread_handle(thread_id, record.incarnation)
    }

    pub fn handle_table(&self) -> &GuestHandleTable {
        &self.handles
    }

    pub fn handle_count(&self) -> usize {
        self.handles.count()
    }

    /// Snapshot every retained thread ID, including initialized, blocked
    /// and terminal records. Resource cleanup must not skip non-ready threads.
    pub fn thread_ids(&self) -> Vec<u64> {
        self.threads.keys().copied().collect()
    }

    pub fn ready_thread_ids(&self) -> Vec<u64> {
        self.threads
            .iter()
            .filter_map(|(&id, record)| {
                (record.state == GuestThreadState::Ready).then_some(id)
            })
            .collect()
    }

    pub fn can_terminate_thread(&self, id: u64) -> bool {
        self.state == GuestProcessState::Ready
            && self.threads.get(&id).is_some_and(|record| {
                matches!(
                    record.state,
                    GuestThreadState::Initialized
                        | GuestThreadState::Ready
                        | GuestThreadState::Blocked
                )
            })
    }

    pub fn start_created_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Initialized {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.state = GuestThreadState::Ready;
        Ok(())
    }

    /// Start only the exact initialized thread incarnation referenced by a
    /// live process-owned guest handle. Returns its session-local thread ID.
    pub fn start_created_thread_from_handle(
        &mut self,
        handle: u32,
    ) -> Result<u64, GuestThreadStartError> {
        let thread_id = match self.resolve_thread_handle(handle) {
            Ok(thread_id) => thread_id,
            Err(GuestProcessError::Handle(_)) | Err(GuestProcessError::StaleThreadHandle) => {
                return Err(GuestThreadStartError::InvalidHandle);
            }
            // A typed live handle whose backing record has disappeared is
            // non-startable, matching the native executor's InvalidState.
            Err(GuestProcessError::ThreadNotFound) => {
                return Err(GuestThreadStartError::InvalidState);
            }
            Err(_) => return Err(GuestThreadStartError::InvalidState),
        };
        self.start_created_thread(thread_id)
            .map_err(|_| GuestThreadStartError::InvalidState)?;
        Ok(thread_id)
    }

    /// Roll back a just-started thread when scheduler queue admission fails.
    /// This is deliberately narrow: only a quiescent Ready thread can revert.
    pub fn rollback_started_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready || self.current_thread_id == Some(id) {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Ready || record.last_exit.is_some() {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.state = GuestThreadState::Initialized;
        Ok(())
    }

    /// Claim the single synchronous execution slot for one ready thread.
    pub fn start_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready || self.current_thread_id.is_some() {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Ready {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.state = GuestThreadState::Running;
        self.current_thread_id = Some(id);
        self.state = GuestProcessState::Running;
        self.process_started = true;
        Ok(())
    }

    pub fn current_thread_id(&self) -> Option<u64> {
        self.current_thread_id
    }

    pub fn update_ready_thread_context(
        &mut self,
        id: u64,
        context: A64State,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Ready {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.context = context;
        Ok(())
    }

    pub fn fail_ready_thread(
        &mut self,
        id: u64,
        context: A64State,
        exit: CpuExit,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready || !Self::is_fault(&exit) {
            return Err(GuestProcessError::InvalidExit);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Ready {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.context = context;
        record.last_exit = Some(exit);
        record.state = GuestThreadState::Faulted;
        self.state = GuestProcessState::Faulted;
        Ok(())
    }

    /// Explicit host-side termination for a quiescent thread; not an SVC.
    pub fn terminate_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        if !self.can_terminate_thread(id) {
            return Err(GuestProcessError::InvalidThreadState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        record.state = GuestThreadState::Exited;
        self.update_quiescent_state();
        Ok(())
    }

    pub fn block_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Running || self.current_thread_id != Some(id) {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Running {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.state = GuestThreadState::Blocked;
        self.current_thread_id = None;
        self.update_quiescent_state();
        Ok(())
    }

    /// Record a blocking synchronous SVC after the CPU execution owner quiesces.
    pub fn block_ready_thread(
        &mut self,
        id: u64,
        context: A64State,
        exit: CpuExit,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready
            || !matches!(exit, CpuExit::SupervisorCall { .. })
        {
            return Err(GuestProcessError::InvalidExit);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Ready || record.last_exit.as_ref() != Some(&exit) {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.context = context;
        record.state = GuestThreadState::Blocked;
        Ok(())
    }

    /// Wake only changes Blocked -> Ready; queue admission belongs to the scheduler.
    pub fn resume_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Blocked {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.state = GuestThreadState::Ready;
        Ok(())
    }

    /// Roll back a wake transition when the scheduler cannot admit the
    /// thread. This is valid only before the thread has executed again.
    pub fn rollback_resumed_thread(&mut self, id: u64) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Ready {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.state = GuestThreadState::Blocked;
        Ok(())
    }

    pub fn resume_thread_with_context(
        &mut self,
        id: u64,
        context: A64State,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Blocked {
            return Err(GuestProcessError::InvalidThreadState);
        }
        record.context = context;
        record.state = GuestThreadState::Ready;
        Ok(())
    }

    /// Save a completed synchronous CPU slice and return the session to a
    /// quiescent state. Faults remain terminal and cannot be turned into stops.
    pub fn save_thread_exit(
        &mut self,
        id: u64,
        context: A64State,
        exit: CpuExit,
    ) -> Result<(), GuestProcessError> {
        if !matches!(
            self.state,
            GuestProcessState::Running | GuestProcessState::Stopping
        ) || self.current_thread_id != Some(id)
        {
            return Err(GuestProcessError::InvalidState);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Running {
            return Err(GuestProcessError::InvalidThreadState);
        }
        let fault = Self::is_fault(&exit);
        record.context = context;
        record.last_exit = Some(exit);
        record.state = if fault {
            GuestThreadState::Faulted
        } else if self.state == GuestProcessState::Stopping {
            GuestThreadState::Exited
        } else {
            GuestThreadState::Ready
        };
        self.current_thread_id = None;

        if fault {
            self.state = GuestProcessState::Faulted;
        } else {
            self.update_quiescent_state();
        }
        Ok(())
    }

    /// Apply only committed SVC outcomes to the saved process context.
    /// Unsupported/Invalid results are deliberately left to the caller's
    /// fault/rejection policy and do not commit candidate registers here.
    pub fn apply_svc_result(
        &mut self,
        id: u64,
        context: &GuestSvcContext,
        exit: &CpuExit,
        result: GuestSvcResult,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready
            || !matches!(exit, CpuExit::SupervisorCall { immediate } if u32::from(*immediate) == result.svc_number)
        {
            return Err(GuestProcessError::InvalidExit);
        }
        let record = self.threads.get_mut(&id).ok_or(GuestProcessError::ThreadNotFound)?;
        if record.state != GuestThreadState::Ready || record.last_exit.as_ref() != Some(exit) {
            return Err(GuestProcessError::InvalidThreadState);
        }

        match result.disposition {
            GuestSvcDisposition::Handled => {
                Self::apply_context(record, context);
                Ok(())
            }
            GuestSvcDisposition::Blocked => {
                Self::apply_context(record, context);
                record.state = GuestThreadState::Blocked;
                Ok(())
            }
            GuestSvcDisposition::ThreadExit => {
                Self::apply_context(record, context);
                record.state = GuestThreadState::Exited;
                self.update_quiescent_state();
                Ok(())
            }
            GuestSvcDisposition::ProcessExit => {
                Self::apply_context(record, context);
                record.state = GuestThreadState::Exited;
                self.request_stop()
            }
            GuestSvcDisposition::Unsupported | GuestSvcDisposition::Invalid => {
                Err(GuestProcessError::InvalidExit)
            }
        }
    }

    fn apply_context(record: &mut GuestThreadRecord, context: &GuestSvcContext) {
        record.context.x[..8].copy_from_slice(&context.x);
        record.context.pc = context.pc;
        record.context.sp = context.sp;
        record.context.pstate = context.pstate;
    }

    pub fn request_stop(&mut self) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Ready && self.state != GuestProcessState::Running {
            return Err(GuestProcessError::InvalidState);
        }
        for record in self.threads.values_mut() {
            if matches!(
                record.state,
                GuestThreadState::Initialized | GuestThreadState::Ready | GuestThreadState::Blocked
            ) {
                record.state = GuestThreadState::Exited;
            }
        }
        self.state = if self.current_thread_id.is_some() {
            GuestProcessState::Stopping
        } else {
            GuestProcessState::Stopped
        };
        Ok(())
    }

    /// After one thread faults the address space, mark the remaining
    /// non-running siblings terminal so their processor/TLR resources can be
    /// retired. The faulting thread stays Faulted and the process stays Faulted.
    pub fn mark_remaining_threads_exited_after_fault(
        &mut self,
    ) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Faulted || self.current_thread_id.is_some() {
            return Err(GuestProcessError::InvalidState);
        }
        for record in self.threads.values_mut() {
            if matches!(
                record.state,
                GuestThreadState::Initialized | GuestThreadState::Ready | GuestThreadState::Blocked
            ) {
                record.state = GuestThreadState::Exited;
            }
        }
        Ok(())
    }

    pub fn confirm_stopped(&mut self) -> Result<(), GuestProcessError> {
        if self.state != GuestProcessState::Stopping
            || self.current_thread_id.is_some()
            || self.has_blocked_thread()
        {
            return Err(GuestProcessError::InvalidState);
        }
        self.state = GuestProcessState::Stopped;
        Ok(())
    }

    pub fn release_address_space(
        &mut self,
        process_id: u64,
    ) -> Result<(), GuestProcessError> {
        if process_id == 0
            || process_id != self.address_space_owner_process_id
            || self.address_space.is_none()
            || !matches!(self.state, GuestProcessState::Stopped | GuestProcessState::Faulted)
        {
            return Err(GuestProcessError::AddressSpaceNotOwned);
        }
        if self.current_thread_id.is_some()
            || self.threads.values().any(|record| record.state == GuestThreadState::Running)
        {
            return Err(GuestProcessError::AddressSpaceStillInUse);
        }
        // Process termination closes remaining transfer-memory handles after
        // NvDrvManager::close_all has succeeded. The global handle generation
        // counter is retained so these aliases cannot be reused accidentally.
        self.handles.remove_all_of_type(GuestHandleType::TransferMemory);
        self.handles.remove_all_of_type(GuestHandleType::ServicePort);
        self.transfer_memories.clear();
        self.transfer_memory_backings.clear();
        self.destroyed_address_space_identity = self.address_space_identity;
        self.destroyed_address_space_generation = self.lifecycle_generation;
        self.address_space = None;
        self.address_space_identity = 0;
        Ok(())
    }

    pub fn reset(&mut self) {
        if self.address_space.is_some() && self.address_space_identity != 0 {
            self.destroyed_address_space_identity = self.address_space_identity;
            self.destroyed_address_space_generation = self.lifecycle_generation;
        }
        self.advance_lifecycle_generation();
        self.threads.clear();
        self.handles.reset();
        self.transfer_memories.clear();
        self.transfer_memory_backings.clear();
        self.address_space = None;
        self.address_space_owner_process_id = 0;
        self.authenticated_program_id = None;
        self.address_space_identity = 0;
        self.process_started = false;
        self.current_thread_id = None;
        self.state = GuestProcessState::Empty;
    }

    /// Stable internal invariant check used by the static-library startup gate.
    pub fn abi_self_check() -> bool {
        GuestProcessState::Empty as u8 == 0
            && GuestProcessState::Faulted as u8 == 7
            && GuestThreadState::Initialized as u8 == 0
            && GuestThreadState::Faulted as u8 == 5
            && HIGHEST_THREAD_PRIORITY == 0
            && LOWEST_THREAD_PRIORITY == 63
            && VIRTUAL_CORE_COUNT == 4
            && GuestHandleTable::abi_self_check()
            && GuestHandleType::ServicePort as u8 == 6
    }

    pub fn state(&self) -> GuestProcessState {
        self.state
    }

    pub fn lifecycle_generation(&self) -> u64 {
        self.lifecycle_generation
    }

    /// True after the process has successfully started executing at least one
    /// guest thread. This remains true while the process is Ready between
    /// slices and becomes false only when the session is reset.
    pub fn has_started(&self) -> bool {
        self.process_started
    }

    /// Stable identity generation for the process object exported to other
    /// guest processes. It is based on the globally unique address-space ID
    /// and remains available after address-space release until reset/recreate.
    pub fn process_object_generation(&self) -> u64 {
        if self.address_space_identity != 0 {
            self.address_space_identity
        } else {
            self.destroyed_address_space_identity
        }
    }

    fn has_blocked_thread(&self) -> bool {
        self.threads.values().any(|record| record.state == GuestThreadState::Blocked)
    }

    fn update_quiescent_state(&mut self) {
        if self.current_thread_id.is_none() {
            if self.state == GuestProcessState::Stopping {
                if !self.has_blocked_thread() {
                    self.state = GuestProcessState::Stopped;
                }
            } else if self.state == GuestProcessState::Running {
                self.state = GuestProcessState::Ready;
            }
        }
    }

    fn advance_lifecycle_generation(&mut self) {
        self.lifecycle_generation = self.lifecycle_generation.wrapping_add(1);
        if self.lifecycle_generation == 0 {
            self.lifecycle_generation = 1;
        }
    }

    fn is_fault(exit: &CpuExit) -> bool {
        matches!(exit, CpuExit::Fault(_) | CpuExit::Halted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::PAGE_SIZE;

    fn memory() -> GuestMemory {
        GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap()
    }

    fn context(pc: u64) -> A64State {
        let mut state = A64State::default();
        state.pc = pc;
        state.sp = 0x8000;
        state.pstate = 0x3C5;
        state
    }

    fn ready_session() -> GuestProcessSession {
        let mut session = GuestProcessSession::new();
        session.create(memory()).unwrap();
        session.bind_address_space_owner(0x44).unwrap();
        session.begin_loading().unwrap();
        session.finish_loading().unwrap();
        session
    }

    #[test]
    fn process_session_provider_rejects_unbound_or_not_ready_allocations() {
        use crate::guest_thread_resources::GuestThreadLocalRegionRegistry;

        let mut session = GuestProcessSession::new();
        let mut registry = GuestThreadLocalRegionRegistry::new();
        session.create(memory()).unwrap();
        assert_eq!(
            registry.allocate_for_thread(76, &mut session),
            Err(GuestThreadResourceError::InvalidAddressSpace)
        );
        session.bind_address_space_owner(0x44).unwrap();
        session.begin_loading().unwrap();
        assert_eq!(
            registry.allocate_for_thread(76, &mut session),
            Err(GuestThreadResourceError::InvalidAddressSpace)
        );
        session.finish_loading().unwrap();
        assert_ne!(registry.allocate_for_thread(76, &mut session).unwrap(), 0);
        assert_eq!(session.address_space().unwrap().thread_local_region_count(), 1);
    }

    #[test]
    fn process_session_provider_allocates_real_guest_tls_and_binds_its_epoch() {
        use crate::guest_thread_resources::{
            GuestThreadLocalRegionProvider, GuestThreadLocalRegionRegistry,
        };

        let mut session = ready_session();
        assert_ne!(session.lifecycle_identity(), 0);
        assert_ne!(session.lifecycle_generation(), 0);

        let mut registry = GuestThreadLocalRegionRegistry::new();
        let address = registry.allocate_for_thread(77, &mut session).unwrap();
        assert_eq!(address % crate::guest_memory::THREAD_LOCAL_REGION_SIZE as u64, 0);
        assert_eq!(session.address_space().unwrap().thread_local_region_count(), 1);
        session.address_space_mut().unwrap()
            .write_u64(address + 0x80, 0x1122_3344_5566_7788)
            .unwrap();

        registry.release(77, &mut session).unwrap();
        assert_eq!(registry.size(), 0);
        assert_eq!(session.address_space().unwrap().thread_local_region_count(), 0);
        assert_eq!(
            session.address_space().unwrap().read_u64(address + 0x80),
            Err(crate::guest_memory::MemoryError::MissingMapping)
        );
    }

    #[test]
    fn distinct_process_address_spaces_have_distinct_provider_identities() {
        use crate::guest_thread_resources::GuestThreadLocalRegionProvider;

        let first = ready_session();
        let second = ready_session();
        assert_eq!(first.address_space_owner_process_id(), second.address_space_owner_process_id());
        assert_ne!(first.lifecycle_generation(), 0);
        assert_ne!(second.lifecycle_generation(), 0);
        assert_ne!(first.lifecycle_identity(), second.lifecycle_identity());
    }

    #[test]
    fn process_session_reset_invalidates_old_tlr_retry_epoch() {
        use crate::guest_thread_resources::GuestThreadLocalRegionRegistry;

        let mut session = ready_session();
        let mut registry = GuestThreadLocalRegionRegistry::new();
        let address = registry.allocate_for_thread(78, &mut session).unwrap();
        assert_ne!(address, 0);
        assert_eq!(registry.size(), 1);

        session.reset(); // Dropping the address space destroys its TLR page.
        assert_eq!(
            registry.retry_pending(&mut session),
            Err(GuestThreadResourceError::InvalidAddressSpace)
        );
        assert_eq!(registry.size(), 1);

        // The address space was actually dropped by reset, so only now may
        // the old TLR ownership records be discarded without a release call.
        registry.clear_after_address_space_destroyed();
        assert_eq!(registry.size(), 0);
        session.create(memory()).unwrap();
        session.bind_address_space_owner(0x44).unwrap();
        session.begin_loading().unwrap();
        session.finish_loading().unwrap();
        assert_eq!(session.address_space().unwrap().thread_local_region_count(), 0);
    }

    #[test]
    fn process_creation_binds_one_owner_and_transitions_to_ready() {
        let mut session = GuestProcessSession::new();
        assert_eq!(session.state(), GuestProcessState::Empty);
        assert_eq!(session.create(memory()), Ok(()));
        assert_eq!(session.state(), GuestProcessState::Created);
        assert_eq!(session.bind_address_space_owner(0), Err(GuestProcessError::InvalidProcessId));
        assert_eq!(session.bind_address_space_owner(0x44), Ok(()));
        assert!(session.owns_address_space(0x44));
        assert!(!session.owns_address_space(0x45));
        assert_eq!(session.bind_address_space_owner(0x45), Err(GuestProcessError::InvalidProcessId));
        assert_eq!(session.begin_loading(), Ok(()));
        assert_eq!(session.finish_loading(), Ok(()));
        assert_eq!(session.state(), GuestProcessState::Ready);
    }

    #[test]
    fn process_state_machine_rejects_out_of_order_transitions() {
        let mut session = GuestProcessSession::new();
        assert_eq!(session.begin_loading(), Err(GuestProcessError::InvalidState));
        assert_eq!(session.finish_loading(), Err(GuestProcessError::InvalidState));
        assert_eq!(session.create(memory()), Ok(()));
        assert_eq!(session.finish_loading(), Err(GuestProcessError::InvalidState));
        assert_eq!(session.create(memory()), Err(GuestProcessError::InvalidState));
    }

    #[test]
    fn thread_registration_validates_identity_priority_core_and_initial_state() {
        let mut session = ready_session();
        assert_eq!(
            session.add_thread(0, context(0x1000), GuestThreadState::Ready, 10, 0),
            Err(GuestProcessError::InvalidThreadId)
        );
        assert_eq!(
            session.add_thread(1, context(0x1000), GuestThreadState::Ready, -1, 0),
            Err(GuestProcessError::InvalidPriority)
        );
        assert_eq!(
            session.add_thread(1, context(0x1000), GuestThreadState::Ready, 64, 0),
            Err(GuestProcessError::InvalidPriority)
        );
        assert_eq!(
            session.add_thread(1, context(0x1000), GuestThreadState::Ready, 10, 4),
            Err(GuestProcessError::InvalidCoreId)
        );
        assert_eq!(
            session.add_thread(1, context(0x1000), GuestThreadState::Running, 10, 0),
            Err(GuestProcessError::InvalidThreadState)
        );
        assert_eq!(
            session.add_thread(1, context(0x1000), GuestThreadState::Ready, 10, 0),
            Ok(())
        );
        assert_eq!(
            session.add_thread(1, context(0x2000), GuestThreadState::Ready, 10, 0),
            Err(GuestProcessError::DuplicateThreadId)
        );
    }

    #[test]
    fn initialized_thread_requires_start_and_only_one_thread_can_run() {
        let mut session = ready_session();
        session.add_thread(1, context(0x1000), GuestThreadState::Initialized, 20, 0).unwrap();
        session.add_thread(2, context(0x2000), GuestThreadState::Ready, 10, 1).unwrap();
        assert_eq!(session.start_thread(1), Err(GuestProcessError::InvalidThreadState));
        assert_eq!(session.start_created_thread(1), Ok(()));
        assert_eq!(session.start_thread(1), Ok(()));
        assert_eq!(session.state(), GuestProcessState::Running);
        assert_eq!(session.current_thread_id(), Some(1));
        assert_eq!(session.start_thread(2), Err(GuestProcessError::InvalidState));
        assert_eq!(
            session.save_thread_exit(1, context(0x1004), CpuExit::SliceBudgetExhausted),
            Ok(())
        );
        assert_eq!(session.state(), GuestProcessState::Ready);
        assert_eq!(session.thread(1).unwrap().state, GuestThreadState::Ready);
        assert_eq!(session.thread(1).unwrap().context.pc, 0x1004);
    }

    #[test]
    fn block_and_wake_are_separate_from_execution_admission() {
        let mut session = ready_session();
        session.add_thread(7, context(0x7000), GuestThreadState::Ready, 20, 0).unwrap();
        session.start_thread(7).unwrap();
        session.block_thread(7).unwrap();
        assert_eq!(session.state(), GuestProcessState::Ready);
        assert_eq!(session.thread(7).unwrap().state, GuestThreadState::Blocked);
        assert_eq!(session.resume_thread(7), Ok(()));
        assert_eq!(session.thread(7).unwrap().state, GuestThreadState::Ready);
        assert_eq!(session.current_thread_id(), None);
        assert_eq!(session.start_thread(7), Ok(()));
    }

    #[test]
    fn blocking_svc_boundary_preserves_context_until_explicit_wake() {
        let mut session = ready_session();
        session.add_thread(3, context(0x3000), GuestThreadState::Ready, 15, 0).unwrap();
        let exit = CpuExit::SupervisorCall { immediate: 0x18 };
        let mut saved = context(0x3004);
        saved.x[0] = 0x1111;
        session.start_thread(3).unwrap();
        session.save_thread_exit(3, saved.clone(), exit.clone()).unwrap();
        assert_eq!(session.block_ready_thread(3, saved.clone(), exit.clone()), Ok(()));
        assert_eq!(session.thread(3).unwrap().state, GuestThreadState::Blocked);
        assert_eq!(session.thread(3).unwrap().last_exit, Some(exit));
        assert_eq!(session.thread(3).unwrap().context, saved);
        assert_eq!(session.resume_thread_with_context(3, context(0x3004)), Ok(()));
        assert_eq!(session.thread(3).unwrap().state, GuestThreadState::Ready);
        assert_eq!(session.thread(3).unwrap().context.x[0], 0);
    }

    #[test]
    fn committed_svc_dispositions_update_thread_and_process_lifecycle() {
        let mut session = ready_session();
        session.add_thread(11, context(0x1100), GuestThreadState::Ready, 10, 0).unwrap();
        session.add_thread(12, context(0x1200), GuestThreadState::Ready, 20, 1).unwrap();

        let exit = CpuExit::SupervisorCall { immediate: 0x0A };
        session.start_thread(11).unwrap();
        session.save_thread_exit(11, context(0x1104), exit.clone()).unwrap();
        let mut svc_context = GuestSvcContext {
            thread_id: 11,
            pc: 0x1104,
            sp: 0x8100,
            pstate: 0x3C5,
            x: [1, 2, 3, 4, 5, 6, 7, 8],
        };
        let result = GuestSvcResult {
            disposition: GuestSvcDisposition::ThreadExit,
            svc_number: 0x0A,
        };
        assert_eq!(session.apply_svc_result(11, &svc_context, &exit, result), Ok(()));
        assert_eq!(session.thread(11).unwrap().state, GuestThreadState::Exited);
        assert_eq!(session.thread(11).unwrap().context.x[0], 1);
        assert_eq!(session.state(), GuestProcessState::Ready);
        assert_eq!(session.live_thread_count(), 1);

        let exit_process = CpuExit::SupervisorCall { immediate: 0x07 };
        session.start_thread(12).unwrap();
        session.save_thread_exit(12, context(0x1204), exit_process.clone()).unwrap();
        svc_context.thread_id = 12;
        svc_context.pc = 0x1204;
        let result = GuestSvcResult {
            disposition: GuestSvcDisposition::ProcessExit,
            svc_number: 0x07,
        };
        assert_eq!(session.apply_svc_result(12, &svc_context, &exit_process, result), Ok(()));
        assert_eq!(session.thread(12).unwrap().state, GuestThreadState::Exited);
        assert_eq!(session.state(), GuestProcessState::Stopped);
        assert_eq!(session.live_thread_count(), 0);
    }

    #[test]
    fn unsupported_svc_does_not_commit_candidate_context() {
        let mut session = ready_session();
        session.add_thread(4, context(0x4000), GuestThreadState::Ready, 10, 0).unwrap();
        let exit = CpuExit::SupervisorCall { immediate: 0x1234 };
        session.start_thread(4).unwrap();
        session.save_thread_exit(4, context(0x4004), exit.clone()).unwrap();
        let before = session.thread(4).unwrap().context.clone();
        let candidate = GuestSvcContext {
            thread_id: 4,
            pc: 0x5000,
            sp: 0xA000,
            pstate: u32::MAX,
            x: [u64::MAX; 8],
        };
        let rejected = GuestSvcResult {
            disposition: GuestSvcDisposition::Unsupported,
            svc_number: 0x1234,
        };
        assert_eq!(
            session.apply_svc_result(4, &candidate, &exit, rejected),
            Err(GuestProcessError::InvalidExit)
        );
        assert_eq!(session.thread(4).unwrap().context, before);
        assert_eq!(session.thread(4).unwrap().state, GuestThreadState::Ready);
    }

    #[test]
    fn guest_fault_is_terminal_and_cannot_be_relabelled_as_clean_stop() {
        let mut session = ready_session();
        session.add_thread(5, context(0x5000), GuestThreadState::Ready, 10, 0).unwrap();
        session.start_thread(5).unwrap();
        assert_eq!(
            session.save_thread_exit(
                5,
                context(0x5000),
                CpuExit::Fault(crate::a64_cpu::CpuFault::MisalignedProgramCounter),
            ),
            Ok(())
        );
        assert_eq!(session.state(), GuestProcessState::Faulted);
        assert_eq!(session.thread(5).unwrap().state, GuestThreadState::Faulted);
        assert_eq!(session.request_stop(), Err(GuestProcessError::InvalidState));
        assert_eq!(
            session.release_address_space(0x44),
            Ok(())
        );
        assert!(!session.has_address_space());
    }

    #[test]
    fn stop_waits_for_running_thread_then_address_space_can_be_released() {
        let mut session = ready_session();
        session.add_thread(8, context(0x8000), GuestThreadState::Ready, 10, 0).unwrap();
        session.add_thread(9, context(0x9000), GuestThreadState::Initialized, 20, 1).unwrap();
        session.start_thread(8).unwrap();
        session.request_stop().unwrap();
        assert_eq!(session.state(), GuestProcessState::Stopping);
        assert_eq!(session.thread(9).unwrap().state, GuestThreadState::Exited);
        assert_eq!(session.confirm_stopped(), Err(GuestProcessError::InvalidState));
        session.save_thread_exit(8, context(0x8004), CpuExit::SliceBudgetExhausted).unwrap();
        assert_eq!(session.thread(8).unwrap().state, GuestThreadState::Exited);
        assert_eq!(session.state(), GuestProcessState::Stopped);
        assert_eq!(session.release_address_space(0x45), Err(GuestProcessError::AddressSpaceNotOwned));
        assert_eq!(session.release_address_space(0x44), Ok(()));
        assert_eq!(session.address_space_owner_process_id(), 0x44);
    }

    #[test]
    fn thread_incarnation_changes_on_id_reuse_and_process_reset() {
        let mut session = ready_session();
        session
            .add_thread(7, context(0x7000), GuestThreadState::Ready, 20, 0)
            .unwrap();
        let first = session.thread(7).unwrap().incarnation;
        assert_ne!(first, 0);

        session.remove_ready_thread(7).unwrap();
        session
            .add_thread(7, context(0x7004), GuestThreadState::Ready, 20, 0)
            .unwrap();
        let second = session.thread(7).unwrap().incarnation;
        assert!(second > first);

        session.request_stop().unwrap();
        session.release_address_space(0x44).unwrap();
        session.reset();
        session.create(memory()).unwrap();
        session.bind_address_space_owner(0x44).unwrap();
        session.begin_loading().unwrap();
        session.finish_loading().unwrap();
        session
            .add_thread(7, context(0x7008), GuestThreadState::Ready, 20, 0)
            .unwrap();
        let third = session.thread(7).unwrap().incarnation;
        assert!(third > second);
    }

    #[test]
    fn thread_incarnation_exhaustion_rejects_registration_without_mutation() {
        let mut session = ready_session();
        session.next_thread_incarnation = u64::MAX;
        assert_eq!(
            session.add_thread(9, context(0x9000), GuestThreadState::Ready, 20, 0),
            Err(GuestProcessError::ThreadIncarnationExhausted)
        );
        assert!(!session.contains_thread(9));
        assert_eq!(session.thread_count(), 0);
    }

    #[test]
    fn process_thread_handles_are_typed_duplicable_and_block_thread_reclamation() {
        let mut session = ready_session();
        session.add_thread(21, context(0x2100), GuestThreadState::Initialized, 20, 0).unwrap();

        let handle = session.register_thread_handle(21).unwrap();
        assert_eq!(session.resolve_thread_handle(handle), Ok(21));
        assert_eq!(session.find_thread_handle(21), Some(handle));
        assert_eq!(
            session.register_thread_handle(21),
            Err(GuestProcessError::DuplicateThreadHandle)
        );
        let process_handle = session.register_process_handle().unwrap();
        assert_eq!(
            session.resolve_thread_handle(process_handle),
            Err(GuestProcessError::Handle(GuestHandleError::InvalidType))
        );

        let alias = session.duplicate_handle(handle).unwrap();
        assert_ne!(alias, handle);
        assert_eq!(session.handle_table().thread_reference_count(
            21,
            session.thread(21).unwrap().incarnation
        ), 2);
        assert_eq!(
            session.remove_initialized_thread(21),
            Err(GuestProcessError::ThreadHasOpenHandles)
        );

        assert_eq!(
            session.close_handle(alias),
            Ok(GuestHandleObject::Thread {
                thread_id: 21,
                thread_incarnation: session.thread(21).unwrap().incarnation,
            })
        );
        assert!(session.handle_table().is_valid(handle));
        session.close_handle(handle).unwrap();
        assert_eq!(session.handle_count(), 1); // the process handle remains open
        session.remove_initialized_thread(21).unwrap();
        assert_eq!(session.thread(21), None);
    }

    #[test]
    fn transfer_memory_handle_tracks_exact_region_and_alias_lifetime() {
        let mut session = ready_session();
        session.address_space_mut().unwrap()
            .map(0x20_000, PAGE_SIZE * 2, Permissions::READ_WRITE, None)
            .unwrap();
        let handle = session.create_transfer_memory(0x20_000, (PAGE_SIZE * 2) as u64, 3).unwrap();
        let info = session.transfer_memory_info(handle).unwrap();
        assert_eq!(info.address, 0x20_000);
        assert_eq!(info.size, (PAGE_SIZE * 2) as u64);
        assert_eq!(info.permission, 3);
        let alias = session.duplicate_handle(handle).unwrap();
        session.close_handle(handle).unwrap();
        assert_eq!(session.transfer_memory_info(alias), Ok(info));
        assert_eq!(session.transfer_memory_reference_count(info.object_id), 1);

        session.address_space_mut().unwrap().unmap(0x20_000).unwrap();
        assert_eq!(session.transfer_memory_info(alias), Err(GuestProcessError::InvalidTransferMemory));
        session.close_handle(alias).unwrap();
        assert_eq!(session.transfer_memory_reference_count(info.object_id), 0);
    }

    #[test]
    fn process_release_invalidates_unclosed_transfer_memory_handles() {
        let mut session = ready_session();
        session.address_space_mut().unwrap()
            .map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        let handle = session.create_transfer_memory(0x40_000, PAGE_SIZE as u64, 1).unwrap();
        assert!(session.transfer_memory_info(handle).is_ok());
        session.request_stop().unwrap();
        session.release_address_space(0x44).unwrap();
        assert_eq!(session.handle_object(handle), Err(GuestProcessError::Handle(GuestHandleError::InvalidHandle)));
        assert!(session.transfer_memories.is_empty());
    }

    #[test]
    fn transfer_memory_accepts_perm_none_and_rejects_stale_mapping() {
        let mut session = ready_session();
        session.address_space_mut().unwrap()
            .map(0x50_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        let handle = session.create_transfer_memory(0x50_000, PAGE_SIZE as u64, 0).unwrap();
        let info = session.transfer_memory_info(handle).unwrap();
        assert_eq!(info.permission, 0);
        // Transfer-memory handle validity follows mapping identity, not the
        // current local CPU read/write permissions.
        assert_eq!(session.transfer_memory_info(handle), Ok(info));
        session.address_space_mut().unwrap().unmap(0x50_000).unwrap();
        assert_eq!(
            session.transfer_memory_info(handle),
            Err(GuestProcessError::InvalidTransferMemory)
        );
    }

    #[test]
    fn transfer_memory_rejects_invalid_permissions_and_unmapped_ranges() {
        let mut session = ready_session();
        assert_eq!(
            session.create_transfer_memory(0x30_000, PAGE_SIZE as u64, 4),
            Err(GuestProcessError::InvalidTransferMemoryPermission)
        );
        assert_eq!(
            session.create_transfer_memory(0x30_000, PAGE_SIZE as u64, 2),
            Err(GuestProcessError::InvalidTransferMemoryPermission)
        );
        assert_eq!(
            session.create_transfer_memory(0x30_000, PAGE_SIZE as u64, 0),
            Err(GuestProcessError::InvalidTransferMemory)
        );
    }

    #[test]
    fn process_started_state_is_latched_until_session_reset() {
        let mut session = ready_session();
        session.add_thread(70, context(0x7000), GuestThreadState::Ready, 20, 0).unwrap();
        assert!(!session.has_started());

        session.start_thread(70).unwrap();
        assert!(session.has_started());
        session.block_thread(70).unwrap();
        assert!(session.has_started());

        session.request_stop().unwrap();
        session.reset();
        assert!(!session.has_started());
    }

    #[test]
    fn process_handle_is_bound_to_owner_and_session_generation() {
        let mut session = ready_session();
        let process_handle = session.register_process_handle().unwrap();
        assert_eq!(session.resolve_process_handle(process_handle), Ok(0x44));
        assert_eq!(
            session.register_process_handle(),
            Err(GuestProcessError::DuplicateProcessHandle)
        );
        assert_eq!(
            session.resolve_thread_handle(process_handle),
            Err(GuestProcessError::Handle(GuestHandleError::InvalidType))
        );
        let alias = session.duplicate_handle(process_handle).unwrap();
        assert_eq!(session.resolve_process_handle(alias), Ok(0x44));
        assert_eq!(session.handle_table().process_reference_count(
            0x44,
            session.process_object_generation()
        ), 2);
    }

    #[test]
    fn thread_handle_resolution_does_not_retarget_reused_numeric_id() {
        let mut session = ready_session();
        session.add_thread(31, context(0x3100), GuestThreadState::Ready, 20, 0).unwrap();
        let stale = session.register_thread_handle(31).unwrap();
        assert_eq!(
            session.remove_ready_thread(31),
            Err(GuestProcessError::ThreadHasOpenHandles)
        );
        session.close_handle(stale).unwrap();
        session.remove_ready_thread(31).unwrap();
        session.add_thread(31, context(0x3104), GuestThreadState::Ready, 20, 0).unwrap();
        let current = session.register_thread_handle(31).unwrap();
        assert_ne!(current, stale);
        assert_eq!(session.resolve_thread_handle(stale), Err(
            GuestProcessError::Handle(GuestHandleError::InvalidHandle)
        ));
        assert_eq!(session.resolve_thread_handle(current), Ok(31));
    }

    #[test]
    fn reset_closes_all_process_handles_and_preserves_the_generation_allocator() {
        let mut session = ready_session();
        session.add_thread(41, context(0x4100), GuestThreadState::Ready, 20, 0).unwrap();
        let old_thread_handle = session.register_thread_handle(41).unwrap();
        let old_process_handle = session.register_process_handle().unwrap();
        let old_next_generation = session.handle_table().next_linear_id();

        session.request_stop().unwrap();
        session.release_address_space(0x44).unwrap();
        session.reset();
        assert_eq!(session.handle_count(), 0);
        assert!(!session.handle_table().is_valid(old_thread_handle));
        assert!(!session.handle_table().is_valid(old_process_handle));
        assert_eq!(session.handle_table().next_linear_id(), old_next_generation);

        session.create(memory()).unwrap();
        session.bind_address_space_owner(0x44).unwrap();
        session.begin_loading().unwrap();
        session.finish_loading().unwrap();
        session.add_thread(41, context(0x4104), GuestThreadState::Ready, 20, 0).unwrap();
        let new_thread_handle = session.register_thread_handle(41).unwrap();
        assert_ne!(new_thread_handle, old_thread_handle);
        assert_eq!(session.resolve_thread_handle(new_thread_handle), Ok(41));
        assert!(!session.handle_table().is_valid(old_thread_handle));
    }

    #[test]
    fn remove_exited_thread_waits_until_all_handle_aliases_are_closed() {
        let mut session = ready_session();
        session.add_thread(51, context(0x5100), GuestThreadState::Ready, 20, 0).unwrap();
        session.add_thread(52, context(0x5200), GuestThreadState::Ready, 21, 0).unwrap();
        let first = session.register_thread_handle(51).unwrap();
        let second = session.duplicate_handle(first).unwrap();
        session.start_thread(51).unwrap();

        let exit = CpuExit::SupervisorCall { immediate: 0x0A };
        session.save_thread_exit(51, context(0x5104), exit.clone()).unwrap();
        let svc_context = GuestSvcContext {
            thread_id: 51,
            pc: 0x5104,
            sp: 0x8000,
            pstate: 0x3C5,
            x: [0; 8],
        };
        session.apply_svc_result(
            51,
            &svc_context,
            &exit,
            GuestSvcResult {
                disposition: GuestSvcDisposition::ThreadExit,
                svc_number: 0x0A,
            },
        ).unwrap();
        assert_eq!(session.thread(51).unwrap().state, GuestThreadState::Exited);

        assert_eq!(
            session.remove_exited_thread(51),
            Err(GuestProcessError::ThreadHasOpenHandles)
        );
        session.close_handle(first).unwrap();
        assert_eq!(
            session.remove_exited_thread(51),
            Err(GuestProcessError::ThreadHasOpenHandles)
        );
        session.close_handle(second).unwrap();
        session.remove_exited_thread(51).unwrap();
        assert_eq!(session.thread(51), None);
        assert_eq!(session.thread(52).unwrap().state, GuestThreadState::Ready);
    }

    #[test]
    fn reset_advances_generation_and_clears_all_process_owned_state() {
        let mut session = ready_session();
        let generation = session.lifecycle_generation();
        session.add_thread(1, context(0x1000), GuestThreadState::Ready, 10, 0).unwrap();
        session.request_stop().unwrap();
        session.release_address_space(0x44).unwrap();
        session.reset();
        assert_eq!(session.state(), GuestProcessState::Empty);
        assert_eq!(session.lifecycle_generation(), generation + 1);
        assert_eq!(session.thread_count(), 0);
        assert_eq!(session.address_space_owner_process_id(), 0);
        assert!(!session.has_address_space());
        assert!(!session.contains_thread(1));
    }

    #[test]
    fn transfer_memory_handle_imports_shared_pages_into_another_process() {
        let mut source = ready_session();
        let mut target = GuestProcessSession::new();
        target.create(memory()).unwrap();
        target.bind_address_space_owner(0x45).unwrap();
        target.begin_loading().unwrap();
        target.finish_loading().unwrap();

        source.address_space_mut().unwrap()
            .map(0x60_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        source.address_space_mut().unwrap()
            .write(0x60_000, &[1, 2, 3, 4])
            .unwrap();
        let source_handle = source.create_transfer_memory(
            0x60_000, PAGE_SIZE as u64, 3,
        ).unwrap();
        let transfer = source.export_transfer_memory_handle(source_handle).unwrap();
        let target_handle = target.import_transfer_memory_handle(&transfer).unwrap();
        target.map_transfer_memory(
            target_handle, 0x70_000, PAGE_SIZE as u64, 3,
        ).unwrap();

        target.address_space_mut().unwrap()
            .write(0x70_000, &[9, 8, 7, 6])
            .unwrap();
        let mut observed = [0u8; 4];
        source.address_space().unwrap().read(0x60_000, &mut observed).unwrap();
        assert_eq!(observed, [9, 8, 7, 6]);

        source.address_space_mut().unwrap().unmap(0x60_000).unwrap();
        assert_eq!(
            source.transfer_memory_info(source_handle),
            Err(GuestProcessError::InvalidTransferMemory),
        );
        // The receiver owns a pinned backing reference and does not depend on
        // the source process retaining its old virtual mapping.
        assert!(target.transfer_memory_info(target_handle).is_ok());
        target.address_space().unwrap().read(0x70_000, &mut observed).unwrap();
        assert_eq!(observed, [9, 8, 7, 6]);
    }

}

#[cfg(test)]
mod guest_thread_map_tests {
    use super::*;

    #[test]
    fn thread_map_keeps_sorted_order_and_duplicate_rejection() {
        let mut map = GuestThreadMap::new();
        map.try_insert(30, "third").unwrap();
        map.try_insert(10, "first").unwrap();
        map.try_insert(20, "second").unwrap();

        assert_eq!(map.keys().copied().collect::<Vec<_>>(), vec![10, 20, 30]);
        assert_eq!(map.get(&20), Some(&"second"));
        assert_eq!(map.remove(&20), Some("second"));
        assert_eq!(map.get(&20), None);
        assert_eq!(map.try_insert(10, "duplicate"), Err(GuestProcessError::DuplicateThreadId));
    }

    #[test]
    fn thread_map_metadata_failure_does_not_publish_a_thread() {
        let mut map = GuestThreadMap::new();
        map.try_insert(20, "existing").unwrap();
        let result = map.try_insert_with(10, "staged", |_entries, _additional| Err(()));
        assert_eq!(result, Err(GuestProcessError::AllocationFailure));
        assert_eq!(map.keys().copied().collect::<Vec<_>>(), vec![20]);
        assert_eq!(map.get(&10), None);
        assert_eq!(map.get(&20), Some(&"existing"));
    }
}

