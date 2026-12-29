//! Rust-owned event synchronization objects and process-scoped handles.
//!
//! Event read/write handles remain entries in GuestProcessSession's one typed
//! handle table. The endpoint registry gives those handles rights and shared
//! signal-state semantics without creating a duplicate handle namespace.

use crate::guest_handles::{allocate_guest_kernel_object_id, GuestHandle, GuestHandleError, GuestHandleObject, GUEST_HANDLE_TABLE_CAPACITY};
use crate::guest_process::{GuestProcessError, GuestProcessSession, GuestProcessState};
use crate::guest_sync_abi::{
    GuestSyncDecodeError, GuestSyncSvcResult, GuestSyncSvcAbi, GuestSyncWaitCall,
    HorizonSyncSvcId, GUEST_SYNC_MAX_WAIT_HANDLES,
};
use crate::horizon_svc::{GuestSvcContext, GuestSvcDisposition, GuestSvcResult};
use crate::guest_process::GuestThreadState;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::guest_thread_resources::GuestThreadLocalRegionProvider;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AddressSpaceEpoch {
    identity: u64,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestEventEndpoint {
    object_id: u64,
    signal_id: u64,
    writable: bool,
}

#[derive(Clone)]
struct GuestEventSignal {
    signal_id: u64,
    signaled: Arc<AtomicBool>,
}

/// A transferable event endpoint snapshot. Its shared state outlives either
/// process-local handle table while an IPC message is in flight.
#[derive(Clone)]
pub(crate) struct GuestEventTransfer {
    pub(crate) object_id: u64,
    pub(crate) signal_id: u64,
    pub(crate) writable: bool,
    pub(crate) signaled: Arc<AtomicBool>,
}

/// Shared process wait state. A copied process handle is an alias to this
/// state, not a snapshot: ResetSignal and terminal notification are visible
/// through every process-local handle table importing the object.
#[derive(Debug)]
pub(crate) struct GuestProcessWaitState {
    pub(crate) state_change_signaled: AtomicBool,
    pub(crate) start_published: AtomicBool,
    pub(crate) exited: AtomicBool,
}

#[derive(Clone, Debug)]
struct GuestProcessWaitObject {
    process_id: u64,
    process_generation: u64,
    state: Arc<GuestProcessWaitState>,
}

/// Shared backing retained while a process wait handle is carried by HIPC.
#[derive(Clone)]
pub(crate) struct GuestProcessWaitTransfer {
    pub(crate) process_id: u64,
    pub(crate) process_generation: u64,
    pub(crate) state: Arc<GuestProcessWaitState>,
}

/// Terminal state shared by process-qualified remote thread wait handles.
#[derive(Debug)]
pub(crate) struct GuestThreadWaitState {
    pub(crate) exited: AtomicBool,
}

#[derive(Clone, Debug)]
struct GuestThreadWaitObject {
    process_id: u64,
    process_generation: u64,
    thread_id: u64,
    thread_incarnation: u64,
    state: Arc<GuestThreadWaitState>,
}

/// A generation-qualified thread wait capability retained while HIPC carries it.
#[derive(Clone)]
pub(crate) struct GuestThreadWaitTransfer {
    pub(crate) process_id: u64,
    pub(crate) process_generation: u64,
    pub(crate) thread_id: u64,
    pub(crate) thread_incarnation: u64,
    pub(crate) state: Arc<GuestThreadWaitState>,
}

static PROCESS_WAIT_STATE_REGISTRY: OnceLock<
    Mutex<HashMap<(u64, u64), Weak<GuestProcessWaitState>>>,
> = OnceLock::new();

pub(crate) type GuestThreadWaitIdentity = (u64, u64, u64, u64);

static THREAD_WAIT_STATE_REGISTRY: OnceLock<
    Mutex<HashMap<GuestThreadWaitIdentity, Weak<GuestThreadWaitState>>>,
> = OnceLock::new();

/// Return the single shared wait-state backing for one process incarnation.
/// The registry stores Weak references so it never keeps an otherwise
/// unreferenced process object alive merely because it was once waited on.
fn shared_thread_wait_state(
    identity: GuestThreadWaitIdentity,
    exited: bool,
) -> Result<Arc<GuestThreadWaitState>, GuestSyncSvcResult> {
    let (process_id, process_generation, thread_id, thread_incarnation) = identity;
    if process_id == 0 || process_generation == 0
        || thread_id == 0 || thread_incarnation == 0
    {
        return Err(GuestSyncSvcResult::InvalidHandle);
    }
    let registry = THREAD_WAIT_STATE_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let mut states = registry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    states.retain(|_, state| state.strong_count() != 0);
    if let Some(state) = states.get(&identity).and_then(Weak::upgrade) {
        if exited {
            state.exited.store(true, Ordering::Release);
        }
        return Ok(state);
    }
    states.try_reserve(1).map_err(|_| GuestSyncSvcResult::OutOfResource)?;
    let state = Arc::new(GuestThreadWaitState {
        exited: AtomicBool::new(exited),
    });
    states.insert(identity, Arc::downgrade(&state));
    Ok(state)
}

fn publish_shared_thread_terminal(identity: GuestThreadWaitIdentity) {
    let Some(registry) = THREAD_WAIT_STATE_REGISTRY.get() else { return; };
    let states = registry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(state) = states.get(&identity).and_then(Weak::upgrade) {
        state.exited.store(true, Ordering::Release);
    }
}

fn shared_process_wait_state(
    process_id: u64,
    process_generation: u64,
    started: bool,
    exited: bool,
) -> Result<Arc<GuestProcessWaitState>, GuestSyncSvcResult> {
    if process_id == 0 || process_generation == 0 {
        return Err(GuestSyncSvcResult::InvalidHandle);
    }
    let registry = PROCESS_WAIT_STATE_REGISTRY.get_or_init(|| {
        Mutex::new(HashMap::new())
    });
    let mut states = registry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    states.retain(|_, state| state.strong_count() != 0);
    let key = (process_id, process_generation);
    if let Some(state) = states.get(&key).and_then(Weak::upgrade) {
        // Publish start only once. After the first publication, ResetSignal
        // remains authoritative even when another process registers an alias.
        if started && !state.start_published.swap(true, Ordering::AcqRel) {
            state.state_change_signaled.store(true, Ordering::Release);
        }
        if exited {
            state.exited.store(true, Ordering::Release);
        }
        return Ok(state);
    }

    states.try_reserve(1).map_err(|_| GuestSyncSvcResult::OutOfResource)?;
    let state = Arc::new(GuestProcessWaitState {
        state_change_signaled: AtomicBool::new(started),
        start_published: AtomicBool::new(started),
        exited: AtomicBool::new(exited),
    });
    states.insert(key, Arc::downgrade(&state));
    Ok(state)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuestWaitTarget {
    Empty,
    Event { signal_id: u64 },
    Thread { thread_id: u64, incarnation: u64 },
    ThreadWait {
        process_id: u64,
        process_generation: u64,
        thread_id: u64,
        thread_incarnation: u64,
    },
    Process { process_id: u64, process_generation: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingWait {
    thread_id: u64,
    output_index_address: u64,
    targets: [GuestWaitTarget; GUEST_SYNC_MAX_WAIT_HANDLES],
    object_count: usize,
    deadline_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestSyncCompletion {
    pub sequence: u64,
    pub thread_id: u64,
    pub output_index_address: u64,
    pub index: i32,
    pub result: GuestSyncSvcResult,
}

/// Owns event endpoint rights, shared signal state, pending waits and
/// completions for one process address-space incarnation. All handle identity
/// remains process-owned; completion capacity is reserved before a thread is
/// accepted into a blocking wait.
pub struct GuestSyncRuntime {
    owner: Option<AddressSpaceEpoch>,
    next_object_id: u64,
    endpoints: Vec<GuestEventEndpoint>,
    signals: Vec<GuestEventSignal>,
    process_wait_objects: Vec<GuestProcessWaitObject>,
    thread_wait_objects: Vec<GuestThreadWaitObject>,
    pending_waits: Vec<PendingWait>,
    completions: VecDeque<GuestSyncCompletion>,
    cancellation_pending: Vec<u64>,
    next_completion_sequence: u64,
    virtual_time_ns: u64,
}

impl Default for GuestSyncRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestSyncRuntime {
    pub fn new() -> Self {
        Self {
            owner: None,
            next_object_id: 1,
            endpoints: Vec::new(),
            signals: Vec::new(),
            process_wait_objects: Vec::new(),
            thread_wait_objects: Vec::new(),
            pending_waits: Vec::new(),
            completions: VecDeque::new(),
            cancellation_pending: Vec::new(),
            next_completion_sequence: 1,
            virtual_time_ns: 0,
        }
    }

    fn bind_or_validate_owner(
        &mut self,
        process: &GuestProcessSession,
    ) -> Result<(), GuestSyncSvcResult> {
        if process.state() != GuestProcessState::Ready {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        let epoch = AddressSpaceEpoch {
            identity: process.lifecycle_identity(),
            generation: process.lifecycle_generation(),
        };
        if epoch.identity == 0 || epoch.generation == 0 {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        match self.owner {
            None => {
                self.owner = Some(epoch);
                Ok(())
            }
            Some(owner) if owner == epoch => Ok(()),
            Some(_) => Err(GuestSyncSvcResult::InvalidState),
        }
    }

    fn validate_owner(
        &self,
        process: &GuestProcessSession,
    ) -> Result<(), GuestSyncSvcResult> {
        if process.state() != GuestProcessState::Ready {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        let epoch = AddressSpaceEpoch {
            identity: process.lifecycle_identity(),
            generation: process.lifecycle_generation(),
        };
        if epoch.identity == 0 || epoch.generation == 0 || self.owner != Some(epoch) {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        Ok(())
    }

    fn allocate_object_id(&mut self) -> Result<u64, GuestSyncSvcResult> {
        let next_local_id = self.next_object_id.checked_add(1)
            .ok_or(GuestSyncSvcResult::OutOfResource)?;
        let id = allocate_guest_kernel_object_id()
            .ok_or(GuestSyncSvcResult::OutOfResource)?;
        self.next_object_id = next_local_id;
        Ok(id)
    }

    fn map_process_error(error: GuestProcessError) -> GuestSyncSvcResult {
        match error {
            GuestProcessError::Handle(GuestHandleError::OutOfHandles) => {
                GuestSyncSvcResult::OutOfHandles
            }
            GuestProcessError::InvalidState => GuestSyncSvcResult::InvalidState,
            GuestProcessError::Handle(
                GuestHandleError::InvalidObjectId
                | GuestHandleError::InvariantFailure,
            ) => GuestSyncSvcResult::OutOfResource,
            GuestProcessError::Handle(_) => GuestSyncSvcResult::InvalidHandle,
            _ => GuestSyncSvcResult::InvalidState,
        }
    }

    fn event_endpoint(
        &self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<GuestEventEndpoint, GuestSyncSvcResult> {
        let object_id = match process.handle_object(handle)
            .map_err(Self::map_process_error)?
        {
            GuestHandleObject::Event { object_id } => object_id,
            _ => return Err(GuestSyncSvcResult::InvalidHandle),
        };
        self.endpoints.iter()
            .find(|endpoint| endpoint.object_id == object_id)
            .copied()
            .ok_or(GuestSyncSvcResult::InvalidHandle)
    }

    fn signal_index(&self, signal_id: u64) -> Option<usize> {
        self.signals.iter().position(|signal| signal.signal_id == signal_id)
    }

    fn process_wait_object_index(
        &self,
        process_id: u64,
        process_generation: u64,
    ) -> Option<usize> {
        self.process_wait_objects.iter().position(|object| {
            object.process_id == process_id
                && object.process_generation == process_generation
        })
    }

    fn thread_wait_object_index(
        &self,
        identity: GuestThreadWaitIdentity,
    ) -> Option<usize> {
        self.thread_wait_objects.iter().position(|object| {
            (object.process_id, object.process_generation, object.thread_id,
                object.thread_incarnation) == identity
        })
    }

    /// Create one writable and one readable endpoint sharing a single signal.
    /// Returns handles in native ABI order: write handle first, read handle second.
    pub fn create_event_pair(
        &mut self,
        process: &mut GuestProcessSession,
        initially_signaled: bool,
    ) -> Result<(GuestHandle, GuestHandle), GuestSyncSvcResult> {
        self.bind_or_validate_owner(process)?;
        if process.handle_count() > GUEST_HANDLE_TABLE_CAPACITY.saturating_sub(2) {
            return Err(GuestSyncSvcResult::OutOfHandles);
        }
        self.endpoints.try_reserve_exact(2)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        self.signals.try_reserve(1)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;

        let write_object_id = self.allocate_object_id()?;
        let read_object_id = self.allocate_object_id()?;
        if self.endpoints.iter().any(|endpoint| {
            endpoint.object_id == write_object_id || endpoint.object_id == read_object_id
        }) {
            return Err(GuestSyncSvcResult::OutOfResource);
        }

        let write_handle = process.insert_event_handle(write_object_id)
            .map_err(Self::map_process_error)?;
        let read_handle = match process.insert_event_handle(read_object_id) {
            Ok(handle) => handle,
            Err(error) => {
                if process.close_handle(write_handle).is_err() {
                    return Err(GuestSyncSvcResult::OutOfResource);
                }
                return Err(Self::map_process_error(error));
            }
        };

        // Use the write endpoint's unique object ID as the shared signal ID.
        self.signals.push(GuestEventSignal {
            signal_id: write_object_id,
            signaled: Arc::new(AtomicBool::new(initially_signaled)),
        });
        self.endpoints.push(GuestEventEndpoint {
            object_id: write_object_id,
            signal_id: write_object_id,
            writable: true,
        });
        self.endpoints.push(GuestEventEndpoint {
            object_id: read_object_id,
            signal_id: write_object_id,
            writable: false,
        });
        Ok((write_handle, read_handle))
    }

    /// Snapshot a live event endpoint for HIPC transfer. Only event handles
    /// are transferable by this transport; all other kernel-object types fail closed.
    pub(crate) fn export_event_handle(
        &self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<GuestEventTransfer, GuestSyncSvcResult> {
        self.validate_owner(process)?;
        let endpoint = self.event_endpoint(process, handle)?;
        let signal_index = self.signal_index(endpoint.signal_id)
            .ok_or(GuestSyncSvcResult::InvalidHandle)?;
        Ok(GuestEventTransfer {
            object_id: endpoint.object_id,
            signal_id: endpoint.signal_id,
            writable: endpoint.writable,
            signaled: Arc::clone(&self.signals[signal_index].signaled),
        })
    }

    /// Snapshot a registered process-wait handle for transfer to another
    /// process. The coordinator later subscribes the importing runtime to the
    /// target process incarnation so start/exit changes continue to propagate.
    pub(crate) fn export_process_wait_handle(
        &self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<GuestProcessWaitTransfer, GuestSyncSvcResult> {
        self.validate_owner(process)?;
        let (process_id, process_generation) = process
            .handle_table()
            .get_process(handle)
            .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
        let index = self.process_wait_object_index(process_id, process_generation)
            .ok_or(GuestSyncSvcResult::InvalidHandle)?;
        let object = &self.process_wait_objects[index];
        Ok(GuestProcessWaitTransfer {
            process_id: object.process_id,
            process_generation: object.process_generation,
            state: Arc::clone(&object.state),
        })
    }

    /// Export a local thread or an already imported thread-wait alias.
    /// The state is shared by process identity and thread incarnation.
    pub(crate) fn export_thread_wait_handle(
        &self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<GuestThreadWaitTransfer, GuestSyncSvcResult> {
        self.validate_owner(process)?;
        let identity = match process.handle_object(handle)
            .map_err(Self::map_process_error)?
        {
            GuestHandleObject::Thread { thread_id, thread_incarnation } => {
                let record = process.thread(thread_id)
                    .filter(|record| record.incarnation == thread_incarnation)
                    .ok_or(GuestSyncSvcResult::InvalidHandle)?;
                (
                    process.address_space_owner_process_id(),
                    process.process_object_generation(),
                    thread_id,
                    thread_incarnation,
                    matches!(record.state, GuestThreadState::Exited | GuestThreadState::Faulted),
                )
            }
            GuestHandleObject::ThreadWait {
                process_id, process_generation, thread_id, thread_incarnation,
            } => {
                let identity = (process_id, process_generation, thread_id, thread_incarnation);
                let index = self.thread_wait_object_index(identity)
                    .ok_or(GuestSyncSvcResult::InvalidHandle)?;
                return Ok(GuestThreadWaitTransfer {
                    process_id,
                    process_generation,
                    thread_id,
                    thread_incarnation,
                    state: Arc::clone(&self.thread_wait_objects[index].state),
                });
            }
            _ => return Err(GuestSyncSvcResult::InvalidHandle),
        };
        let (process_id, process_generation, thread_id, thread_incarnation, exited) = identity;
        let state = shared_thread_wait_state(
            (process_id, process_generation, thread_id, thread_incarnation),
            exited,
        )?;
        Ok(GuestThreadWaitTransfer {
            process_id, process_generation, thread_id, thread_incarnation, state,
        })
    }

    /// Import a batch of generation-qualified remote thread handles atomically.
    pub(crate) fn import_thread_wait_handles(
        &mut self,
        process: &mut GuestProcessSession,
        transfers: &[GuestThreadWaitTransfer],
    ) -> Result<Vec<GuestHandle>, GuestSyncSvcResult> {
        self.bind_or_validate_owner(process)?;
        if transfers.is_empty() {
            return Ok(Vec::new());
        }
        if transfers.len() > GUEST_HANDLE_TABLE_CAPACITY.saturating_sub(process.handle_count()) {
            return Err(GuestSyncSvcResult::OutOfHandles);
        }

        let mut new_object_count = 0usize;
        for (index, transfer) in transfers.iter().enumerate() {
            let identity = (
                transfer.process_id,
                transfer.process_generation,
                transfer.thread_id,
                transfer.thread_incarnation,
            );
            if identity.0 == 0 || identity.1 == 0 || identity.2 == 0 || identity.3 == 0 {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            let canonical = shared_thread_wait_state(
                identity,
                transfer.state.exited.load(Ordering::Acquire),
            )?;
            if !Arc::ptr_eq(&canonical, &transfer.state) {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            if transfers[..index].iter().any(|prior| {
                (prior.process_id, prior.process_generation, prior.thread_id,
                    prior.thread_incarnation) == identity
                    && !Arc::ptr_eq(&prior.state, &transfer.state)
            }) {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            if let Some(existing) = self.thread_wait_object_index(identity) {
                if !Arc::ptr_eq(&self.thread_wait_objects[existing].state, &transfer.state) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
            } else if !transfers[..index].iter().any(|prior| {
                (prior.process_id, prior.process_generation, prior.thread_id,
                    prior.thread_incarnation) == identity
            }) {
                new_object_count = new_object_count.checked_add(1)
                    .ok_or(GuestSyncSvcResult::OutOfResource)?;
            }
        }

        self.thread_wait_objects.try_reserve(new_object_count)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        let mut handles = Vec::new();
        handles.try_reserve_exact(transfers.len())
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;

        for transfer in transfers {
            let handle = process.insert_thread_wait_handle_identity(
                transfer.process_id,
                transfer.process_generation,
                transfer.thread_id,
                transfer.thread_incarnation,
            ).map_err(Self::map_process_error)?;
            handles.push(handle);
            let identity = (
                transfer.process_id,
                transfer.process_generation,
                transfer.thread_id,
                transfer.thread_incarnation,
            );
            if self.thread_wait_object_index(identity).is_none() {
                self.thread_wait_objects.push(GuestThreadWaitObject {
                    process_id: transfer.process_id,
                    process_generation: transfer.process_generation,
                    thread_id: transfer.thread_id,
                    thread_incarnation: transfer.thread_incarnation,
                    state: Arc::clone(&transfer.state),
                });
            }
        }
        Ok(handles)
    }

    /// Thread identities retained here are mirrored by the process coordinator.
    pub(crate) fn thread_wait_targets(
        &self,
    ) -> impl Iterator<Item = GuestThreadWaitIdentity> + '_ {
        self.thread_wait_objects.iter().map(|object| (
            object.process_id,
            object.process_generation,
            object.thread_id,
            object.thread_incarnation,
        ))
    }

    /// Complete waits in this runtime after the coordinator observes that the
    /// exact target process/thread incarnation has exited or faulted.
    pub(crate) fn notify_thread_wait_terminal_identity(
        &mut self,
        process: &GuestProcessSession,
        identity: GuestThreadWaitIdentity,
    ) -> bool {
        if self.validate_owner(process).is_err() {
            return false;
        }
        let Some(index) = self.thread_wait_object_index(identity) else {
            return false;
        };
        self.thread_wait_objects[index].state.exited.store(true, Ordering::Release);
        self.complete_waiters_for_target(
            GuestWaitTarget::ThreadWait {
                process_id: identity.0,
                process_generation: identity.1,
                thread_id: identity.2,
                thread_incarnation: identity.3,
            },
            GuestSyncSvcResult::Success,
        );
        self.prune_orphan_thread_wait_objects(process);
        true
    }

    /// Import a batch of event endpoints atomically. All endpoint/signal
    /// metadata and handle-table capacity is reserved before the first handle
    /// becomes visible. Repeated descriptors for one endpoint create aliases.
    pub(crate) fn import_event_handles(
        &mut self,
        process: &mut GuestProcessSession,
        transfers: &[GuestEventTransfer],
    ) -> Result<Vec<GuestHandle>, GuestSyncSvcResult> {
        self.bind_or_validate_owner(process)?;
        if transfers.is_empty() {
            return Ok(Vec::new());
        }
        if transfers.len() > GUEST_HANDLE_TABLE_CAPACITY.saturating_sub(process.handle_count()) {
            return Err(GuestSyncSvcResult::OutOfHandles);
        }

        let mut new_endpoint_count = 0usize;
        let mut new_signal_count = 0usize;
        for (index, transfer) in transfers.iter().enumerate() {
            if transfer.object_id == 0 || transfer.signal_id == 0 {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            if let Some(endpoint) = self.endpoints.iter()
                .find(|endpoint| endpoint.object_id == transfer.object_id)
            {
                if endpoint.signal_id != transfer.signal_id
                    || endpoint.writable != transfer.writable
                {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
                let Some(signal_index) = self.signal_index(transfer.signal_id) else {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                };
                if !Arc::ptr_eq(&self.signals[signal_index].signaled, &transfer.signaled) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
            } else {
                if transfers[..index].iter().any(|prior| {
                    prior.object_id == transfer.object_id
                        && (prior.signal_id != transfer.signal_id
                            || prior.writable != transfer.writable
                            || !Arc::ptr_eq(&prior.signaled, &transfer.signaled))
                }) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
                if !transfers[..index].iter().any(|prior| prior.object_id == transfer.object_id) {
                    new_endpoint_count = new_endpoint_count.checked_add(1)
                        .ok_or(GuestSyncSvcResult::OutOfResource)?;
                }
            }
            if let Some(signal_index) = self.signal_index(transfer.signal_id) {
                if !Arc::ptr_eq(&self.signals[signal_index].signaled, &transfer.signaled) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
            } else {
                if transfers[..index].iter().any(|prior| {
                    prior.signal_id == transfer.signal_id
                        && !Arc::ptr_eq(&prior.signaled, &transfer.signaled)
                }) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
                if !transfers[..index].iter().any(|prior| prior.signal_id == transfer.signal_id) {
                    new_signal_count = new_signal_count.checked_add(1)
                        .ok_or(GuestSyncSvcResult::OutOfResource)?;
                }
            }
        }

        self.endpoints.try_reserve(new_endpoint_count)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        self.signals.try_reserve(new_signal_count)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        let mut handles = Vec::new();
        handles.try_reserve_exact(transfers.len())
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        let original_endpoint_count = self.endpoints.len();
        let original_signal_count = self.signals.len();

        for transfer in transfers {
            let handle = match process.insert_event_handle(transfer.object_id) {
                Ok(handle) => handle,
                Err(error) => {
                    for prior in handles.iter().copied() {
                        let _ = process.close_handle(prior);
                    }
                    self.endpoints.truncate(original_endpoint_count);
                    self.signals.truncate(original_signal_count);
                    return Err(Self::map_process_error(error));
                }
            };
            handles.push(handle);
            if !self.endpoints.iter().any(|endpoint| endpoint.object_id == transfer.object_id) {
                self.endpoints.push(GuestEventEndpoint {
                    object_id: transfer.object_id,
                    signal_id: transfer.signal_id,
                    writable: transfer.writable,
                });
            }
            if self.signal_index(transfer.signal_id).is_none() {
                self.signals.push(GuestEventSignal {
                    signal_id: transfer.signal_id,
                    signaled: Arc::clone(&transfer.signaled),
                });
            }
        }
        Ok(handles)
    }

    /// Import process wait handles into this process. The batch is preflighted
    /// and reserves all metadata/result storage before any guest handle is
    /// published; repeated descriptors create distinct aliases to one object.
    pub(crate) fn import_process_wait_handles(
        &mut self,
        process: &mut GuestProcessSession,
        transfers: &[GuestProcessWaitTransfer],
    ) -> Result<Vec<GuestHandle>, GuestSyncSvcResult> {
        self.bind_or_validate_owner(process)?;
        if transfers.is_empty() {
            return Ok(Vec::new());
        }
        if transfers.len() > GUEST_HANDLE_TABLE_CAPACITY.saturating_sub(process.handle_count()) {
            return Err(GuestSyncSvcResult::OutOfHandles);
        }

        let mut new_object_count = 0usize;
        for (index, transfer) in transfers.iter().enumerate() {
            if transfer.process_id == 0 || transfer.process_generation == 0 {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            if transfers[..index].iter().any(|prior| {
                prior.process_id == transfer.process_id
                    && prior.process_generation == transfer.process_generation
                    && !Arc::ptr_eq(&prior.state, &transfer.state)
            }) {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            if let Some(existing_index) = self.process_wait_object_index(
                transfer.process_id,
                transfer.process_generation,
            ) {
                if !Arc::ptr_eq(
                    &self.process_wait_objects[existing_index].state,
                    &transfer.state,
                ) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
            }
            if self.process_wait_object_index(
                transfer.process_id,
                transfer.process_generation,
            ).is_none()
                && !transfers[..index].iter().any(|prior| {
                    prior.process_id == transfer.process_id
                        && prior.process_generation == transfer.process_generation
                })
            {
                new_object_count = new_object_count.checked_add(1)
                    .ok_or(GuestSyncSvcResult::OutOfResource)?;
            }
        }
        self.process_wait_objects.try_reserve(new_object_count)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        let mut handles = Vec::new();
        handles.try_reserve_exact(transfers.len())
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;

        // The table is fixed-capacity and the full batch capacity was checked
        // above. No allocation or fallible metadata operation remains once the
        // first alias is inserted.
        for transfer in transfers {
            let handle = process.insert_process_handle_identity(
                transfer.process_id,
                transfer.process_generation,
            ).map_err(Self::map_process_error)?;
            handles.push(handle);
            if let Some(index) = self.process_wait_object_index(
                transfer.process_id,
                transfer.process_generation,
            ) {
                let existing = &mut self.process_wait_objects[index];
                transfer.state.state_change_signaled.fetch_or(
                    existing.state.state_change_signaled.load(Ordering::Acquire),
                    Ordering::AcqRel,
                );
                transfer.state.start_published.fetch_or(
                    existing.state.start_published.load(Ordering::Acquire),
                    Ordering::AcqRel,
                );
                transfer.state.exited.fetch_or(
                    existing.state.exited.load(Ordering::Acquire),
                    Ordering::AcqRel,
                );
                existing.state = Arc::clone(&transfer.state);
            } else {
                self.process_wait_objects.push(GuestProcessWaitObject {
                    process_id: transfer.process_id,
                    process_generation: transfer.process_generation,
                    state: Arc::clone(&transfer.state),
                });
            }
        }
        Ok(handles)
    }

    /// Export the process identities currently retained by this runtime. The
    /// coordinator uses these to discover HIPC-imported process handles and
    /// maintain generation-scoped lifecycle subscriptions.
    pub(crate) fn process_wait_targets(
        &self,
    ) -> impl Iterator<Item = (u64, u64, bool, bool)> + '_ {
        self.process_wait_objects.iter().map(|object| (
            object.process_id,
            object.process_generation,
            object.state.start_published.load(Ordering::Acquire),
            object.state.exited.load(Ordering::Acquire),
        ))
    }

    /// Import a typed process handle from another process session into this
    /// process's handle table. The returned identity is paired with a
    /// generation and the runtime records whether the target is already
    /// terminal. The process manager must call notify_process_terminal on this
    /// runtime when the target later stops or faults. The generation comes from
    /// the globally unique address-space identity, not a per-session counter.
    pub fn register_process_wait_handle(
        &mut self,
        process: &mut GuestProcessSession,
        target: &GuestProcessSession,
    ) -> Result<GuestHandle, GuestSyncSvcResult> {
        self.bind_or_validate_owner(process)?;
        let process_id = target.address_space_owner_process_id();
        let process_generation = target.process_object_generation();
        if process_id == 0 || process_generation == 0 {
            return Err(GuestSyncSvcResult::InvalidState);
        }

        let exited = matches!(
            target.state(),
            GuestProcessState::Stopped | GuestProcessState::Faulted
        );
        let state_change_signaled = target.has_started();
        let existing = self.process_wait_object_index(process_id, process_generation);
        let shared_state = match existing {
            Some(index) => Arc::clone(&self.process_wait_objects[index].state),
            None => {
                self.process_wait_objects.try_reserve(1)
                    .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
                shared_process_wait_state(
                    process_id,
                    process_generation,
                    state_change_signaled,
                    exited,
                )?
            }
        };
        // A missed first-start notification may be published here, but an
        // already-published state is never re-signaled after ResetSignal.
        if state_change_signaled
            && !shared_state.start_published.swap(true, Ordering::AcqRel)
        {
            shared_state.state_change_signaled.store(true, Ordering::Release);
        }
        if exited {
            shared_state.exited.store(true, Ordering::Release);
        }

        let handle = process.insert_process_handle_identity(process_id, process_generation)
            .map_err(Self::map_process_error)?;
        if existing.is_none() {
            self.process_wait_objects.push(GuestProcessWaitObject {
                process_id,
                process_generation,
                state: shared_state,
            });
        }
        Ok(handle)
    }

    /// Process-manager callback for the first successful guest-thread start.
    /// This publishes the process state-change signal once; ResetSignal may
    /// clear it while the process remains non-terminal.
    pub fn notify_process_started(
        &mut self,
        process: &GuestProcessSession,
        target: &GuestProcessSession,
    ) -> bool {
        if self.validate_owner(process).is_err()
            || !target.has_started()
            || matches!(target.state(), GuestProcessState::Stopped | GuestProcessState::Faulted)
        {
            return false;
        }
        let process_id = target.address_space_owner_process_id();
        let process_generation = target.process_object_generation();
        let Some(index) = self.process_wait_object_index(process_id, process_generation) else {
            return false;
        };
        let state = &self.process_wait_objects[index].state;
        if state.exited.load(Ordering::Acquire) {
            return false;
        }
        if !state.start_published.swap(true, Ordering::AcqRel) {
            state.state_change_signaled.store(true, Ordering::Release);
        }
        // Every process-local runtime sharing this state must complete its own
        // pending waits when the first publication becomes visible.
        if state.state_change_signaled.load(Ordering::Acquire) {
            self.complete_waiters_for_target(
                GuestWaitTarget::Process {
                    process_id,
                    process_generation,
                },
                GuestSyncSvcResult::Success,
            );
        }
        true
    }

    /// Process-manager callback for a target GuestProcessSession that has
    /// reached Stopped/Faulted. Exit is terminal and remains signaled even if
    /// ResetSignal is subsequently called.
    pub fn notify_process_terminal(
        &mut self,
        process: &GuestProcessSession,
        target: &GuestProcessSession,
    ) -> bool {
        if self.validate_owner(process).is_err()
            || !matches!(
                target.state(),
                GuestProcessState::Stopped | GuestProcessState::Faulted
            )
        {
            return false;
        }
        let process_id = target.address_space_owner_process_id();
        let process_generation = target.process_object_generation();
        let Some(index) = self.process_wait_object_index(process_id, process_generation) else {
            return false;
        };
        self.process_wait_objects[index].state.exited.store(true, Ordering::Release);
        self.complete_waiters_for_target(
            GuestWaitTarget::Process {
                process_id,
                process_generation,
            },
            GuestSyncSvcResult::Success,
        );
        self.prune_orphan_process_wait_objects(process);
        true
    }

    pub fn duplicate_handle(
        &mut self,
        process: &mut GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<GuestHandle, GuestSyncSvcResult> {
        self.validate_owner(process)?;
        match process.handle_object(handle).map_err(Self::map_process_error)? {
            GuestHandleObject::Event { object_id } => {
                if !self.endpoints.iter().any(|endpoint| endpoint.object_id == object_id) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
            }
            GuestHandleObject::Process { process_id, process_generation } => {
                if self.process_wait_object_index(process_id, process_generation).is_none() {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
            }
            GuestHandleObject::Thread { thread_id, thread_incarnation } => {
                if !process.thread(thread_id).is_some_and(|record| {
                    record.incarnation == thread_incarnation
                }) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
            }
            GuestHandleObject::ThreadWait {
                process_id, process_generation, thread_id, thread_incarnation,
            } => {
                if self.thread_wait_object_index((
                    process_id, process_generation, thread_id, thread_incarnation,
                )).is_none() {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
            }
            GuestHandleObject::Session { .. }
            | GuestHandleObject::SharedMemory { .. }
            | GuestHandleObject::TransferMemory { .. }
            | GuestHandleObject::ServicePort { .. } => return Err(GuestSyncSvcResult::InvalidHandle),
        }
        process.duplicate_handle(handle).map_err(Self::map_process_error)
    }

    pub fn signal_event(
        &mut self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> GuestSyncSvcResult {
        if self.validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        let endpoint = match self.event_endpoint(process, handle) {
            Ok(endpoint) => endpoint,
            Err(error) => return error,
        };
        if !endpoint.writable {
            return GuestSyncSvcResult::InvalidHandle;
        }
        let Some(index) = self.signal_index(endpoint.signal_id) else {
            return GuestSyncSvcResult::InvalidHandle;
        };
        self.signals[index].signaled.store(true, Ordering::Release);
        self.complete_waiters_for_signal(endpoint.signal_id, GuestSyncSvcResult::Success);
        GuestSyncSvcResult::Success
    }

    /// ClearEvent is idempotent and accepts either endpoint of an event pair.
    pub fn clear_event(
        &mut self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> GuestSyncSvcResult {
        if self.validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        let endpoint = match self.event_endpoint(process, handle) {
            Ok(endpoint) => endpoint,
            Err(error) => return error,
        };
        let Some(index) = self.signal_index(endpoint.signal_id) else {
            return GuestSyncSvcResult::InvalidHandle;
        };
        self.signals[index].signaled.store(false, Ordering::Release);
        GuestSyncSvcResult::Success
    }

    /// ResetSignal is distinct from ClearEvent: only the readable endpoint
    /// may reset, and an already-unsignaled event returns InvalidState.
    pub fn reset_signal(
        &mut self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> GuestSyncSvcResult {
        if self.validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        let object = process.handle_object(handle).map_err(Self::map_process_error);
        match object {
            Ok(GuestHandleObject::Event { object_id }) => {
                let endpoint = self.endpoints.iter()
                    .find(|endpoint| endpoint.object_id == object_id)
                    .copied()
                    .ok_or(GuestSyncSvcResult::InvalidHandle);
                let endpoint = match endpoint {
                    Ok(endpoint) => endpoint,
                    Err(error) => return error,
                };
                if endpoint.writable {
                    return GuestSyncSvcResult::InvalidHandle;
                }
                let Some(index) = self.signal_index(endpoint.signal_id) else {
                    return GuestSyncSvcResult::InvalidHandle;
                };
                if !self.signals[index].signaled.load(Ordering::Acquire) {
                    return GuestSyncSvcResult::InvalidState;
                }
                self.signals[index].signaled.store(false, Ordering::Release);
                GuestSyncSvcResult::Success
            }
            Ok(GuestHandleObject::Process { process_id, process_generation }) => {
                let Some(index) = self.process_wait_object_index(process_id, process_generation) else {
                    return GuestSyncSvcResult::InvalidHandle;
                };
                let state = &self.process_wait_objects[index].state;
                if state.exited.load(Ordering::Acquire)
                    || !state.state_change_signaled.load(Ordering::Acquire)
                {
                    return GuestSyncSvcResult::InvalidState;
                }
                state.state_change_signaled.store(false, Ordering::Release);
                GuestSyncSvcResult::Success
            }
            Ok(
                GuestHandleObject::Thread { .. }
                | GuestHandleObject::ThreadWait { .. }
                | GuestHandleObject::Session { .. }
                | GuestHandleObject::SharedMemory { .. }
                | GuestHandleObject::TransferMemory { .. }
                | GuestHandleObject::ServicePort { .. }
            )
            | Err(_) => GuestSyncSvcResult::InvalidHandle,
        }
    }

    pub fn is_signaled(
        &self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<bool, GuestSyncSvcResult> {
        self.validate_owner(process)?;
        match process.handle_object(handle).map_err(Self::map_process_error)? {
            GuestHandleObject::Event { object_id } => {
                let endpoint = self.endpoints.iter()
                    .find(|endpoint| endpoint.object_id == object_id)
                    .ok_or(GuestSyncSvcResult::InvalidHandle)?;
                let index = self.signal_index(endpoint.signal_id)
                    .ok_or(GuestSyncSvcResult::InvalidHandle)?;
                Ok(self.signals[index].signaled.load(Ordering::Acquire))
            }
            GuestHandleObject::Process { process_id, process_generation } => {
                let index = self.process_wait_object_index(process_id, process_generation)
                    .ok_or(GuestSyncSvcResult::InvalidHandle)?;
                let state = &self.process_wait_objects[index].state;
                Ok(
                    state.exited.load(Ordering::Acquire)
                        || state.state_change_signaled.load(Ordering::Acquire),
                )
            }
            GuestHandleObject::ThreadWait {
                process_id, process_generation, thread_id, thread_incarnation,
            } => {
                let index = self.thread_wait_object_index((
                    process_id, process_generation, thread_id, thread_incarnation,
                )).ok_or(GuestSyncSvcResult::InvalidHandle)?;
                Ok(self.thread_wait_objects[index].state.exited.load(Ordering::Acquire))
            }
            GuestHandleObject::Thread { .. }
            | GuestHandleObject::Session { .. }
            | GuestHandleObject::SharedMemory { .. }
            | GuestHandleObject::TransferMemory { .. }
            | GuestHandleObject::ServicePort { .. } => {
                Err(GuestSyncSvcResult::InvalidHandle)
            }
        }
    }

    /// Close one alias. Endpoint metadata is released only after its final
    /// handle alias closes; shared signal state is released after both endpoints
    /// (and all of their aliases) are gone.
    pub fn close_handle(
        &mut self,
        process: &mut GuestProcessSession,
        handle: GuestHandle,
    ) -> GuestSyncSvcResult {
        if self.validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        let object = match process.handle_object(handle) {
            Ok(object) => object,
            Err(_) => return GuestSyncSvcResult::InvalidHandle,
        };
        if process.close_handle(handle).is_err() {
            return GuestSyncSvcResult::InvalidHandle;
        }

        if process.handle_object_reference_count(object) == 0 {
            match object {
                GuestHandleObject::Event { object_id } => {
                    let Some(position) = self.endpoints.iter()
                        .position(|endpoint| endpoint.object_id == object_id)
                    else {
                        return GuestSyncSvcResult::InvalidHandle;
                    };
                    let removed = self.endpoints.remove(position);
                    if !self.endpoints.iter().any(|endpoint| endpoint.signal_id == removed.signal_id)
                        && !self.pending_waits.iter().any(|wait| {
                            wait.targets[..wait.object_count].contains(
                                &GuestWaitTarget::Event { signal_id: removed.signal_id }
                            )
                        })
                    {
                        if let Some(signal) = self.signal_index(removed.signal_id) {
                            self.signals.remove(signal);
                        }
                    }
                }
                GuestHandleObject::Process { .. }
                | GuestHandleObject::Thread { .. }
                | GuestHandleObject::ThreadWait { .. }
                | GuestHandleObject::Session { .. }
                | GuestHandleObject::SharedMemory { .. }
                | GuestHandleObject::TransferMemory { .. }
                | GuestHandleObject::ServicePort { .. } => {}
            }
        }
        self.prune_orphan_process_wait_objects(process);
        self.prune_orphan_thread_wait_objects(process);
        GuestSyncSvcResult::Success
    }

    /// Close a mixed HIPC batch of transferable event and process handles.
    /// Every identity and object-registry entry is validated before the fixed
    /// handle table is changed.
    pub(crate) fn close_ipc_handles_batch(
        &mut self,
        process: &mut GuestProcessSession,
        handles: &[GuestHandle],
    ) -> GuestSyncSvcResult {
        if handles.is_empty() {
            return GuestSyncSvcResult::Success;
        }
        if self.bind_or_validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        for (index, handle) in handles.iter().copied().enumerate() {
            if handles[..index].contains(&handle) {
                return GuestSyncSvcResult::InvalidHandle;
            }
            match process.handle_object(handle) {
                Ok(GuestHandleObject::Event { object_id }) => {
                    if !self.endpoints.iter().any(|endpoint| endpoint.object_id == object_id) {
                        return GuestSyncSvcResult::InvalidHandle;
                    }
                }
                Ok(GuestHandleObject::Process { process_id, process_generation }) => {
                    if self.process_wait_object_index(process_id, process_generation).is_none() {
                        return GuestSyncSvcResult::InvalidHandle;
                    }
                }
                Ok(GuestHandleObject::Thread { thread_id, thread_incarnation }) => {
                    if !process.thread(thread_id).is_some_and(|thread| {
                        thread.incarnation == thread_incarnation
                    }) {
                        return GuestSyncSvcResult::InvalidHandle;
                    }
                }
                Ok(GuestHandleObject::ThreadWait {
                    process_id, process_generation, thread_id, thread_incarnation,
                }) => {
                    if self.thread_wait_object_index((
                        process_id, process_generation, thread_id, thread_incarnation,
                    )).is_none() {
                        return GuestSyncSvcResult::InvalidHandle;
                    }
                }
                Ok(GuestHandleObject::Session { .. }
                    | GuestHandleObject::SharedMemory { .. }
                    | GuestHandleObject::TransferMemory { .. }
                    | GuestHandleObject::ServicePort { .. }) => {}
                _ => return GuestSyncSvcResult::InvalidHandle,
            }
        }

        let removed = match process.close_handles_batch(handles) {
            Ok(objects) => objects,
            Err(_) => return GuestSyncSvcResult::InvalidHandle,
        };
        for object in removed {
            if process.handle_object_reference_count(object) != 0 {
                continue;
            }
            if let GuestHandleObject::Event { object_id } = object {
                if let Some(position) = self.endpoints.iter()
                    .position(|endpoint| endpoint.object_id == object_id)
                {
                    self.endpoints.remove(position);
                }
            }
        }
        self.prune_orphan_signals();
        self.prune_orphan_process_wait_objects(process);
        self.prune_orphan_thread_wait_objects(process);
        GuestSyncSvcResult::Success
    }

    /// Close an entire set of event handles transactionally. All handles
    /// and event metadata are checked before the process handle table changes;
    /// metadata cleanup after that point is allocation-free and infallible.
    pub(crate) fn close_event_handles_batch(
        &mut self,
        process: &mut GuestProcessSession,
        handles: &[GuestHandle],
    ) -> GuestSyncSvcResult {
        if handles.is_empty() {
            return GuestSyncSvcResult::Success;
        }
        if self.validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        for (index, handle) in handles.iter().copied().enumerate() {
            if handles[..index].contains(&handle) {
                return GuestSyncSvcResult::InvalidHandle;
            }
            let Ok(GuestHandleObject::Event { object_id }) = process.handle_object(handle) else {
                return GuestSyncSvcResult::InvalidHandle;
            };
            if !self.endpoints.iter().any(|endpoint| endpoint.object_id == object_id) {
                return GuestSyncSvcResult::InvalidHandle;
            }
        }

        let removed = match process.close_handles_batch(handles) {
            Ok(objects) => objects,
            Err(_) => return GuestSyncSvcResult::InvalidHandle,
        };
        for object in removed {
            if process.handle_object_reference_count(object) != 0 {
                continue;
            }
            let GuestHandleObject::Event { object_id } = object else {
                // The preflight above makes this unreachable.
                continue;
            };
            if let Some(position) = self.endpoints.iter()
                .position(|endpoint| endpoint.object_id == object_id)
            {
                self.endpoints.remove(position);
            }
        }
        self.prune_orphan_signals();
        GuestSyncSvcResult::Success
    }

    pub fn prune_orphan_process_wait_objects(
        &mut self,
        process: &GuestProcessSession,
    ) {
        let mut index = 0;
        while index < self.process_wait_objects.len() {
            let object = &self.process_wait_objects[index];
            let identity = GuestHandleObject::Process {
                process_id: object.process_id,
                process_generation: object.process_generation,
            };
            let has_handle = process.handle_object_reference_count(identity) != 0;
            let has_wait = self.pending_waits.iter().any(|wait| {
                wait.targets[..wait.object_count].contains(
                    &GuestWaitTarget::Process {
                        process_id: object.process_id,
                        process_generation: object.process_generation,
                    }
                )
            });
            if !has_handle && !has_wait {
                self.process_wait_objects.remove(index);
            } else {
                index += 1;
            }
        }
    }

    fn prune_orphan_thread_wait_objects(&mut self, process: &GuestProcessSession) {
        let mut index = 0;
        while index < self.thread_wait_objects.len() {
            let object = &self.thread_wait_objects[index];
            let identity = GuestHandleObject::ThreadWait {
                process_id: object.process_id,
                process_generation: object.process_generation,
                thread_id: object.thread_id,
                thread_incarnation: object.thread_incarnation,
            };
            let target = GuestWaitTarget::ThreadWait {
                process_id: object.process_id,
                process_generation: object.process_generation,
                thread_id: object.thread_id,
                thread_incarnation: object.thread_incarnation,
            };
            let has_handle = process.handle_object_reference_count(identity) != 0;
            let has_wait = self.pending_waits.iter().any(|wait| {
                wait.targets[..wait.object_count].contains(&target)
            });
            if !has_handle && !has_wait {
                self.thread_wait_objects.remove(index);
            } else {
                index += 1;
            }
        }
    }

    /// Dispatch event-related Horizon SVCs after the CPU has yielded at an
    /// SVC boundary. Unsupported sync SVCs return None for a later runtime.
    pub fn dispatch_event_svc(
        &mut self,
        process: &mut GuestProcessSession,
        svc_number: u32,
        context: &mut GuestSvcContext,
    ) -> Option<GuestSvcResult> {
        let svc = match svc_number {
            value if value == HorizonSyncSvcId::CreateEvent as u32 => HorizonSyncSvcId::CreateEvent,
            value if value == HorizonSyncSvcId::SignalEvent as u32 => HorizonSyncSvcId::SignalEvent,
            value if value == HorizonSyncSvcId::ClearEvent as u32 => HorizonSyncSvcId::ClearEvent,
            value if value == HorizonSyncSvcId::CloseHandle as u32 => HorizonSyncSvcId::CloseHandle,
            value if value == HorizonSyncSvcId::ResetSignal as u32 => HorizonSyncSvcId::ResetSignal,
            value if value == HorizonSyncSvcId::WaitSynchronization as u32 => HorizonSyncSvcId::WaitSynchronization,
            value if value == HorizonSyncSvcId::CancelSynchronization as u32 => HorizonSyncSvcId::CancelSynchronization,
            _ => return None,
        };

        let mut disposition = GuestSvcDisposition::Handled;
        let result = match svc {
            HorizonSyncSvcId::CreateEvent => {
                let write_address = context.x[0];
                let read_address = context.x[1];
                let pointers_valid = process.address_space().is_some_and(|memory| {
                    GuestSyncSvcAbi::validate_handle_output_pointers(
                        memory, write_address, read_address,
                    )
                });
                if !pointers_valid {
                    GuestSyncSvcResult::InvalidPointer
                } else {
                    match self.create_event_pair(process, false) {
                        Err(error) => error,
                        Ok((write_handle, read_handle)) => {
                            let write_ok = process.address_space_mut().is_some_and(|memory| {
                                GuestSyncSvcAbi::write_handle(memory, write_address, write_handle)
                            });
                            let read_ok = write_ok && process.address_space_mut().is_some_and(|memory| {
                                GuestSyncSvcAbi::write_handle(memory, read_address, read_handle)
                            });
                            if write_ok && read_ok {
                                GuestSyncSvcResult::Success
                            } else {
                                let write_close = self.close_handle(process, write_handle);
                                let read_close = self.close_handle(process, read_handle);
                                if write_close != GuestSyncSvcResult::Success
                                    || read_close != GuestSyncSvcResult::Success
                                {
                                    disposition = GuestSvcDisposition::ProcessExit;
                                    GuestSyncSvcResult::OutOfResource
                                } else {
                                    GuestSyncSvcResult::InvalidPointer
                                }
                            }
                        }
                    }
                }
            }
            HorizonSyncSvcId::SignalEvent => {
                self.signal_event(process, context.x[0] as u32)
            }
            HorizonSyncSvcId::ClearEvent => {
                self.clear_event(process, context.x[0] as u32)
            }
            HorizonSyncSvcId::CloseHandle => {
                self.close_handle(process, context.x[0] as u32)
            }
            HorizonSyncSvcId::ResetSignal => {
                self.reset_signal(process, context.x[0] as u32)
            }
            HorizonSyncSvcId::WaitSynchronization => {
                match self.wait_synchronization(process, context) {
                    Ok(WaitSvcOutcome::Completed(result)) => result,
                    Ok(WaitSvcOutcome::Blocked) => {
                        disposition = GuestSvcDisposition::Blocked;
                        GuestSyncSvcResult::Success
                    }
                    Err(result) => result,
                }
            }
            HorizonSyncSvcId::CancelSynchronization => {
                self.cancel_synchronization(process, context.x[0] as u32)
            }
        };
        context.x[0] = result as u32 as u64;
        Some(GuestSvcResult {
            disposition,
            svc_number,
        })
    }

    fn write_wait_index(
        process: &mut GuestProcessSession,
        address: u64,
        index: i32,
    ) -> bool {
        process.address_space_mut().is_some_and(|memory| {
            GuestSyncSvcAbi::write_wait_index(memory, address, index)
        })
    }

    fn wait_synchronization(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> Result<WaitSvcOutcome, GuestSyncSvcResult> {
        self.bind_or_validate_owner(process)?;
        let memory = process.address_space()
            .ok_or(GuestSyncSvcResult::InvalidState)?;
        let mut call = GuestSyncWaitCall::default();
        match GuestSyncSvcAbi::decode_wait_call(context, memory, &mut call) {
            GuestSyncDecodeError::None => {}
            GuestSyncDecodeError::OutOfRange => return Err(GuestSyncSvcResult::OutOfRange),
            GuestSyncDecodeError::InvalidPointer => return Err(GuestSyncSvcResult::InvalidPointer),
        }
        if process.thread(context.thread_id)
            .is_none_or(|thread| thread.state != GuestThreadState::Ready)
            || self.pending_waits.iter().any(|wait| wait.thread_id == context.thread_id)
        {
            return Err(GuestSyncSvcResult::InvalidState);
        }

        let count = call.handle_count as usize;
        let mut targets = [GuestWaitTarget::Empty; GUEST_SYNC_MAX_WAIT_HANDLES];
        for index in 0..count {
            targets[index] = self.resolve_wait_target(process, call.handles[index])?;
        }

        // Resolve every handle before testing signal state, matching the native
        // ABI path: an invalid later handle cannot be hidden by an earlier
        // already-signaled object.
        for index in 0..count {
            if self.wait_target_is_signaled(process, targets[index]) {

                if !Self::write_wait_index(process, call.output_index_address, index as i32) {
                    return Err(GuestSyncSvcResult::InvalidPointer);
                }
                return Ok(WaitSvcOutcome::Completed(GuestSyncSvcResult::Success));
            }
        }

        if call.timeout_ns == 0 {
            if !Self::write_wait_index(process, call.output_index_address, -1) {
                return Err(GuestSyncSvcResult::InvalidPointer);
            }
            return Ok(WaitSvcOutcome::Completed(GuestSyncSvcResult::TimedOut));
        }

        if let Some(position) = self.cancellation_pending.iter()
            .position(|&thread_id| thread_id == context.thread_id)
        {
            self.cancellation_pending.swap_remove(position);
            if !Self::write_wait_index(process, call.output_index_address, -1) {
                return Err(GuestSyncSvcResult::InvalidPointer);
            }
            return Ok(WaitSvcOutcome::Completed(GuestSyncSvcResult::Cancelled));
        }

        if self.next_completion_sequence == 0 {
            return Err(GuestSyncSvcResult::OutOfResource);
        }
        let remaining_sequences =
            (u64::MAX as u128) - (self.next_completion_sequence as u128) + 1;
        if self.pending_waits.len() as u128 >= remaining_sequences {
            return Err(GuestSyncSvcResult::OutOfResource);
        }

        // Reserve one pending record and one future completion slot per
        // accepted wait. Signaling/cancellation/timeout can then publish
        // completions without allocating after a guest thread has blocked.
        if self.pending_waits.len() >= GUEST_HANDLE_TABLE_CAPACITY {
            return Err(GuestSyncSvcResult::LimitReached);
        }
        self.pending_waits.try_reserve(1)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        let completion_reservation = self.pending_waits.len().checked_add(1)
            .ok_or(GuestSyncSvcResult::OutOfResource)?;
        self.completions.try_reserve(completion_reservation)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;

        let deadline_ns = (call.timeout_ns > 0).then(|| {
            self.virtual_time_ns.saturating_add(call.timeout_ns as u64)
        });
        self.pending_waits.push(PendingWait {
            thread_id: context.thread_id,
            output_index_address: call.output_index_address,
            targets,
            object_count: count,
            deadline_ns,
        });
        Ok(WaitSvcOutcome::Blocked)
    }

    fn cancel_synchronization(
        &mut self,
        process: &GuestProcessSession,
        thread_handle: GuestHandle,
    ) -> GuestSyncSvcResult {
        if self.bind_or_validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        let thread_id = match process.resolve_thread_handle(thread_handle) {
            Ok(thread_id) => thread_id,
            Err(_) => return GuestSyncSvcResult::InvalidHandle,
        };
        let Some(thread) = process.thread(thread_id) else {
            return GuestSyncSvcResult::InvalidHandle;
        };
        if matches!(thread.state, GuestThreadState::Exited | GuestThreadState::Faulted) {
            return GuestSyncSvcResult::Success;
        }

        if let Some(position) = self.pending_waits.iter()
            .position(|wait| wait.thread_id == thread_id)
        {
            self.complete_wait_at(position, GuestSyncSvcResult::Cancelled, -1);
            return GuestSyncSvcResult::Success;
        }
        if !self.cancellation_pending.contains(&thread_id) {
            if self.cancellation_pending.len() >= GUEST_HANDLE_TABLE_CAPACITY {
                return GuestSyncSvcResult::LimitReached;
            }
            if self.cancellation_pending.try_reserve(1).is_err() {
                return GuestSyncSvcResult::OutOfResource;
            }
            self.cancellation_pending.push(thread_id);
        }
        GuestSyncSvcResult::Success
    }

    fn complete_wait_at(
        &mut self,
        position: usize,
        result: GuestSyncSvcResult,
        index: i32,
    ) {
        if self.next_completion_sequence == 0 {
            // A pending wait reserves a completion sequence at registration;
            // zero is unreachable unless an internal invariant was violated.
            return;
        }
        let pending = self.pending_waits.remove(position);
        let sequence = self.next_completion_sequence;
        self.next_completion_sequence = sequence.checked_add(1).unwrap_or(0);
        self.completions.push_back(GuestSyncCompletion {
            sequence,
            thread_id: pending.thread_id,
            output_index_address: pending.output_index_address,
            index,
            result: GuestSyncSvcAbi::normalize_wait_result(result),
        });
        self.prune_orphan_signals();
    }

    fn complete_waiters_for_target(
        &mut self,
        target: GuestWaitTarget,
        result: GuestSyncSvcResult,
    ) {
        let mut position = 0;
        while position < self.pending_waits.len() {
            let pending = self.pending_waits[position];
            let first_index = pending.targets[..pending.object_count]
                .iter()
                .position(|&candidate| candidate == target);
            if let Some(index) = first_index {
                self.complete_wait_at(position, result, index as i32);
            } else {
                position += 1;
            }
        }
    }

    fn complete_waiters_for_signal(
        &mut self,
        signal_id: u64,
        result: GuestSyncSvcResult,
    ) {
        self.complete_waiters_for_target(
            GuestWaitTarget::Event { signal_id },
            result,
        );
    }

    fn resolve_wait_target(
        &self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<GuestWaitTarget, GuestSyncSvcResult> {
        match process.handle_object(handle).map_err(Self::map_process_error)? {
            GuestHandleObject::Event { object_id } => {
                let endpoint = self.endpoints.iter()
                    .find(|endpoint| endpoint.object_id == object_id)
                    .ok_or(GuestSyncSvcResult::InvalidHandle)?;
                if self.signal_index(endpoint.signal_id).is_none() {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
                Ok(GuestWaitTarget::Event { signal_id: endpoint.signal_id })
            }
            GuestHandleObject::Thread { thread_id, thread_incarnation } => {
                let record = process.thread(thread_id)
                    .filter(|record| record.incarnation == thread_incarnation)
                    .ok_or(GuestSyncSvcResult::InvalidHandle)?;
                let _ = record;
                Ok(GuestWaitTarget::Thread {
                    thread_id,
                    incarnation: thread_incarnation,
                })
            }
            GuestHandleObject::ThreadWait {
                process_id, process_generation, thread_id, thread_incarnation,
            } => {
                let identity = (process_id, process_generation, thread_id, thread_incarnation);
                if self.thread_wait_object_index(identity).is_none() {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
                Ok(GuestWaitTarget::ThreadWait {
                    process_id, process_generation, thread_id, thread_incarnation,
                })
            }
            GuestHandleObject::Process { process_id, process_generation } => {
                if self.process_wait_object_index(process_id, process_generation).is_none() {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
                Ok(GuestWaitTarget::Process {
                    process_id,
                    process_generation,
                })
            }
            GuestHandleObject::Session { .. }
            | GuestHandleObject::SharedMemory { .. }
            | GuestHandleObject::TransferMemory { .. }
            | GuestHandleObject::ServicePort { .. } => Err(GuestSyncSvcResult::InvalidHandle),
        }
    }

    fn wait_target_is_signaled(
        &self,
        process: &GuestProcessSession,
        target: GuestWaitTarget,
    ) -> bool {
        match target {
            GuestWaitTarget::Empty => false,
            GuestWaitTarget::Event { signal_id } => self.signal_index(signal_id)
                .is_some_and(|index| self.signals[index].signaled.load(Ordering::Acquire)),
            GuestWaitTarget::Thread { thread_id, incarnation } => {
                process.thread(thread_id).is_none_or(|record| {
                    record.incarnation != incarnation
                        || matches!(
                            record.state,
                            GuestThreadState::Exited | GuestThreadState::Faulted
                        )
                })
            }
            GuestWaitTarget::ThreadWait {
                process_id, process_generation, thread_id, thread_incarnation,
            } => self.thread_wait_object_index((
                process_id, process_generation, thread_id, thread_incarnation,
            )).is_some_and(|index| {
                self.thread_wait_objects[index].state.exited.load(Ordering::Acquire)
            }),
            GuestWaitTarget::Process { process_id, process_generation } => {
                self.process_wait_object_index(process_id, process_generation)
                    .is_some_and(|index| {
                        let state = &self.process_wait_objects[index].state;
                        state.exited.load(Ordering::Acquire)
                            || state.state_change_signaled.load(Ordering::Acquire)
                    })
            }
        }
    }

    /// Notify waiters after the process scheduler commits a thread's terminal
    /// state. The captured incarnation prevents a recycled thread ID from
    /// satisfying a wait registered on the previous thread object.
    pub fn notify_thread_terminal(
        &mut self,
        process: &GuestProcessSession,
        thread_id: u64,
    ) {
        let Some(record) = process.thread(thread_id) else {
            return;
        };
        if !matches!(record.state, GuestThreadState::Exited | GuestThreadState::Faulted) {
            return;
        }
        let incarnation = record.incarnation;
        publish_shared_thread_terminal((
            process.address_space_owner_process_id(),
            process.process_object_generation(),
            thread_id,
            incarnation,
        ));

        // A terminal thread can no longer consume a pending wait result.
        // Drop its own pending registration, any completion already queued for
        // it, and a cancellation token before publishing completions to other
        // waiters observing this thread. This prevents dead wait owners from
        // retaining completion reservations or event references indefinitely.
        self.pending_waits.retain(|wait| wait.thread_id != thread_id);
        self.completions.retain(|completion| completion.thread_id != thread_id);
        self.cancellation_pending.retain(|&id| id != thread_id);
        self.prune_orphan_signals();
        self.prune_orphan_process_wait_objects(process);

        self.complete_waiters_for_target(
            GuestWaitTarget::Thread {
                thread_id,
                incarnation,
            },
            GuestSyncSvcResult::Success,
        );
    }

    /// Complete every waiter on any thread that has already reached a terminal
    /// state. Intended for process-stop/fault cleanup boundaries.
    pub fn notify_terminal_threads(&mut self, process: &GuestProcessSession) {
        for thread_id in process.thread_ids() {
            self.notify_thread_terminal(process, thread_id);
        }
    }

    fn prune_orphan_signals(&mut self) {
        let mut index = 0;
        while index < self.signals.len() {
            let signal_id = self.signals[index].signal_id;
            let has_endpoint = self.endpoints.iter()
                .any(|endpoint| endpoint.signal_id == signal_id);
            let has_wait = self.pending_waits.iter().any(|wait| {
                wait.targets[..wait.object_count].contains(
                    &GuestWaitTarget::Event { signal_id }
                )
            });
            if !has_endpoint && !has_wait {
                self.signals.remove(index);
            } else {
                index += 1;
            }
        }
    }

    /// Advance deterministic guest virtual time. Positive-timeout waits are
    /// completed and queued in insertion order; the scheduler delivers them
    /// at its next sync-aware turn.
    /// Observe event signals shared through cross-process HIPC handles.
    /// The process scheduler calls this at each turn so a signal sent by a
    /// different process wakes a blocked waiter without a local SVC callback.
    pub(crate) fn poll_signaled_event_waiters(&mut self, process: &GuestProcessSession) {
        let mut position = 0usize;
        while position < self.pending_waits.len() {
            let pending = self.pending_waits[position];
            let ready_index = pending.targets[..pending.object_count]
                .iter()
                .position(|target| {
                    matches!(target, GuestWaitTarget::Event { .. })
                        && self.wait_target_is_signaled(process, *target)
                });
            if let Some(index) = ready_index {
                self.complete_wait_at(position, GuestSyncSvcResult::Success, index as i32);
            } else {
                position += 1;
            }
        }
    }

    pub fn advance_time(&mut self, nanoseconds: u64) {
        self.virtual_time_ns = self.virtual_time_ns.saturating_add(nanoseconds);
        let mut position = 0;
        while position < self.pending_waits.len() {
            let expired = self.pending_waits[position]
                .deadline_ns.is_some_and(|deadline| deadline <= self.virtual_time_ns);
            if expired {
                self.complete_wait_at(position, GuestSyncSvcResult::TimedOut, -1);
            } else {
                position += 1;
            }
        }
    }

    pub fn peek_completion(&self) -> Option<GuestSyncCompletion> {
        self.completions.front().copied()
    }

    pub fn acknowledge_completion(&mut self, sequence: u64) -> bool {
        if self.completions.front().is_none_or(|completion| completion.sequence != sequence) {
            return false;
        }
        self.completions.pop_front();
        true
    }

    pub fn pending_wait_count(&self) -> usize {
        self.pending_waits.len()
    }

    pub fn queued_completion_count(&self) -> usize {
        self.completions.len()
    }

    pub fn endpoint_count(&self) -> usize {
        self.endpoints.len()
    }

    pub fn signal_count(&self) -> usize {
        self.signals.len()
    }

    /// Clear runtime-owned metadata on process teardown. IDs remain monotonic
    /// for the runtime lifetime so stale endpoint identities are never reused.
    pub fn reset(&mut self) {
        self.owner = None;
        self.endpoints.clear();
        self.signals.clear();
        self.process_wait_objects.clear();
        self.pending_waits.clear();
        self.completions.clear();
        self.cancellation_pending.clear();
        self.virtual_time_ns = 0;
    }

    pub fn abi_self_check() -> bool {
        GUEST_HANDLE_TABLE_CAPACITY == 1024
            && GUEST_SYNC_MAX_WAIT_HANDLES == 64
            && GuestSyncSvcResult::Success as u32 == 0
            && GuestSyncSvcResult::InvalidHandle as u32 == 0xE401
            && GuestSyncSvcResult::InvalidState as u32 == 0xFA01
            && core::mem::size_of::<GuestHandle>() == core::mem::size_of::<u32>()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitSvcOutcome {
    Completed(GuestSyncSvcResult),
    Blocked,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

    fn ready_process_with_owner_id(process_id: u64) -> GuestProcessSession {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(process_id).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process
    }

    fn ready_process() -> GuestProcessSession {
        ready_process_with_owner_id(0x44)
    }

    fn ready_process_with_thread() -> GuestProcessSession {
        let mut process = ready_process();
        process.add_thread(
            1,
            crate::a64_cpu::A64State::default(),
            GuestThreadState::Ready,
            20,
            0,
        ).unwrap();
        process
    }

    fn wait_context(thread_id: u64, timeout_ns: i64) -> GuestSvcContext {
        GuestSvcContext {
            thread_id,
            x: [
                0x1020,
                0x1080,
                1,
                timeout_ns as u64,
                0,
                0,
                0,
                0,
            ],
            ..GuestSvcContext::default()
        }
    }

    fn write_wait_handle(process: &mut GuestProcessSession, handle: u32) {
        process.address_space_mut().unwrap()
            .write(0x1080, &handle.to_le_bytes()).unwrap();
    }

    #[test]
    fn event_pair_endpoints_share_signal_but_enforce_distinct_rights() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        assert_ne!(write, read);
        assert_eq!(process.handle_count(), 2);
        assert_eq!(runtime.endpoint_count(), 2);
        assert_eq!(runtime.signal_count(), 1);
        assert!(!runtime.is_signaled(&process, read).unwrap());

        assert_eq!(runtime.signal_event(&process, read), GuestSyncSvcResult::InvalidHandle);
        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::Success);
        assert!(runtime.is_signaled(&process, read).unwrap());
        assert_eq!(runtime.reset_signal(&process, write), GuestSyncSvcResult::InvalidHandle);
        assert_eq!(runtime.reset_signal(&process, read), GuestSyncSvcResult::Success);
        assert!(!runtime.is_signaled(&process, write).unwrap());

        // ClearEvent is allowed through either endpoint and is idempotent.
        assert_eq!(runtime.clear_event(&process, read), GuestSyncSvcResult::Success);
        assert_eq!(runtime.clear_event(&process, read), GuestSyncSvcResult::Success);
    }

    #[test]
    fn duplicated_endpoint_keeps_rights_and_last_alias_controls_lifetime() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, true).unwrap();
        let write_alias = runtime.duplicate_handle(&mut process, write).unwrap();
        assert_eq!(runtime.endpoint_count(), 2);
        assert_eq!(runtime.signal_event(&process, write_alias), GuestSyncSvcResult::Success);

        assert_eq!(runtime.close_handle(&mut process, write), GuestSyncSvcResult::Success);
        assert_eq!(runtime.endpoint_count(), 2);
        assert_eq!(runtime.signal_event(&process, write_alias), GuestSyncSvcResult::Success);
        assert_eq!(runtime.close_handle(&mut process, write_alias), GuestSyncSvcResult::Success);
        assert_eq!(runtime.endpoint_count(), 1);
        assert_eq!(runtime.signal_count(), 1);
        assert_eq!(runtime.is_signaled(&process, read), Ok(true));

        assert_eq!(runtime.close_handle(&mut process, read), GuestSyncSvcResult::Success);
        assert_eq!(runtime.endpoint_count(), 0);
        assert_eq!(runtime.signal_count(), 0);
        assert_eq!(process.handle_count(), 0);
    }

    #[test]
    fn event_runtime_rejects_wrong_object_types_and_cross_process_reuse() {
        let mut process = ready_process();
        let mut other_process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let (write, _) = runtime.create_event_pair(&mut process, false).unwrap();
        let process_handle = process.register_process_handle().unwrap();
        assert_eq!(
            runtime.signal_event(&process, process_handle),
            GuestSyncSvcResult::InvalidHandle,
        );
        assert_eq!(
            runtime.signal_event(&other_process, write),
            GuestSyncSvcResult::InvalidState,
        );
        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::Success);
        runtime.reset();
        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::InvalidState);
        other_process.reset();
    }

    #[test]
    fn event_object_ids_are_monotonic_and_exhaustion_is_reported() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        runtime.next_object_id = u64::MAX;
        assert_eq!(
            runtime.create_event_pair(&mut process, false),
            Err(GuestSyncSvcResult::OutOfResource),
        );
        assert_eq!(process.handle_count(), 0);
        assert_eq!(runtime.endpoint_count(), 0);
        assert_eq!(runtime.signal_count(), 0);
    }

    #[test]
    fn create_event_svc_rejects_invalid_output_pair_before_allocating_handles() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let mut context = GuestSvcContext {
            x: [0x1000, 0x9000, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };

        let result = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::CreateEvent as u32,
            &mut context,
        ).unwrap();
        assert_eq!(result.disposition, GuestSvcDisposition::Handled);
        assert_eq!(context.x[0], GuestSyncSvcResult::InvalidPointer as u32 as u64);
        assert_eq!(process.handle_count(), 0);
        assert_eq!(runtime.endpoint_count(), 0);
        assert_eq!(runtime.signal_count(), 0);
    }

    #[test]
    fn transferred_event_handles_share_signal_state_across_process_runtimes() {
        let mut sender = ready_process_with_thread();
        let mut receiver = ready_process_with_thread();
        let mut sender_sync = GuestSyncRuntime::new();
        let mut receiver_sync = GuestSyncRuntime::new();
        let (write, read) = sender_sync.create_event_pair(&mut sender, false).unwrap();

        let transfer = sender_sync.export_event_handle(&sender, read).unwrap();
        let transferred_object_id = transfer.object_id;
        let imported = receiver_sync.import_event_handles(
            &mut receiver,
            &[transfer],
        ).unwrap();
        let imported_read = imported[0];
        assert_eq!(
            receiver.handle_object(imported_read).unwrap(),
            GuestHandleObject::Event { object_id: transferred_object_id },
        );

        let (other_write, _) = receiver_sync.create_event_pair(&mut receiver, false).unwrap();
        assert_ne!(
            receiver.handle_object(other_write).unwrap(),
            GuestHandleObject::Event { object_id: transferred_object_id },
            "event IDs must not collide across independent process runtimes",
        );

        write_wait_handle(&mut receiver, imported_read);
        let mut wait = wait_context(1, -1);
        let blocked = receiver_sync.dispatch_event_svc(
            &mut receiver,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(receiver_sync.pending_wait_count(), 1);

        assert_eq!(
            sender_sync.signal_event(&sender, write),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(
            receiver_sync.is_signaled(&receiver, imported_read),
            Ok(true),
        );
        receiver_sync.poll_signaled_event_waiters(&receiver);
        assert_eq!(receiver_sync.pending_wait_count(), 0);
        let completion = receiver_sync.peek_completion().unwrap();
        assert_eq!(completion.result, GuestSyncSvcResult::Success);
        assert_eq!(completion.index, 0);
    }

    #[test]
    fn wait_synchronization_returns_immediately_for_signaled_event() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, true).unwrap();
        write_wait_handle(&mut process, read);
        let mut context = wait_context(1, -1);

        let result = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut context,
        ).unwrap();
        assert_eq!(result.disposition, GuestSvcDisposition::Handled);
        assert_eq!(context.x[0], GuestSyncSvcResult::Success as u32 as u64);
        assert_eq!(runtime.pending_wait_count(), 0);
        let mut bytes = [0u8; 4];
        process.address_space().unwrap().read(0x1020, &mut bytes).unwrap();
        assert_eq!(i32::from_le_bytes(bytes), 0);
        assert!(runtime.is_signaled(&process, write).unwrap());
    }

    #[test]
    fn multi_object_wait_preserves_first_signaled_index_and_validates_all_handles() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (first_write, first_read) = runtime.create_event_pair(&mut process, true).unwrap();
        let (second_write, second_read) = runtime.create_event_pair(&mut process, true).unwrap();
        process.address_space_mut().unwrap()
            .write(0x1080, &first_read.to_le_bytes()).unwrap();
        process.address_space_mut().unwrap()
            .write(0x1084, &second_read.to_le_bytes()).unwrap();

        let mut wait = GuestSvcContext {
            thread_id: 1,
            x: [0x1020, 0x1080, 2, (-1i64) as u64, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let completed = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(completed.disposition, GuestSvcDisposition::Handled);
        assert_eq!(wait.x[0], GuestSyncSvcResult::Success as u32 as u64);
        let mut index = [0u8; 4];
        process.address_space().unwrap().read(0x1020, &mut index).unwrap();
        assert_eq!(i32::from_le_bytes(index), 0);
        assert!(runtime.is_signaled(&process, first_write).unwrap());
        assert!(runtime.is_signaled(&process, second_write).unwrap());

        // Resolve every handle before signal-state checks, so an invalid later
        // handle cannot be hidden by an already-signaled earlier object.
        process.address_space_mut().unwrap()
            .write(0x1084, &0xFFFF_FFFEu32.to_le_bytes()).unwrap();
        let mut invalid_later = GuestSvcContext {
            thread_id: 1,
            x: [0x1020, 0x1080, 2, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let rejected = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut invalid_later,
        ).unwrap();
        assert_eq!(rejected.disposition, GuestSvcDisposition::Handled);
        assert_eq!(invalid_later.x[0], GuestSyncSvcResult::InvalidHandle as u32 as u64);
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 0);
    }

    #[test]
    fn multi_object_wait_completes_with_index_of_later_signaled_object() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (first_write, first_read) = runtime.create_event_pair(&mut process, false).unwrap();
        let (second_write, second_read) = runtime.create_event_pair(&mut process, false).unwrap();
        process.address_space_mut().unwrap()
            .write(0x1080, &first_read.to_le_bytes()).unwrap();
        process.address_space_mut().unwrap()
            .write(0x1084, &second_read.to_le_bytes()).unwrap();

        let mut wait = GuestSvcContext {
            thread_id: 1,
            x: [0x1020, 0x1080, 2, (-1i64) as u64, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(runtime.pending_wait_count(), 1);

        assert_eq!(runtime.signal_event(&process, second_write), GuestSyncSvcResult::Success);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.thread_id, 1);
        assert_eq!(completion.index, 1);
        assert_eq!(completion.result, GuestSyncSvcResult::Success);
        assert!(runtime.acknowledge_completion(completion.sequence));
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 0);
        assert!(!runtime.is_signaled(&process, first_read).unwrap());
        assert!(runtime.is_signaled(&process, second_read).unwrap());
        assert_eq!(runtime.signal_event(&process, first_write), GuestSyncSvcResult::Success);
    }

    #[test]
    fn duplicate_wait_handles_register_one_logical_completion() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        let alias = runtime.duplicate_handle(&mut process, read).unwrap();
        process.address_space_mut().unwrap()
            .write(0x1080, &read.to_le_bytes()).unwrap();
        process.address_space_mut().unwrap()
            .write(0x1084, &alias.to_le_bytes()).unwrap();

        let mut wait = GuestSvcContext {
            thread_id: 1,
            x: [0x1020, 0x1080, 2, (-1i64) as u64, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(runtime.pending_wait_count(), 1);

        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::Success);
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 1);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.thread_id, 1);
        assert_eq!(completion.index, 0);
        assert_eq!(completion.result, GuestSyncSvcResult::Success);
        assert!(runtime.acknowledge_completion(completion.sequence));
        assert_eq!(runtime.queued_completion_count(), 0);
    }

    #[test]
    fn wait_synchronization_registers_then_signal_queues_completion_fifo() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        let write_alias = runtime.duplicate_handle(&mut process, write).unwrap();
        write_wait_handle(&mut process, read);
        let mut context = wait_context(1, -1);

        let result = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut context,
        ).unwrap();
        assert_eq!(result.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(runtime.pending_wait_count(), 1);
        assert_eq!(runtime.queued_completion_count(), 0);

        // A pending wait retains the signal object even after both original
        // endpoints are closed; the duplicated writable alias can still signal.
        assert_eq!(runtime.close_handle(&mut process, write), GuestSyncSvcResult::Success);
        assert_eq!(runtime.close_handle(&mut process, read), GuestSyncSvcResult::Success);
        assert_eq!(runtime.endpoint_count(), 1);
        assert_eq!(runtime.signal_count(), 1);
        assert_eq!(
            runtime.signal_event(&process, write_alias),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 1);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.thread_id, 1);
        assert_eq!(completion.output_index_address, 0x1020);
        assert_eq!(completion.index, 0);
        assert_eq!(completion.result, GuestSyncSvcResult::Success);
        assert!(runtime.acknowledge_completion(completion.sequence));
        assert_eq!(runtime.queued_completion_count(), 0);
        assert_eq!(
            runtime.close_handle(&mut process, write_alias),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(runtime.endpoint_count(), 0);
        assert_eq!(runtime.signal_count(), 0);
    }

    #[test]
    fn zero_timeout_and_advance_time_report_timed_out_with_index_minus_one() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (_write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        write_wait_handle(&mut process, read);

        let mut zero_timeout = wait_context(1, 0);
        let immediate = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut zero_timeout,
        ).unwrap();
        assert_eq!(immediate.disposition, GuestSvcDisposition::Handled);
        assert_eq!(zero_timeout.x[0], GuestSyncSvcResult::TimedOut as u32 as u64);
        let mut index_bytes = [0u8; 4];
        process.address_space().unwrap().read(0x1020, &mut index_bytes).unwrap();
        assert_eq!(i32::from_le_bytes(index_bytes), -1);

        let mut timed_wait = wait_context(1, 5);
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut timed_wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        runtime.advance_time(4);
        assert_eq!(runtime.queued_completion_count(), 0);
        runtime.advance_time(1);
        assert_eq!(runtime.pending_wait_count(), 0);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.result, GuestSyncSvcResult::TimedOut);
        assert_eq!(completion.index, -1);
    }

    #[test]
    fn signal_before_deadline_wins_and_later_time_advance_does_not_duplicate() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        write_wait_handle(&mut process, read);

        let mut wait = wait_context(1, 5);
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);

        runtime.advance_time(4);
        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::Success);
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 1);
        runtime.advance_time(1);

        assert_eq!(runtime.queued_completion_count(), 1);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.result, GuestSyncSvcResult::Success);
        assert_eq!(completion.index, 0);
    }

    #[test]
    fn timeout_at_deadline_wins_and_later_signal_does_not_duplicate() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        write_wait_handle(&mut process, read);

        let mut wait = wait_context(1, 5);
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);

        runtime.advance_time(5);
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 1);
        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::Success);
        assert_eq!(runtime.queued_completion_count(), 1);

        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.result, GuestSyncSvcResult::TimedOut);
        assert_eq!(completion.index, -1);
    }

    #[test]
    fn cancel_synchronization_completes_a_pending_thread_wait() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (_write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        let thread_handle = process.register_thread_handle(1).unwrap();
        write_wait_handle(&mut process, read);
        let mut wait = wait_context(1, -1);
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);

        let mut cancel = GuestSvcContext {
            x: [u64::from(thread_handle), 0, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let cancelled = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::CancelSynchronization as u32,
            &mut cancel,
        ).unwrap();
        assert_eq!(cancelled.disposition, GuestSvcDisposition::Handled);
        assert_eq!(cancel.x[0], GuestSyncSvcResult::Success as u32 as u64);
        assert_eq!(runtime.pending_wait_count(), 0);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.thread_id, 1);
        assert_eq!(completion.result, GuestSyncSvcResult::Cancelled);
        assert_eq!(completion.index, -1);
    }

    #[test]
    fn cancellation_before_deadline_wins_and_later_timeout_does_not_duplicate() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (_write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        let thread_handle = process.register_thread_handle(1).unwrap();
        write_wait_handle(&mut process, read);

        let mut wait = wait_context(1, 5);
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);

        let mut cancel = GuestSvcContext {
            x: [u64::from(thread_handle), 0, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let cancelled = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::CancelSynchronization as u32,
            &mut cancel,
        ).unwrap();
        assert_eq!(cancelled.disposition, GuestSvcDisposition::Handled);
        assert_eq!(cancel.x[0], GuestSyncSvcResult::Success as u32 as u64);
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 1);

        runtime.advance_time(5);
        assert_eq!(runtime.queued_completion_count(), 1);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.result, GuestSyncSvcResult::Cancelled);
        assert_eq!(completion.index, -1);
    }

    #[test]
    fn cancellation_after_timeout_is_deferred_to_the_next_wait() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (_write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        let thread_handle = process.register_thread_handle(1).unwrap();
        write_wait_handle(&mut process, read);

        let mut first_wait = wait_context(1, 5);
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut first_wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        runtime.advance_time(5);
        let timed_out = runtime.peek_completion().unwrap();
        assert_eq!(timed_out.result, GuestSyncSvcResult::TimedOut);
        assert!(runtime.acknowledge_completion(timed_out.sequence));

        let mut cancel = GuestSvcContext {
            x: [u64::from(thread_handle), 0, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let cancelled = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::CancelSynchronization as u32,
            &mut cancel,
        ).unwrap();
        assert_eq!(cancelled.disposition, GuestSvcDisposition::Handled);
        assert_eq!(cancel.x[0], GuestSyncSvcResult::Success as u32 as u64);

        let mut second_wait = wait_context(1, -1);
        let completed = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut second_wait,
        ).unwrap();
        assert_eq!(completed.disposition, GuestSvcDisposition::Handled);
        assert_eq!(second_wait.x[0], GuestSyncSvcResult::Cancelled as u32 as u64);
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 0);
        let mut index_bytes = [0u8; 4];
        process.address_space().unwrap().read(0x1020, &mut index_bytes).unwrap();
        assert_eq!(i32::from_le_bytes(index_bytes), -1);
    }

    #[test]
    fn wait_synchronization_blocks_on_live_thread_and_terminal_notification_completes_it() {
        let mut process = ready_process_with_thread();
        process.add_thread(
            2,
            crate::a64_cpu::A64State::default(),
            GuestThreadState::Ready,
            20,
            0,
        ).unwrap();
        let target_handle = process.register_thread_handle(2).unwrap();
        write_wait_handle(&mut process, target_handle);

        let mut runtime = GuestSyncRuntime::new();
        let mut wait = wait_context(1, -1);
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(runtime.pending_wait_count(), 1);
        assert_eq!(runtime.queued_completion_count(), 0);

        process.terminate_thread(2).unwrap();
        runtime.notify_thread_terminal(&process, 2);
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 1);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.thread_id, 1);
        assert_eq!(completion.index, 0);
        assert_eq!(completion.result, GuestSyncSvcResult::Success);
        assert!(runtime.acknowledge_completion(completion.sequence));
    }

    #[test]
    fn wait_synchronization_completes_immediately_for_already_exited_thread() {
        let mut process = ready_process_with_thread();
        process.add_thread(
            2,
            crate::a64_cpu::A64State::default(),
            GuestThreadState::Ready,
            20,
            0,
        ).unwrap();
        process.terminate_thread(2).unwrap();
        let target_handle = process.register_thread_handle(2).unwrap();
        write_wait_handle(&mut process, target_handle);

        let mut runtime = GuestSyncRuntime::new();
        let mut wait = wait_context(1, -1);
        let completed = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(completed.disposition, GuestSvcDisposition::Handled);
        assert_eq!(wait.x[0], GuestSyncSvcResult::Success as u32 as u64);
        assert_eq!(runtime.pending_wait_count(), 0);
        let mut index_bytes = [0u8; 4];
        process.address_space().unwrap().read(0x1020, &mut index_bytes).unwrap();
        assert_eq!(i32::from_le_bytes(index_bytes), 0);
    }

    #[test]
    fn terminal_wait_owner_discards_its_pending_registration() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (_write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        write_wait_handle(&mut process, read);

        let mut wait = wait_context(1, -1);
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(runtime.pending_wait_count(), 1);

        process.terminate_thread(1).unwrap();
        runtime.notify_thread_terminal(&process, 1);
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 0);
        assert!(runtime.pending_waits.is_empty());
        assert!(runtime.cancellation_pending.is_empty());
    }

    #[test]
    fn terminal_wait_owner_discards_an_already_queued_completion() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        write_wait_handle(&mut process, read);

        let mut wait = wait_context(1, -1);
        let blocked = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::Success);
        assert_eq!(runtime.pending_wait_count(), 0);
        assert_eq!(runtime.queued_completion_count(), 1);

        process.terminate_thread(1).unwrap();
        runtime.notify_thread_terminal(&process, 1);
        assert_eq!(runtime.queued_completion_count(), 0);
        assert!(runtime.completions.is_empty());
    }

    #[test]
    fn terminal_thread_discards_a_deferred_cancellation_token() {
        let mut process = ready_process_with_thread();
        let mut runtime = GuestSyncRuntime::new();
        let handle = process.register_thread_handle(1).unwrap();
        let result = runtime.cancel_synchronization(&process, handle);
        assert_eq!(result, GuestSyncSvcResult::Success);
        assert_eq!(runtime.cancellation_pending, vec![1]);

        process.terminate_thread(1).unwrap();
        runtime.notify_thread_terminal(&process, 1);
        assert!(runtime.cancellation_pending.is_empty());
        assert_eq!(runtime.pending_wait_count(), 0);
    }

    #[test]
    fn wait_synchronization_blocks_on_external_process_and_notification_wakes_it() {
        let mut waiter = ready_process_with_thread();
        let mut target = ready_process_with_owner_id(0x45);
        let mut runtime = GuestSyncRuntime::new();
        let process_handle = runtime.register_process_wait_handle(&mut waiter, &target).unwrap();
        write_wait_handle(&mut waiter, process_handle);

        let mut wait = wait_context(1, -1);
        let blocked = runtime.dispatch_event_svc(
            &mut waiter,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(runtime.pending_wait_count(), 1);

        target.request_stop().unwrap();
        assert!(runtime.notify_process_terminal(&waiter, &target));
        assert_eq!(runtime.pending_wait_count(), 0);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.thread_id, 1);
        assert_eq!(completion.index, 0);
        assert_eq!(completion.result, GuestSyncSvcResult::Success);
        assert!(runtime.acknowledge_completion(completion.sequence));
    }

    #[test]
    fn process_start_publishes_resettable_state_change_and_exit_is_terminal() {
        let mut waiter = ready_process_with_thread();
        let mut target = ready_process_with_owner_id(0x45);
        target.add_thread(
            2,
            crate::a64_cpu::A64State::default(),
            GuestThreadState::Ready,
            20,
            0,
        ).unwrap();

        let mut runtime = GuestSyncRuntime::new();
        let handle = runtime.register_process_wait_handle(&mut waiter, &target).unwrap();
        assert_eq!(runtime.is_signaled(&waiter, handle), Ok(false));
        write_wait_handle(&mut waiter, handle);

        let mut wait = wait_context(1, -1);
        let blocked = runtime.dispatch_event_svc(
            &mut waiter,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(runtime.pending_wait_count(), 1);

        // The first guest thread start publishes the process state-change
        // notification; waiters are completed through the same FIFO queue.
        target.start_thread(2).unwrap();
        assert!(target.has_started());
        assert!(runtime.notify_process_started(&waiter, &target));
        assert_eq!(runtime.pending_wait_count(), 0);
        let completion = runtime.peek_completion().unwrap();
        assert_eq!(completion.thread_id, 1);
        assert_eq!(completion.index, 0);
        assert_eq!(completion.result, GuestSyncSvcResult::Success);
        assert!(runtime.acknowledge_completion(completion.sequence));
        assert_eq!(runtime.is_signaled(&waiter, handle), Ok(true));

        // Process start is a resettable state-change notification while the
        // process is live.
        assert_eq!(runtime.reset_signal(&waiter, handle), GuestSyncSvcResult::Success);
        assert_eq!(runtime.is_signaled(&waiter, handle), Ok(false));
        assert_eq!(runtime.reset_signal(&waiter, handle), GuestSyncSvcResult::InvalidState);

        // Once the started process exits, the object becomes permanently
        // signaled; ResetSignal cannot clear terminal exit state.
        target.block_thread(2).unwrap();
        assert_eq!(target.state(), GuestProcessState::Ready);
        target.request_stop().unwrap();
        assert!(runtime.notify_process_terminal(&waiter, &target));
        assert_eq!(runtime.is_signaled(&waiter, handle), Ok(true));
        assert_eq!(runtime.reset_signal(&waiter, handle), GuestSyncSvcResult::InvalidState);
    }

    #[test]
    fn process_handle_imported_after_start_is_initially_signaled_and_resettable() {
        let mut waiter = ready_process_with_thread();
        let mut target = ready_process_with_owner_id(0x45);
        target.add_thread(
            3,
            crate::a64_cpu::A64State::default(),
            GuestThreadState::Ready,
            20,
            0,
        ).unwrap();
        target.start_thread(3).unwrap();
        assert!(target.has_started());

        let mut runtime = GuestSyncRuntime::new();
        let handle = runtime.register_process_wait_handle(&mut waiter, &target).unwrap();
        assert_eq!(runtime.is_signaled(&waiter, handle), Ok(true));
        write_wait_handle(&mut waiter, handle);
        let mut wait = wait_context(1, -1);
        let completed = runtime.dispatch_event_svc(
            &mut waiter,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(completed.disposition, GuestSvcDisposition::Handled);
        assert_eq!(wait.x[0], GuestSyncSvcResult::Success as u32 as u64);
        assert_eq!(runtime.pending_wait_count(), 0);

        assert_eq!(runtime.reset_signal(&waiter, handle), GuestSyncSvcResult::Success);
        assert_eq!(runtime.is_signaled(&waiter, handle), Ok(false));
    }

    #[test]
    fn process_wait_handles_transfer_across_processes_with_shared_lifecycle_identity() {
        let mut sender = ready_process_with_thread();
        let mut receiver = ready_process_with_owner_id(0x46);
        let mut target = ready_process_with_owner_id(0x45);
        target.add_thread(
            2,
            crate::a64_cpu::A64State::default(),
            GuestThreadState::Ready,
            20,
            0,
        ).unwrap();

        let mut sender_runtime = GuestSyncRuntime::new();
        let sender_handle = sender_runtime
            .register_process_wait_handle(&mut sender, &target)
            .unwrap();
        let transfer = sender_runtime
            .export_process_wait_handle(&sender, sender_handle)
            .unwrap();

        // An independent process runtime registering the same target
        // incarnation must resolve the identical shared kernel wait state.
        let mut independent_waiter = ready_process_with_owner_id(0x47);
        let mut independent_runtime = GuestSyncRuntime::new();
        let independent_handle = independent_runtime
            .register_process_wait_handle(&mut independent_waiter, &target)
            .unwrap();
        let independent_transfer = independent_runtime
            .export_process_wait_handle(&independent_waiter, independent_handle)
            .unwrap();
        assert!(Arc::ptr_eq(&transfer.state, &independent_transfer.state));

        let mut receiver_runtime = GuestSyncRuntime::new();
        let imported = receiver_runtime.import_process_wait_handles(
            &mut receiver,
            &[transfer.clone(), transfer.clone()],
        ).unwrap();
        assert_eq!(imported.len(), 2);
        assert_ne!(imported[0], imported[1]);
        assert_eq!(
            receiver.handle_object(imported[0]),
            Ok(GuestHandleObject::Process {
                process_id: transfer.process_id,
                process_generation: transfer.process_generation,
            }),
        );
        assert_eq!(receiver_runtime.process_wait_targets().count(), 1);
        assert_eq!(receiver_runtime.is_signaled(&receiver, imported[0]), Ok(false));

        // Start publication and ResetSignal are shared by aliases in distinct
        // process-local handle tables.
        target.start_thread(2).unwrap();
        assert!(receiver_runtime.notify_process_started(&receiver, &target));
        assert_eq!(receiver_runtime.is_signaled(&receiver, imported[0]), Ok(true));
        assert_eq!(sender_runtime.is_signaled(&sender, sender_handle), Ok(true));
        assert_eq!(
            sender_runtime.reset_signal(&sender, sender_handle),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(receiver_runtime.is_signaled(&receiver, imported[0]), Ok(false));

        // A later registration through a third runtime must attach to the
        // same already-reset process object instead of re-signaling it.
        let mut late_waiter = ready_process_with_owner_id(0x48);
        let mut late_runtime = GuestSyncRuntime::new();
        let late_handle = late_runtime
            .register_process_wait_handle(&mut late_waiter, &target)
            .unwrap();
        assert_eq!(late_runtime.is_signaled(&late_waiter, late_handle), Ok(false));

        // Moving the source alias does not invalidate the receiver's aliases.
        assert_eq!(
            sender_runtime.close_ipc_handles_batch(&mut sender, &[sender_handle]),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(sender_runtime.process_wait_targets().count(), 0);

        // Terminal notifications are likewise visible to every imported alias.
        target.block_thread(2).unwrap();
        target.request_stop().unwrap();
        assert!(receiver_runtime.notify_process_terminal(&receiver, &target));
        assert_eq!(receiver_runtime.is_signaled(&receiver, imported[0]), Ok(true));
        assert_eq!(
            receiver_runtime.reset_signal(&receiver, imported[0]),
            GuestSyncSvcResult::InvalidState,
        );

        assert_eq!(receiver_runtime.close_handle(&mut receiver, imported[0]), GuestSyncSvcResult::Success);
        assert_eq!(receiver_runtime.close_handle(&mut receiver, imported[1]), GuestSyncSvcResult::Success);
        assert_eq!(receiver_runtime.process_wait_targets().count(), 0);
    }

    #[test]
    fn imported_thread_wait_handle_tracks_remote_process_generation_and_incarnation() {
        let mut waiter = ready_process_with_thread();
        let mut target = ready_process_with_owner_id(0x45);
        target.add_thread(
            1,
            crate::a64_cpu::A64State::default(),
            GuestThreadState::Ready,
            20,
            0,
        ).unwrap();
        // Keep the same numeric thread ID in both processes to prove the
        // imported handle never resolves against the receiver's local thread.
        let mut target_runtime = GuestSyncRuntime::new();
        target_runtime.bind_or_validate_owner(&target).unwrap();
        let remote_handle = target.register_thread_handle(1).unwrap();
        let transfer = target_runtime.export_thread_wait_handle(&target, remote_handle)
            .unwrap();
        let identity = (
            transfer.process_id,
            transfer.process_generation,
            transfer.thread_id,
            transfer.thread_incarnation,
        );
        let mut waiter_runtime = GuestSyncRuntime::new();
        let imported = waiter_runtime.import_thread_wait_handles(
            &mut waiter,
            std::slice::from_ref(&transfer),
        ).unwrap();
        let imported_handle = imported[0];
        assert_eq!(
            waiter.handle_object(imported_handle),
            Ok(GuestHandleObject::ThreadWait {
                process_id: identity.0,
                process_generation: identity.1,
                thread_id: identity.2,
                thread_incarnation: identity.3,
            }),
        );
        assert_eq!(
            waiter_runtime.is_signaled(&waiter, imported_handle),
            Ok(false),
        );
        write_wait_handle(&mut waiter, imported_handle);
        let mut wait = wait_context(1, -1);
        assert_eq!(
            waiter_runtime.dispatch_event_svc(
                &mut waiter,
                HorizonSyncSvcId::WaitSynchronization as u32,
                &mut wait,
            ).unwrap().disposition,
            GuestSvcDisposition::Blocked,
        );

        target.terminate_thread(1).unwrap();
        target_runtime.notify_thread_terminal(&target, 1);
        assert!(waiter_runtime.notify_thread_wait_terminal_identity(&waiter, identity));
        assert_eq!(
            waiter_runtime.is_signaled(&waiter, imported_handle),
            Ok(true),
        );
        assert_eq!(waiter_runtime.queued_completion_count(), 1);
        let completion = waiter_runtime.peek_completion().unwrap();
        assert_eq!(completion.result, GuestSyncSvcResult::Success);
        assert_eq!(completion.index, 0);
        assert!(waiter_runtime.acknowledge_completion(completion.sequence));
        assert_eq!(
            waiter_runtime.close_handle(&mut waiter, imported_handle),
            GuestSyncSvcResult::Success,
        );
        assert!(waiter_runtime.thread_wait_objects.is_empty());
        assert_eq!(
            target.handle_object(remote_handle),
            Ok(GuestHandleObject::Thread {
                thread_id: 1,
                thread_incarnation: identity.3,
            }),
        );
    }

    #[test]
    fn process_wait_handle_registered_after_target_exit_is_immediately_signaled() {
        let mut waiter = ready_process_with_thread();
        let mut target = ready_process_with_owner_id(0x45);
        target.request_stop().unwrap();
        let mut runtime = GuestSyncRuntime::new();
        let handle = runtime.register_process_wait_handle(&mut waiter, &target).unwrap();
        write_wait_handle(&mut waiter, handle);

        let mut wait = wait_context(1, -1);
        let completed = runtime.dispatch_event_svc(
            &mut waiter,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(completed.disposition, GuestSvcDisposition::Handled);
        assert_eq!(wait.x[0], GuestSyncSvcResult::Success as u32 as u64);
        let mut bytes = [0u8; 4];
        waiter.address_space().unwrap().read(0x1020, &mut bytes).unwrap();
        assert_eq!(i32::from_le_bytes(bytes), 0);
        assert_eq!(runtime.pending_wait_count(), 0);
    }

    #[test]
    fn closing_last_process_handle_does_not_drop_object_while_wait_is_pending() {
        let mut waiter = ready_process_with_thread();
        let mut target = ready_process_with_owner_id(0x45);
        let mut runtime = GuestSyncRuntime::new();
        let handle = runtime.register_process_wait_handle(&mut waiter, &target).unwrap();
        write_wait_handle(&mut waiter, handle);

        let mut wait = wait_context(1, -1);
        let blocked = runtime.dispatch_event_svc(
            &mut waiter,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);
        assert_eq!(runtime.close_handle(&mut waiter, handle), GuestSyncSvcResult::Success);
        assert_eq!(runtime.process_wait_objects.len(), 1);

        target.request_stop().unwrap();
        assert!(runtime.notify_process_terminal(&waiter, &target));
        assert_eq!(runtime.queued_completion_count(), 1);
        assert!(runtime.process_wait_objects.is_empty());
    }

    #[test]
    fn process_wait_notifications_are_bound_to_target_generation() {
        let mut waiter = ready_process_with_thread();
        let mut target = ready_process_with_owner_id(0x45);
        let mut runtime = GuestSyncRuntime::new();
        let handle = runtime.register_process_wait_handle(&mut waiter, &target).unwrap();
        write_wait_handle(&mut waiter, handle);
        let mut wait = wait_context(1, -1);
        let blocked = runtime.dispatch_event_svc(
            &mut waiter,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(blocked.disposition, GuestSvcDisposition::Blocked);

        let old_generation = target.process_object_generation();
        target.reset();
        let mut reused_target = ready_process_with_owner_id(0x45);
        assert_ne!(reused_target.process_object_generation(), old_generation);
        reused_target.request_stop().unwrap();
        assert!(!runtime.notify_process_terminal(&waiter, &reused_target));
        assert_eq!(runtime.pending_wait_count(), 1);
        assert_eq!(runtime.queued_completion_count(), 0);
    }

    #[test]
    fn closing_unused_imported_process_handle_reclaims_target_metadata() {
        let mut waiter = ready_process_with_thread();
        let target = ready_process_with_owner_id(0x45);
        let mut runtime = GuestSyncRuntime::new();
        let handle = runtime.register_process_wait_handle(&mut waiter, &target).unwrap();
        assert_eq!(runtime.process_wait_objects.len(), 1);
        let alias = runtime.duplicate_handle(&mut waiter, handle).unwrap();
        assert_eq!(runtime.process_wait_objects.len(), 1);

        assert_eq!(runtime.close_handle(&mut waiter, handle), GuestSyncSvcResult::Success);
        assert_eq!(runtime.process_wait_objects.len(), 1);
        assert_eq!(runtime.close_handle(&mut waiter, alias), GuestSyncSvcResult::Success);
        assert!(runtime.process_wait_objects.is_empty());
    }

    #[test]
    fn unregistered_process_handle_is_not_accepted_as_wait_target() {
        let mut waiter = ready_process_with_thread();
        let target = ready_process_with_owner_id(0x45);
        let handle = waiter.insert_process_handle_identity(
            target.address_space_owner_process_id(),
            target.process_object_generation(),
        ).unwrap();
        write_wait_handle(&mut waiter, handle);
        let mut runtime = GuestSyncRuntime::new();
        let mut wait = wait_context(1, -1);
        let result = runtime.dispatch_event_svc(
            &mut waiter,
            HorizonSyncSvcId::WaitSynchronization as u32,
            &mut wait,
        ).unwrap();
        assert_eq!(result.disposition, GuestSvcDisposition::Handled);
        assert_eq!(wait.x[0], GuestSyncSvcResult::InvalidHandle as u32 as u64);
        assert_eq!(runtime.pending_wait_count(), 0);
    }

    #[test]
    fn batch_close_preflights_all_event_handles_and_reclaims_metadata() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        let write_alias = runtime.duplicate_handle(&mut process, write).unwrap();
        assert_eq!(runtime.endpoint_count(), 2);
        assert_eq!(runtime.signal_count(), 1);
        let before_count = process.handle_count();

        assert_eq!(
            runtime.close_event_handles_batch(&mut process, &[write, 0x7FFF_FFFF]),
            GuestSyncSvcResult::InvalidHandle,
        );
        assert_eq!(process.handle_count(), before_count);
        assert!(process.handle_object(write).is_ok());
        assert_eq!(runtime.endpoint_count(), 2);
        assert_eq!(runtime.signal_count(), 1);

        assert_eq!(
            runtime.close_event_handles_batch(&mut process, &[write, write_alias]),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(process.handle_count(), before_count - 2);
        assert_eq!(runtime.endpoint_count(), 1);
        assert_eq!(runtime.signal_count(), 1);
        assert_eq!(
            runtime.close_event_handles_batch(&mut process, &[read]),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(runtime.endpoint_count(), 0);
        assert_eq!(runtime.signal_count(), 0);
    }

    #[test]
    fn final_endpoint_close_reclaims_shared_signal_once() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        let read_alias = runtime.duplicate_handle(&mut process, read).unwrap();
        assert_eq!(runtime.close_handle(&mut process, read), GuestSyncSvcResult::Success);
        assert_eq!(runtime.signal_count(), 1);
        assert_eq!(runtime.close_handle(&mut process, write), GuestSyncSvcResult::Success);
        assert_eq!(runtime.signal_count(), 1);
        assert_eq!(runtime.close_handle(&mut process, read_alias), GuestSyncSvcResult::Success);
        assert_eq!(runtime.signal_count(), 0);
    }
}
