//! Bounded Horizon SM/HID/NvDrv IPC for an authenticated guest process.
//!
//! Synchronous HIPC/CMIF supports SM service lookup, controller/touch HID,
//! and bounded NvDrv service commands with selected device ioctl families.
//! TIPC and CMIF support SM client registration, lookup, named-service
//! registration/unregistration, and session clone controls. Registered services
//! use a bounded cross-process HIPC queue: ReplyAndReceive can wait on service
//! ports and accepted server sessions, while SendSyncRequest blocks until reply.
//! Per-process NvDrv descriptors are owned by this same IPC runtime and share
//! the same memory/GPU command-state backend as the Rust NativeActivity runtime.
//!
//! Exchange descriptors are decoded and used for NvDrv Ioctl input/output.
//! Bounded C-descriptor pointer buffers stage PointerData requests and replies;
//! explicit receive-static lists and domain input-object references are decoded
//! and validated. Currently implemented service commands still reject object
//! arguments because none of their implemented ABI entries consumes them.
//! NvDrv Ioctl, Ioctl2, and Ioctl3 support their implemented CMIF buffer forms.
//! Async IPC and unsupported NvDrv service/device ioctl families remain
//! unsupported. Transfer-memory SVC 0x51/0x52 aliases use shared Rust-owned pages.

use crate::guest_handles::{allocate_guest_kernel_object_id, GuestHandleObject};
use crate::guest_gpu_memory_map::GuestGpuMemoryMap;
use crate::guest_memory::{GuestMemoryRegionIdentity, GuestMemorySharedRegion, MemoryError, Permissions, PAGE_SIZE};
use crate::maxwell_command_processor::MaxwellCommandProcessorState;
use crate::guest_process::{GuestProcessError, GuestProcessSession, GuestTransferMemoryTransfer};
use crate::guest_sync_abi::GuestSyncSvcResult;
use crate::guest_sync_runtime::{
    GuestEventTransfer, GuestProcessWaitTransfer, GuestThreadWaitTransfer, GuestSyncRuntime,
};
use crate::hid_input::HidInputSnapshot;
use crate::hid_shared_memory::{HidSharedMemory, HidSharedMemoryError, HID_SHARED_MEMORY_SIZE};
use crate::kernel_shared_memory::{KernelSharedMemory, KernelSharedMemoryError, KernelSharedMemoryTransfer};
use crate::horizon_svc::{
    GuestSvcContext, GuestSvcDisposition, GuestSvcResult, HorizonMemorySvcResult,
};
use crate::nvdrv::{
    NvDrvDevice, NvDrvError, NvDrvManager, NvDrvMemoryApi, NvDrvReply, NvResultCode,
    MAX_NVHOST_GPFIFO_INLINE_BYTES,
};
use crate::process_nvdrv_memory::ProcessNvDrvMemoryApi;
use crate::fsp_srv::{
    decode_fsp_path_buffer, encode_directory_entry, FspDirectoryEntry,
    FspReadOnlyBackend, MAX_FSP_READ_BYTES,
    HORIZON_DIRECTORY_ENTRY_SIZE,
};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const SVC_MAP_SHARED_MEMORY: u32 = 0x13;
const SVC_UNMAP_SHARED_MEMORY: u32 = 0x14;
const SVC_CLOSE_HANDLE: u32 = 0x16;
const SVC_CREATE_SHARED_MEMORY: u32 = 0x50;
const SVC_CREATE_TRANSFER_MEMORY: u32 = 0x15;
const SVC_MAP_TRANSFER_MEMORY: u32 = 0x51;
const SVC_UNMAP_TRANSFER_MEMORY: u32 = 0x52;
const CUR_PROCESS_HANDLE: u32 = 0xFFFF_8001;
const SVC_CONNECT_TO_NAMED_PORT: u32 = 0x1F;
const SVC_SEND_SYNC_REQUEST: u32 = 0x21;
const SVC_SEND_SYNC_REQUEST_WITH_USER_BUFFER: u32 = 0x22;
const SVC_ACCEPT_SESSION: u32 = 0x41;
const SVC_REPLY_AND_RECEIVE: u32 = 0x43;
const SVC_REPLY_AND_RECEIVE_WITH_USER_BUFFER: u32 = 0x44;
const MAXIMUM_PENDING_IPC_MESSAGES: usize = 128;
const MAXIMUM_IPC_TRANSFER_BYTES: usize = 256 * 1024;

const HIPC_CMIF_RESPONSE: u16 = 0;
const HIPC_CMIF_CLOSE_SESSION: u16 = 2;
const HIPC_CMIF_REQUEST: u16 = 4;
const HIPC_CMIF_CONTROL: u16 = 5;
const HIPC_CMIF_REQUEST_WITH_CONTEXT: u16 = 6;
const HIPC_CMIF_CONTROL_WITH_CONTEXT: u16 = 7;
const HIPC_TIPC_CLOSE: u16 = 15;
const HIPC_TIPC_COMMAND_BASE: u16 = 16;

const CMIF_SFCI: u32 = 0x4943_4653;
const CMIF_SFCO: u32 = 0x4F43_4653;

const MAXIMUM_SESSIONS: usize = 16;
const MAXIMUM_DOMAIN_OBJECTS: usize = 8;
const MAXIMUM_REGISTERED_SERVICES: usize = 64;
const MAXIMUM_OWNED_SM_SERVICES: usize = 16;
const MAXIMUM_SERVICE_SESSIONS: u32 = 64;
const MAXIMUM_REGISTERED_CONNECTIONS: usize =
    MAXIMUM_REGISTERED_SERVICES * MAXIMUM_SERVICE_SESSIONS as usize;
const MAXIMUM_DOMAIN_INPUT_OBJECTS: usize = MAXIMUM_DOMAIN_OBJECTS + 1;
const CMIF_MAXIMUM_DOMAIN_OBJECT_ALIGNMENT_TAIL: usize = 19;
const MAXIMUM_POINTER_BUFFERS: usize = 4;
const MAXIMUM_MAPPED_BUFFERS: usize = 4;
const MAXIMUM_RECEIVE_STATIC_BUFFERS: usize = 13;
const MAXIMUM_COPY_HANDLES: usize = 4;
const MAXIMUM_MOVE_HANDLES: usize = 4;
const MAXIMUM_SUPPORTED_NPAD_IDS: usize = 9;
const MAXIMUM_NVDRV_IOCTL_BYTES: usize = 24 + 8 * 1024;
const MAX_KERNEL_SHARED_MEMORY_BYTES: usize = 64 * 1024 * 1024;
const MAX_KERNEL_SHARED_MEMORY_BYTES_TOTAL: usize = 256 * 1024 * 1024;
const HIPC_MESSAGE_SIZE: usize = 0x100;
const TLS_IPC_BUFFER_OFFSET: u64 = 0x80;
const CMIF_HEADER_SIZE: usize = 0x10;
const DOMAIN_HEADER_SIZE: usize = 0x10;
const POINTER_BUFFER_SIZE: u32 = 0x8000;

const RESULT_SUCCESS: u64 = 0;
const RESULT_NOT_SUPPORTED: u64 = GuestSyncSvcResult::InvalidState as u64;
// AOC uses the AM module's ApplicationRecordNotFound error (0x4A80).
const RESULT_APPLICATION_RECORD_NOT_FOUND: u64 = 0x0000_4a80;

// Atmosphere/Nintendo SM module is 0x15. Result descriptors are encoded in
// the upper bits exactly like the service-manager result definitions.
const fn sm_result(error_descriptor: u64) -> u64 {
    (error_descriptor << 9) | 0x15
}
const RESULT_SM_INVALID_CLIENT: u64 = sm_result(2);
const RESULT_SM_OUT_OF_SESSIONS: u64 = sm_result(3);
const RESULT_SM_ALREADY_REGISTERED: u64 = sm_result(4);
const RESULT_SM_OUT_OF_SERVICES: u64 = sm_result(5);
const RESULT_SM_INVALID_SERVICE_NAME: u64 = sm_result(6);
const RESULT_SM_NOT_REGISTERED: u64 = sm_result(7);
const RESULT_SM_NOT_ALLOWED: u64 = sm_result(8);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HorizonIpcError {
    InvalidArgument,
    InvalidState,
    InvalidHandle,
    InvalidPointer,
    InvalidMessage,
    UnsupportedMessage,
    OutOfResource,
    LimitReached,
    Synchronization(GuestSyncSvcResult),
    Memory(MemoryError),
    SharedMemory(HidSharedMemoryError),
    KernelSharedMemory(KernelSharedMemoryError),
}

fn is_valid_shared_memory_permission(permission: u32) -> bool {
    permission & !0x3 == 0 && permission != 0x2
}

impl From<MemoryError> for HorizonIpcError {
    fn from(error: MemoryError) -> Self { Self::Memory(error) }
}

impl From<HidSharedMemoryError> for HorizonIpcError {
    fn from(error: HidSharedMemoryError) -> Self { Self::SharedMemory(error) }
}

impl From<KernelSharedMemoryError> for HorizonIpcError {
    fn from(error: KernelSharedMemoryError) -> Self { Self::KernelSharedMemory(error) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum IpcServiceKind {
    Sm = 0,
    Hid = 1,
    AppletResource = 2,
    NvDrv = 3,
    Registered = 4,
    FspProxy = 5,
    FspFileSystem = 6,
    FspFile = 7,
    FspDirectory = 8,
    AocManager = 9,
}

#[derive(Clone)]
enum FspObjectState {
    FileSystem(Arc<dyn FspReadOnlyBackend>),
    File {
        backend: Arc<dyn FspReadOnlyBackend>,
        file_handle: Option<Arc<dyn crate::fsp_srv::FspReadOnlyFile>>,
        path: String,
        file_size: u64,
    },
    Directory(Arc<Mutex<FspDirectoryState>>),
}

#[derive(Debug)]
struct FspDirectoryState {
    entries: Vec<FspDirectoryEntry>,
    cursor: usize,
}

#[derive(Clone)]
struct FspObjectEntry {
    session_object_id: u64,
    domain_object_id: u32,
    state: FspObjectState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DomainObject {
    id: u32,
    service: IpcServiceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IpcSession {
    object_id: u64,
    service: IpcServiceKind,
    domain: bool,
    next_domain_object_id: u32,
    domain_objects: [Option<DomainObject>; MAXIMUM_DOMAIN_OBJECTS],
    registered_service_port_object_id: Option<u64>,
    registered_service_connection_id: Option<u64>,
    registered_server_side: bool,
    /// RegisterClient is scoped to an SM client session, not merely to a process.
    sm_client_process_identity: Option<(u64, u64)>,
    /// AppletResource sessions retain the exact HID shared-memory object they expose.
    applet_resource_shared_memory_object_id: Option<u64>,
}

#[derive(Clone, Copy)]
struct DomainInputObjects {
    object_ids: [u32; MAXIMUM_DOMAIN_INPUT_OBJECTS],
    count: usize,
}

impl DomainInputObjects {
    fn empty() -> Self {
        Self { object_ids: [0; MAXIMUM_DOMAIN_INPUT_OBJECTS], count: 0 }
    }
}

impl IpcSession {
    fn new(object_id: u64, service: IpcServiceKind) -> Self {
        Self {
            object_id,
            service,
            domain: false,
            next_domain_object_id: 2,
            domain_objects: [None; MAXIMUM_DOMAIN_OBJECTS],
            registered_service_port_object_id: None,
            registered_service_connection_id: None,
            registered_server_side: false,
            sm_client_process_identity: None,
            applet_resource_shared_memory_object_id: None,
        }
    }

    fn new_registered(
        object_id: u64,
        port_object_id: u64,
        connection_id: u64,
    ) -> Self {
        let mut session = Self::new(object_id, IpcServiceKind::Registered);
        session.registered_service_port_object_id = Some(port_object_id);
        session.registered_service_connection_id = Some(connection_id);
        session
    }

    fn new_registered_server(object_id: u64, connection_id: u64) -> Self {
        let mut session = Self::new(object_id, IpcServiceKind::Registered);
        session.registered_service_connection_id = Some(connection_id);
        session.registered_server_side = true;
        session
    }

    fn service_for_domain_object(&self, object_id: u32) -> Option<IpcServiceKind> {
        if !self.domain {
            return None;
        }
        if object_id == 1 {
            return Some(self.service);
        }
        self.domain_objects.iter().flatten()
            .find(|object| object.id == object_id)
            .map(|object| object.service)
    }

    fn add_domain_object(
        &mut self,
        service: IpcServiceKind,
    ) -> Result<u32, HorizonIpcError> {
        let Some(slot) = self.domain_objects.iter_mut().find(|slot| slot.is_none()) else {
            return Err(HorizonIpcError::LimitReached);
        };
        let id = self.next_domain_object_id;
        if id == 0 {
            return Err(HorizonIpcError::OutOfResource);
        }
        self.next_domain_object_id = id.checked_add(1).unwrap_or(0);
        *slot = Some(DomainObject { id, service });
        Ok(id)
    }

    fn remove_domain_object(&mut self, object_id: u32) -> bool {
        let Some(slot) = self.domain_objects.iter_mut()
            .find(|slot| slot.is_some_and(|object| object.id == object_id))
        else {
            return false;
        };
        *slot = None;
        true
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct GuestIpcPointerBuffer {
    address: u64,
    index: u32,
    size: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct GuestIpcMappedBuffer {
    address: u64,
    size: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct GuestIpcReceiveStatic {
    address: u64,
    size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestIpcPointerBufferRegion {
    address: u64,
    size: usize,
    identity: Option<GuestMemoryRegionIdentity>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SmRegisteredService {
    name: [u8; 8],
    owner_process_id: u64,
    owner_process_generation: u64,
    port_object_id: u64,
    max_sessions: u32,
    active_sessions: u32,
    is_light: bool,
}

#[derive(Clone, Copy, Debug)]
struct OwnedSmService {
    name: [u8; 8],
    client_session_object_id: u64,
    port_object_id: u64,
    handle: u32,
}

/// Cross-process identity for one SM-created client/server session pair.
/// Both process incarnations are retained so recycled PIDs cannot inherit
/// an old endpoint. The server endpoint is filled exactly once by AcceptSession.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SmServiceConnection {
    connection_id: u64,
    port_object_id: u64,
    owner_process_id: u64,
    owner_process_generation: u64,
    client_process_id: u64,
    client_process_generation: u64,
    client_session_object_id: u64,
    server_session_object_id: Option<u64>,
    /// Process incarnation that accepted the server endpoint. This is distinct
    /// from the process that registered the service and owns unregistration.
    server_process_id: u64,
    server_process_generation: u64,
    pending_request_sequence: Option<u64>,
    in_flight_request_sequence: Option<u64>,
    pending_reply_sequence: Option<u64>,
    client_open: bool,
    server_open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuestIpcBufferDescriptorKind {
    Pointer,
    Send,
    Receive,
    Exchange,
    ReceiveStatic,
}

impl GuestIpcBufferDescriptorKind {
    fn reads_client(self) -> bool {
        matches!(self, Self::Pointer | Self::Send | Self::Exchange)
    }

    fn writes_client(self) -> bool {
        // PointerData request buffers are copied into the server's C-descriptor
        // pointer buffer. Replies use separate PointerData descriptors and the
        // client's ReceiveList, so request-side PointerData is not copy-backed.
        matches!(self, Self::Receive | Self::Exchange | Self::ReceiveStatic)
    }

    fn server_permissions(self) -> Permissions {
        match (self.reads_client(), self.writes_client()) {
            (true, true) => Permissions::READ_WRITE,
            (true, false) => Permissions::READ,
            (false, true) => Permissions::WRITE,
            (false, false) => Permissions::default(),
        }
    }

    fn requires_page_alignment(self) -> bool {
        !matches!(self, Self::Pointer)
    }
}

struct SmServiceBufferTransfer {
    kind: GuestIpcBufferDescriptorKind,
    index: usize,
    client_address: u64,
    size: usize,
    client_mapping_identity: GuestMemoryRegionIdentity,
    initial_data: Vec<u8>,
    output_data: Vec<u8>,
    server_address: Option<u64>,
    server_mapping_identity: Option<GuestMemoryRegionIdentity>,
    server_mapping_size: Option<usize>,
}

enum SmServiceHandleTransferObject {
    Event(GuestEventTransfer),
    Process(GuestProcessWaitTransfer),
    Thread(GuestThreadWaitTransfer),
    /// Service-port copies retain the registered port identity. Moves stay
    /// fail-closed because owner registration and alias teardown are distinct.
    ServicePort { port_object_id: u64 },
    SharedMemory { object_id: u64, backing: GuestMemorySharedRegion },
    KernelSharedMemory(KernelSharedMemoryTransfer),
    TransferMemory(GuestTransferMemoryTransfer),
    Session {
        session: IpcSession,
        lease: SmServiceSessionLease,
    },
    /// AppletResource's session identity and its exact HID KSharedMemory backing
    /// travel together; the receiver can then create a local shared-memory handle.
    AppletResourceSession {
        session: IpcSession,
        backing: GuestMemorySharedRegion,
    },
    /// Built-in HID sessions retain their domain-object table and, when one
    /// exists, the exact shared HID memory backing referenced by AppletResource.
    BuiltinHidSession {
        session: IpcSession,
        backing: Option<(u64, GuestMemorySharedRegion)>,
    },
    /// A pristine NvDrv endpoint may move to a new process. Its manager is
    /// intentionally recreated there only when the source has no open FDs,
    /// initialization, retained transfer-memory handle or other NvDrv session.
    BuiltinNvDrvSession(IpcSession),
    /// Unregistered SM root session; registration identity is process-local
    /// and is intentionally attached only after import into the destination.
    BuiltinSmSession(IpcSession),
}

struct SmServiceHandleTransfer {
    handle_index: usize,
    move_handle: bool,
    source_handle: u32,
    object: SmServiceHandleTransferObject,
}

fn ipc_handle_service_ports_are_live(
    transfers: &[SmServiceHandleTransfer],
    entries: &[Option<SmRegisteredService>],
) -> bool {
    transfers.iter().all(|transfer| match &transfer.object {
        SmServiceHandleTransferObject::ServicePort { port_object_id } => {
            sm_service_port_is_live_in_entries(entries, *port_object_id)
        }
        SmServiceHandleTransferObject::Event(_)
        | SmServiceHandleTransferObject::Process(_)
        | SmServiceHandleTransferObject::Thread(_)
        | SmServiceHandleTransferObject::SharedMemory { .. }
        | SmServiceHandleTransferObject::KernelSharedMemory(_)
        | SmServiceHandleTransferObject::TransferMemory(_)
        | SmServiceHandleTransferObject::Session { .. }
        | SmServiceHandleTransferObject::AppletResourceSession { .. }
        | SmServiceHandleTransferObject::BuiltinHidSession { .. }
        | SmServiceHandleTransferObject::BuiltinNvDrvSession(_)
        | SmServiceHandleTransferObject::BuiltinSmSession(_) => true,
    })
}

struct SmServiceMessage {
    sequence: u64,
    connection_id: u64,
    client_process_id: u64,
    client_process_generation: u64,
    client_session_object_id: u64,
    client_thread_id: u64,
    client_thread_incarnation: u64,
    client_message_buffer_address: u64,
    client_message_buffer_size: usize,
    client_message_buffer_identity: GuestMemoryRegionIdentity,
    request: [u8; HIPC_MESSAGE_SIZE],
    reply: Option<[u8; HIPC_MESSAGE_SIZE]>,
    buffer_transfers: Vec<SmServiceBufferTransfer>,
    reply_inline_pointer_outputs: Vec<(usize, Vec<u8>)>,
    request_handle_transfers: Vec<SmServiceHandleTransfer>,
    reply_handle_transfers: Vec<SmServiceHandleTransfer>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingIpcWaitTarget {
    Empty,
    ServerSession { connection_id: u64 },
    ServicePort { port_object_id: u64 },
}

#[derive(Clone, Copy)]
struct PendingReplyAndReceive {
    thread_id: u64,
    thread_incarnation: u64,
    message_buffer_address: u64,
    message_buffer_size: usize,
    message_buffer_identity: GuestMemoryRegionIdentity,
    targets: [PendingIpcWaitTarget; MAXIMUM_SESSIONS],
    handle_count: usize,
    pointer_buffer: Option<GuestIpcPointerBufferRegion>,
    deadline: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestIpcCompletion {
    pub sequence: u64,
    pub thread_id: u64,
    pub thread_incarnation: u64,
    pub result: u32,
    pub handle_index: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuestIpcWakeKind {
    ServerRequest,
    ServerAccept,
    ClientReply,
    ClientClosed,
    ServerClosed,
    ServerTimeout,
}

#[derive(Clone, Copy)]
struct PendingIpcWake {
    completion: GuestIpcCompletion,
    connection_id: u64,
    message_sequence: Option<u64>,
    kind: GuestIpcWakeKind,
}

struct SmServiceRegistry {
    // These bounded tables live on the heap: the message ledger contains
    // fixed-size HIPC buffers and is too large for Android thread stacks.
    entries: Vec<Option<SmRegisteredService>>,
    connections: Vec<Option<SmServiceConnection>>,
    messages: Vec<Option<SmServiceMessage>>,
    next_message_sequence: u64,
}

impl Default for SmServiceRegistry {
    fn default() -> Self {
        let mut entries = Vec::new();
        entries.resize_with(MAXIMUM_REGISTERED_SERVICES, || None);
        let mut connections = Vec::new();
        connections.resize_with(MAXIMUM_REGISTERED_CONNECTIONS, || None);
        let mut messages = Vec::new();
        messages.resize_with(MAXIMUM_PENDING_IPC_MESSAGES, || None);
        Self {
            entries,
            connections,
            messages,
            next_message_sequence: 1,
        }
    }
}

static SM_SERVICE_REGISTRY: OnceLock<Mutex<SmServiceRegistry>> = OnceLock::new();
#[derive(Clone)]
struct SmServiceSessionReferenceCounts {
    client: Arc<AtomicUsize>,
    server: Arc<AtomicUsize>,
}

static SM_SERVICE_SESSION_REFERENCES: OnceLock<
    Mutex<HashMap<u64, SmServiceSessionReferenceCounts>>,
> = OnceLock::new();

fn sm_service_session_references_lock(
) -> std::sync::MutexGuard<'static, HashMap<u64, SmServiceSessionReferenceCounts>> {
    SM_SERVICE_SESSION_REFERENCES.get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A handle-table-independent reference to a registered IPC endpoint. Copies
/// acquire a new reference; moves retain a temporary message reference until
/// the receiver has acquired its local endpoint lease or the message is dropped.
#[derive(Debug)]
struct SmServiceSessionLease {
    object_id: u64,
    connection_id: u64,
    server_side: bool,
    references: Arc<AtomicUsize>,
}

impl Clone for SmServiceSessionLease {
    fn clone(&self) -> Self {
        let incremented = self.references.try_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |current| current.checked_add(1).filter(|next| *next <= isize::MAX as usize),
        );
        if incremented.is_err() {
            std::process::abort();
        }
        Self {
            object_id: self.object_id,
            connection_id: self.connection_id,
            server_side: self.server_side,
            references: Arc::clone(&self.references),
        }
    }
}

impl Drop for SmServiceSessionLease {
    fn drop(&mut self) {
        let previous = self.references.fetch_sub(1, Ordering::AcqRel);
        if previous == 0 {
            std::process::abort();
        }
    }
}

fn register_sm_service_session_references(connection_id: u64) -> bool {
    if connection_id == 0 {
        return false;
    }
    let mut references = sm_service_session_references_lock();
    if references.contains_key(&connection_id)
        || references.try_reserve(1).is_err()
    {
        return false;
    }
    references.insert(connection_id, SmServiceSessionReferenceCounts {
        client: Arc::new(AtomicUsize::new(0)),
        server: Arc::new(AtomicUsize::new(0)),
    });
    true
}

fn sm_service_session_reference_count(connection_id: u64, server_side: bool) -> usize {
    if connection_id == 0 {
        return 0;
    }
    let references = sm_service_session_references_lock();
    references.get(&connection_id).map_or(0, |counts| {
        let counter = if server_side { &counts.server } else { &counts.client };
        counter.load(Ordering::Acquire)
    })
}

fn create_sm_service_session_lease(
    connection_id: u64,
    object_id: u64,
    server_side: bool,
) -> Option<SmServiceSessionLease> {
    if connection_id == 0 || object_id == 0 {
        return None;
    }
    let counter = {
        let references = sm_service_session_references_lock();
        let counts = references.get(&connection_id)?;
        Arc::clone(if server_side { &counts.server } else { &counts.client })
    };
    counter.try_update(
        Ordering::AcqRel,
        Ordering::Acquire,
        |current| current.checked_add(1).filter(|next| *next <= isize::MAX as usize),
    ).ok()?;
    Some(SmServiceSessionLease {
        object_id,
        connection_id,
        server_side,
        references: counter,
    })
}

fn take_initial_sm_service_session_lease(
    connection_id: u64,
    object_id: u64,
    server_side: bool,
) -> Option<SmServiceSessionLease> {
    if connection_id == 0 || object_id == 0 {
        return None;
    }
    let references = sm_service_session_references_lock();
    let counts = references.get(&connection_id)?;
    let counter = Arc::clone(if server_side { &counts.server } else { &counts.client });
    if counter.load(Ordering::Acquire) != 1 {
        return None;
    }
    Some(SmServiceSessionLease {
        object_id,
        connection_id,
        server_side,
        references: counter,
    })
}

fn remove_sm_service_session_references(connection_id: u64) {
    if connection_id == 0 {
        return;
    }
    let mut references = sm_service_session_references_lock();
    let removable = references.get(&connection_id).is_some_and(|counts| {
        counts.client.load(Ordering::Acquire) == 0
            && counts.server.load(Ordering::Acquire) == 0
    });
    if removable {
        references.remove(&connection_id);
    }
}

static NEXT_SM_SERVICE_PORT_OBJECT_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_SM_SERVICE_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

fn sm_service_registry_lock() -> MutexGuard<'static, SmServiceRegistry> {
    SM_SERVICE_REGISTRY.get_or_init(|| Mutex::new(SmServiceRegistry::default()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn allocate_sm_service_port_object_id() -> Option<u64> {
    NEXT_SM_SERVICE_PORT_OBJECT_ID.try_update(
        Ordering::Relaxed,
        Ordering::Relaxed,
        |current| current.checked_add(1),
    ).ok().filter(|object_id| *object_id != 0)
}

fn allocate_sm_service_connection_id() -> Option<u64> {
    NEXT_SM_SERVICE_CONNECTION_ID.try_update(
        Ordering::Relaxed,
        Ordering::Relaxed,
        |current| current.checked_add(1),
    ).ok().filter(|connection_id| *connection_id != 0)
}

/// A copied service-port handle is valid only while its SM registration remains
/// live. UnregisterService and owner teardown revoke all imported aliases.
fn sm_service_port_is_live_in_entries(
    entries: &[Option<SmRegisteredService>],
    port_object_id: u64,
) -> bool {
    port_object_id != 0
        && entries.iter().flatten()
            .any(|entry| entry.port_object_id == port_object_id)
}

fn sm_service_port_is_live(port_object_id: u64) -> bool {
    let registry = sm_service_registry_lock();
    sm_service_port_is_live_in_entries(&registry.entries, port_object_id)
}

fn parse_sm_service_name(bytes: &[u8]) -> Result<[u8; 8], u64> {
    if bytes.len() != 8 {
        return Err(RESULT_SM_INVALID_SERVICE_NAME);
    }
    let mut name = [0u8; 8];
    name.copy_from_slice(bytes);
    let Some(first_nul) = name.iter().position(|byte| *byte == 0) else {
        return Ok(name);
    };
    if first_nul == 0 || name[first_nul..].iter().any(|byte| *byte != 0) {
        return Err(RESULT_SM_INVALID_SERVICE_NAME);
    }
    Ok(name)
}

fn builtin_service_for_name(name: &[u8; 8]) -> Option<IpcServiceKind> {
    match name {
        b"hid\0\0\0\0\0" | b"hid:sys\0" => Some(IpcServiceKind::Hid),
        b"nvdrv\0\0\0" => Some(IpcServiceKind::NvDrv),
        b"fsp-srv\0" => Some(IpcServiceKind::FspProxy),
        b"aoc:u\0\0\0" => Some(IpcServiceKind::AocManager),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct ParsedHipcMessage {
    message_type: u16,
    raw: [u8; HIPC_MESSAGE_SIZE],
    raw_len: usize,
    has_pid: bool,
    process_id: Option<u64>,
    copy_handles: [u32; MAXIMUM_COPY_HANDLES],
    copy_count: usize,
    move_handles: [u32; MAXIMUM_MOVE_HANDLES],
    move_count: usize,
    pointer_buffers: [GuestIpcPointerBuffer; MAXIMUM_POINTER_BUFFERS],
    pointer_count: usize,
    send_buffers: [GuestIpcMappedBuffer; MAXIMUM_MAPPED_BUFFERS],
    send_count: usize,
    receive_buffers: [GuestIpcMappedBuffer; MAXIMUM_MAPPED_BUFFERS],
    receive_count: usize,
    exchange_buffers: [GuestIpcMappedBuffer; MAXIMUM_MAPPED_BUFFERS],
    exchange_count: usize,
    receive_static_mode: u8,
    receive_static_buffers: [GuestIpcReceiveStatic; MAXIMUM_RECEIVE_STATIC_BUFFERS],
    receive_static_count: usize,
}

#[derive(Clone, Copy)]
struct CmifReply {
    raw: [u8; HIPC_MESSAGE_SIZE],
    raw_len: usize,
    output_handle: Option<(u32, bool)>, // bool=true: copy; false: move
    tipc: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NvDrvEventKind {
    Syncpoint { id: u32, last_value: u32 },
    UserEvent { event_id: u32, last_signaled: bool },
    GpuErrorNotifier,
    GpuUnknownEvent,
}

#[derive(Clone, Copy, Debug)]
struct NvDrvEventEndpoint {
    fd: u32,
    event_id: u32,
    kind: NvDrvEventKind,
    write_handle: u32,
    read_handle: u32,
}

pub struct GuestIpcRuntime {
    sessions: [Option<IpcSession>; MAXIMUM_SESSIONS],
    next_object_id: u64,
    /// One NvDrv device/descriptor namespace shared by guest HIPC and the
    /// authenticated-title NativeActivity bridge.
    nvdrv: NvDrvManager,
    nvdrv_events: Vec<NvDrvEventEndpoint>,
    fsp_backend: Option<Arc<dyn FspReadOnlyBackend>>,
    fsp_add_on_backends: Vec<(u64, Arc<dyn FspReadOnlyBackend>)>,
    aoc_application_id: Option<u64>,
    aoc_add_on_content_indices: Vec<u32>,
    aoc_change_event: Option<(u32, u32)>,
    fsp_objects: Vec<FspObjectEntry>,
    /// Copy-handle alias retained by INvDrvServices::Initialize until NvDrv teardown.
    nvdrv_transfer_memory_handle: Option<u32>,
    hid_shared_memory: Option<HidSharedMemory>,
    /// One reference-counted endpoint lease per local registered session.
    session_leases: Vec<SmServiceSessionLease>,
    /// Shared-memory handles imported from other guest processes.
    imported_shared_memories: Vec<HidSharedMemory>,
    /// Generic KSharedMemory objects, including transferred service-owned backing.
    kernel_shared_memories: Vec<KernelSharedMemory>,
    hid_shared_memory_object_id: u64,
    touch_active: bool,
    npad_active: bool,
    supported_npad_style_set: u32,
    npad_communication_mode: u64,
    touch_width: u32,
    touch_height: u32,
    npad_state_index: usize,
    npad_style_update_events: [Option<(u32, u32)>; 10], // per-Npad writable/readable pairs
    owned_sm_services: [Option<OwnedSmService>; MAXIMUM_OWNED_SM_SERVICES],
    pending_reply_and_receive: Vec<PendingReplyAndReceive>,
    pending_ipc_wakeups: VecDeque<PendingIpcWake>,
    next_ipc_wakeup_sequence: u64,
}

impl Default for GuestIpcRuntime {
    fn default() -> Self { Self::new() }
}

impl GuestIpcRuntime {
    pub fn new() -> Self {
        Self {
            sessions: [None; MAXIMUM_SESSIONS],
            next_object_id: 1,
            nvdrv: NvDrvManager::new(),
            nvdrv_events: Vec::new(),
            fsp_backend: None,
            fsp_add_on_backends: Vec::new(),
            aoc_application_id: None,
            aoc_add_on_content_indices: Vec::new(),
            aoc_change_event: None,
            fsp_objects: Vec::new(),
            nvdrv_transfer_memory_handle: None,
            hid_shared_memory: None,
            session_leases: Vec::new(),
            imported_shared_memories: Vec::new(),
            kernel_shared_memories: Vec::new(),
            hid_shared_memory_object_id: 0,
            touch_active: false,
            npad_active: false,
            supported_npad_style_set: 0x1F | (1u32 << 29) | (1u32 << 30),
            npad_communication_mode: 0,
            touch_width: 1280,
            touch_height: 720,
            npad_state_index: 0,
            npad_style_update_events: [None; 10],
            owned_sm_services: [None; MAXIMUM_OWNED_SM_SERVICES],
            pending_reply_and_receive: Vec::new(),
            pending_ipc_wakeups: VecDeque::new(),
            next_ipc_wakeup_sequence: 1,
        }
    }

    /// Install an immutable authenticated title filesystem for this process.
    /// File handles retain Arc-backed content, and unmounting invalidates all
    /// outstanding FSP objects before releasing the backend.
    pub fn mount_read_only_fsp_filesystem(
        &mut self,
        backend: Arc<dyn FspReadOnlyBackend>,
    ) -> Result<(), HorizonIpcError> {
        if self.fsp_backend.is_some() || !self.fsp_objects.is_empty() {
            return Err(HorizonIpcError::InvalidState);
        }
        self.fsp_backend = Some(backend);
        Ok(())
    }

    pub fn mount_add_on_content_filesystems(
        &mut self,
        application_id: u64,
        mut indices: Vec<u32>,
        mut backends: Vec<(u64, Arc<dyn FspReadOnlyBackend>)>,
    ) -> Result<(), HorizonIpcError> {
        if application_id == 0 || self.aoc_application_id.is_some()
            || !self.aoc_add_on_content_indices.is_empty()
            || !self.fsp_add_on_backends.is_empty()
        {
            return Err(HorizonIpcError::InvalidState);
        }
        let base_title_id = (application_id & !0x1fff)
            .checked_add(0x1000)
            .ok_or(HorizonIpcError::InvalidArgument)?;
        indices.sort_unstable();
        if indices.iter().any(|index| *index == 0 || *index > 0x7ff)
            || indices.windows(2).any(|pair| pair[0] == pair[1])
        {
            return Err(HorizonIpcError::InvalidArgument);
        }
        for (title_id, _) in &backends {
            let index = title_id.checked_sub(base_title_id)
                .filter(|value| *value > 0 && *value <= 0x7ff)
                .ok_or(HorizonIpcError::InvalidArgument)?;
            let index = u32::try_from(index).map_err(|_| HorizonIpcError::InvalidArgument)?;
            if indices.binary_search(&index).is_err() {
                return Err(HorizonIpcError::InvalidArgument);
            }
        }
        backends.sort_unstable_by_key(|entry| entry.0);
        if backends.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(HorizonIpcError::InvalidArgument);
        }
        self.aoc_application_id = Some(application_id);
        self.aoc_add_on_content_indices = indices;
        self.fsp_add_on_backends = backends;
        Ok(())
    }

    pub fn unmount_read_only_fsp_filesystem(&mut self) {
        self.fsp_objects.clear();
        self.fsp_backend = None;
        self.fsp_add_on_backends.clear();
        self.aoc_add_on_content_indices.clear();
        self.aoc_application_id = None;
    }

    fn allocate_object_id(&mut self) -> Result<u64, HorizonIpcError> {
        let next_local_id = self.next_object_id;
        if next_local_id == 0 {
            return Err(HorizonIpcError::OutOfResource);
        }
        self.next_object_id = next_local_id.checked_add(1).unwrap_or(0);
        allocate_guest_kernel_object_id().ok_or(HorizonIpcError::OutOfResource)
    }

    fn insert_session(
        &mut self,
        process: &mut GuestProcessSession,
        service: IpcServiceKind,
    ) -> Result<(u64, u32), HorizonIpcError> {
        let Some(slot) = self.sessions.iter().position(Option::is_none) else {
            return Err(HorizonIpcError::LimitReached);
        };
        let object_id = self.allocate_object_id()?;
        let handle = process.insert_session_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        self.sessions[slot] = Some(IpcSession::new(object_id, service));
        Ok((object_id, handle))
    }

    fn insert_registered_session(
        &mut self,
        process: &mut GuestProcessSession,
        service: SmRegisteredService,
    ) -> Result<(u64, u32), HorizonIpcError> {
        let Some(slot) = self.sessions.iter().position(Option::is_none) else {
            return Err(HorizonIpcError::LimitReached);
        };
        self.session_leases.try_reserve(1)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        let object_id = self.allocate_object_id()?;
        let handle = process.insert_session_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        let client_process_id = process.address_space_owner_process_id();
        let client_process_generation = process.process_object_generation();
        let Some(connection_id) = Self::create_sm_service_connection(
            service,
            client_process_id,
            client_process_generation,
            object_id,
        ) else {
            let _ = process.close_handle(handle);
            return Err(HorizonIpcError::OutOfResource);
        };
        let Some(lease) = create_sm_service_session_lease(connection_id, object_id, false) else {
            let _ = process.close_handle(handle);
            Self::close_sm_service_connection(connection_id, false);
            return Err(HorizonIpcError::OutOfResource);
        };
        self.session_leases.push(lease);
        self.sessions[slot] = Some(IpcSession::new_registered(
            object_id,
            service.port_object_id,
            connection_id,
        ));
        Ok((object_id, handle))
    }

    fn register_sm_service(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        name: [u8; 8],
        max_sessions: u32,
        is_light: bool,
    ) -> Result<u32, u64> {
        if !self.sm_client_is_registered(process, session_index) {
            return Err(RESULT_SM_INVALID_CLIENT);
        }
        let owner_process_id = process.address_space_owner_process_id();
        let owner_process_generation = process.process_object_generation();
        let client_session_object_id = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .filter(|session| session.service == IpcServiceKind::Sm)
            .map(|session| session.object_id)
            .filter(|object_id| *object_id != 0)
            .ok_or(RESULT_SM_INVALID_CLIENT)?;
        if owner_process_id == 0 || owner_process_generation == 0 {
            return Err(RESULT_SM_INVALID_CLIENT);
        }
        if builtin_service_for_name(&name).is_some() {
            return Err(RESULT_SM_ALREADY_REGISTERED);
        }
        if max_sessions == 0 || max_sessions > MAXIMUM_SERVICE_SESSIONS {
            return Err(RESULT_SM_OUT_OF_SESSIONS);
        }
        let Some(owned_slot) = self.owned_sm_services.iter().position(Option::is_none) else {
            return Err(RESULT_SM_OUT_OF_SERVICES);
        };

        let mut registry = sm_service_registry_lock();
        if registry.entries.iter().flatten().any(|entry| entry.name == name) {
            return Err(RESULT_SM_ALREADY_REGISTERED);
        }
        let Some(registry_slot) = registry.entries.iter().position(Option::is_none) else {
            return Err(RESULT_SM_OUT_OF_SERVICES);
        };
        let Some(port_object_id) = allocate_sm_service_port_object_id() else {
            return Err(RESULT_SM_OUT_OF_SERVICES);
        };
        let handle = process.insert_service_port_handle(port_object_id)
            .map_err(|_| RESULT_SM_OUT_OF_SESSIONS)?;

        registry.entries[registry_slot] = Some(SmRegisteredService {
            name,
            owner_process_id,
            owner_process_generation,
            port_object_id,
            max_sessions,
            active_sessions: 0,
            is_light,
        });
        self.owned_sm_services[owned_slot] = Some(OwnedSmService {
            name,
            client_session_object_id,
            port_object_id,
            handle,
        });
        Ok(handle)
    }

    fn unregister_sm_service(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        name: [u8; 8],
    ) -> u64 {
        if !self.sm_client_is_registered(process, session_index) {
            return RESULT_SM_INVALID_CLIENT;
        }
        let owner_process_id = process.address_space_owner_process_id();
        let owner_process_generation = process.process_object_generation();
        if owner_process_id == 0 || owner_process_generation == 0 {
            return RESULT_SM_INVALID_CLIENT;
        }

        let removed = {
            let mut registry = sm_service_registry_lock();
            let Some(index) = registry.entries.iter().position(|entry| {
                entry.is_some_and(|registered| registered.name == name)
            }) else {
                return RESULT_SM_NOT_REGISTERED;
            };
            let Some(registered) = registry.entries[index] else {
                return RESULT_SM_NOT_REGISTERED;
            };
            if registered.owner_process_id != owner_process_id
                || registered.owner_process_generation != owner_process_generation
            {
                return RESULT_SM_NOT_ALLOWED;
            }
            registry.entries[index] = None;
            registered
        };
        Self::unmap_staged_port(process, removed.port_object_id);
        Self::close_sm_service_port_connections(removed.port_object_id);

        for owned in &mut self.owned_sm_services {
            if owned.is_some_and(|entry| {
                entry.name == name && entry.port_object_id == removed.port_object_id
            }) {
                if let Some(entry) = *owned {
                    let _ = process.close_handle(entry.handle);
                }
                *owned = None;
                break;
            }
        }
        RESULT_SUCCESS
    }

    fn acquire_sm_service_session(
        name: [u8; 8],
    ) -> Result<Option<SmRegisteredService>, u64> {
        let mut registry = sm_service_registry_lock();
        let Some(index) = registry.entries.iter().position(|entry| {
            entry.is_some_and(|registered| registered.name == name)
        }) else {
            return Ok(None);
        };
        let Some(mut registered) = registry.entries[index] else {
            return Ok(None);
        };
        if registered.active_sessions >= registered.max_sessions {
            return Err(RESULT_SM_OUT_OF_SESSIONS);
        }
        registered.active_sessions = registered.active_sessions
            .checked_add(1)
            .ok_or(RESULT_SM_OUT_OF_SESSIONS)?;
        registry.entries[index] = Some(registered);
        Ok(Some(registered))
    }

    fn release_sm_service_session(port_object_id: u64) {
        if port_object_id == 0 {
            return;
        }
        let mut registry = sm_service_registry_lock();
        if let Some(registered) = registry.entries.iter_mut().flatten()
            .find(|entry| entry.port_object_id == port_object_id)
        {
            registered.active_sessions = registered.active_sessions.saturating_sub(1);
        }
    }

    fn create_sm_service_connection(
        service: SmRegisteredService,
        client_process_id: u64,
        client_process_generation: u64,
        client_session_object_id: u64,
    ) -> Option<u64> {
        if client_process_id == 0 || client_process_generation == 0
            || client_session_object_id == 0
        {
            return None;
        }
        let mut registry = sm_service_registry_lock();
        let service_is_live = registry.entries.iter().flatten().any(|entry| {
            entry.port_object_id == service.port_object_id
                && entry.owner_process_id == service.owner_process_id
                && entry.owner_process_generation == service.owner_process_generation
        });
        if !service_is_live {
            return None;
        }
        let slot = registry.connections.iter().position(Option::is_none)?;
        let connection_id = allocate_sm_service_connection_id()?;
        if !register_sm_service_session_references(connection_id) {
            return None;
        }
        registry.connections[slot] = Some(SmServiceConnection {
            connection_id,
            port_object_id: service.port_object_id,
            owner_process_id: service.owner_process_id,
            owner_process_generation: service.owner_process_generation,
            client_process_id,
            client_process_generation,
            client_session_object_id,
            server_session_object_id: None,
            server_process_id: 0,
            server_process_generation: 0,
            pending_request_sequence: None,
            in_flight_request_sequence: None,
            pending_reply_sequence: None,
            client_open: true,
            server_open: true,
        });
        Some(connection_id)
    }

    fn close_sm_service_connection(connection_id: u64, server_side: bool) {
        if connection_id == 0
            || sm_service_session_reference_count(connection_id, server_side) != 0
        {
            return;
        }
        let mut released_port = None;
        let mut removed = false;
        {
            let mut registry = sm_service_registry_lock();
            let Some(index) = registry.connections.iter().position(|slot| {
                slot.is_some_and(|entry| entry.connection_id == connection_id)
            }) else {
                return;
            };
            let Some(mut connection) = registry.connections[index] else { return; };
            if server_side {
                connection.server_open = false;
            } else {
                connection.client_open = false;
                released_port = Some(connection.port_object_id);
            }
            let message_pending = registry.messages.iter().flatten()
                .any(|message| message.connection_id == connection_id);
            if !connection.client_open && !connection.server_open && !message_pending {
                registry.connections[index] = None;
                removed = true;
            } else {
                registry.connections[index] = Some(connection);
            }
        }
        if let Some(port_object_id) = released_port {
            Self::release_sm_service_session(port_object_id);
        }
        if removed {
            remove_sm_service_session_references(connection_id);
        }
    }

    fn close_sm_service_port_connections(port_object_id: u64) {
        if port_object_id == 0 {
            return;
        }
        let mut registry = sm_service_registry_lock();
        for index in 0..registry.connections.len() {
            let Some(mut connection) = registry.connections[index] else { continue; };
            if connection.port_object_id != port_object_id {
                continue;
            }
            connection.server_open = false;
            let message_pending = registry.messages.iter().flatten()
                .any(|message| message.connection_id == connection.connection_id);
            if !connection.client_open && !message_pending {
                registry.connections[index] = None;
            } else {
                registry.connections[index] = Some(connection);
            }
        }
    }

    fn close_sm_service_owner_connections(owner_process_id: u64, owner_process_generation: u64) {
        if owner_process_id == 0 || owner_process_generation == 0 {
            return;
        }
        let mut registry = sm_service_registry_lock();
        for index in 0..registry.connections.len() {
            let Some(mut connection) = registry.connections[index] else { continue; };
            if connection.owner_process_id != owner_process_id
                || connection.owner_process_generation != owner_process_generation
            {
                continue;
            }
            connection.server_open = false;
            let message_pending = registry.messages.iter().flatten()
                .any(|message| message.connection_id == connection.connection_id);
            if !connection.client_open && !message_pending {
                registry.connections[index] = None;
            } else {
                registry.connections[index] = Some(connection);
            }
        }
    }

    fn accept_registered_service_session(
        &mut self,
        process: &mut GuestProcessSession,
        port_handle: u32,
    ) -> Result<u32, HorizonIpcError> {
        let GuestHandleObject::ServicePort { object_id: port_object_id } =
            process.handle_object(port_handle)
                .map_err(|_| HorizonIpcError::InvalidHandle)?
        else {
            return Err(HorizonIpcError::InvalidHandle);
        };
        let server_process_id = process.address_space_owner_process_id();
        let server_process_generation = process.process_object_generation();
        if server_process_id == 0 || server_process_generation == 0 {
            return Err(HorizonIpcError::InvalidState);
        }
        let Some(session_slot) = self.sessions.iter().position(Option::is_none) else {
            return Err(HorizonIpcError::LimitReached);
        };
        self.session_leases.try_reserve(1)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        let object_id = self.allocate_object_id()?;

        let mut registry = sm_service_registry_lock();
        let registered_service = registry.entries.iter().flatten()
            .find(|entry| entry.port_object_id == port_object_id)
            .copied()
            .ok_or(HorizonIpcError::InvalidHandle)?;
        let connection_slot = registry.connections.iter().enumerate()
            .filter_map(|(index, entry)| entry.map(|connection| (index, connection)))
            .filter(|(_, connection)| {
                connection.port_object_id == port_object_id
                    && connection.owner_process_id == registered_service.owner_process_id
                    && connection.owner_process_generation
                        == registered_service.owner_process_generation
                    && connection.client_open
                    && connection.server_open
                    && connection.server_session_object_id.is_none()
                    && sm_service_session_reference_count(connection.connection_id, false) > 0
            })
            .min_by_key(|(_, connection)| connection.connection_id)
            .map(|(index, _)| index)
            .ok_or(HorizonIpcError::InvalidState)?;

        let connection_id = registry.connections[connection_slot]
            .as_ref().map(|connection| connection.connection_id)
            .ok_or(HorizonIpcError::InvalidState)?;
        let lease = create_sm_service_session_lease(connection_id, object_id, true)
            .ok_or(HorizonIpcError::OutOfResource)?;
        let handle = process.insert_session_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        let connection = registry.connections[connection_slot]
            .as_mut()
            .ok_or(HorizonIpcError::InvalidState)?;
        connection.server_session_object_id = Some(object_id);
        connection.server_process_id = server_process_id;
        connection.server_process_generation = server_process_generation;
        self.sessions[session_slot] = Some(IpcSession::new_registered_server(
            object_id,
            connection_id,
        ));
        self.session_leases.push(lease);
        Ok(handle)
    }

    fn get_sm_service_handle(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        name: [u8; 8],
    ) -> (u64, Option<u32>) {
        if !self.sm_client_is_registered(process, session_index) {
            return (RESULT_SM_INVALID_CLIENT, None);
        }
        if let Some(service) = builtin_service_for_name(&name) {
            return match self.insert_session(process, service) {
                Ok((_, handle)) => (RESULT_SUCCESS, Some(handle)),
                Err(HorizonIpcError::LimitReached) => (RESULT_SM_OUT_OF_SESSIONS, None),
                Err(_) => (RESULT_SM_OUT_OF_SESSIONS, None),
            };
        }

        let registered = match Self::acquire_sm_service_session(name) {
            Ok(Some(registered)) => registered,
            Ok(None) => return (RESULT_SM_NOT_REGISTERED, None),
            Err(result) => return (result, None),
        };
        let _registered_port_is_light = registered.is_light;
        match self.insert_registered_session(process, registered) {
            Ok((_, handle)) => (RESULT_SUCCESS, Some(handle)),
            Err(_) => {
                Self::release_sm_service_session(registered.port_object_id);
                (RESULT_SM_OUT_OF_SESSIONS, None)
            }
        }
    }

    fn prune_orphaned_sm_services(&mut self, process: &mut GuestProcessSession) {
        let owner_process_id = process.address_space_owner_process_id();
        let owner_process_generation = process.process_object_generation();
        for owned in &mut self.owned_sm_services {
            let Some(entry) = *owned else { continue; };
            let registration_is_live = {
                let registry = sm_service_registry_lock();
                registry.entries.iter().flatten().any(|registered| {
                    registered.port_object_id == entry.port_object_id
                        && registered.owner_process_id == owner_process_id
                        && registered.owner_process_generation == owner_process_generation
                })
            };
            if !registration_is_live {
                // Explicit unregistration or client-session teardown revoked the
                // global capability. Its original port handle may have moved.
                if process.handle_object(entry.handle).is_ok() {
                    let _ = process.close_handle(entry.handle);
                }
                *owned = None;
            }
        }
    }

    /// Remove all service registrations owned by this process incarnation.
    /// The coordinator calls this before releasing the address space.
    pub fn release_process_services(&mut self, process: &mut GuestProcessSession) {
        self.pending_reply_and_receive.clear();
        self.pending_ipc_wakeups.clear();
        Self::unmap_staged_owner_connections(process);
        let owner_process_id = process.address_space_owner_process_id();
        let owner_process_generation = process.process_object_generation();
        {
            let mut registry = sm_service_registry_lock();
            for entry in &mut registry.entries {
                if entry.is_some_and(|registered| {
                    registered.owner_process_id == owner_process_id
                        && registered.owner_process_generation == owner_process_generation
                }) {
                    *entry = None;
                }
            }
        }
        Self::close_sm_service_owner_connections(owner_process_id, owner_process_generation);
        self.session_leases.clear();
        if let Some(memory) = process.address_space_mut() {
            if let Some(shared) = self.hid_shared_memory.as_mut() {
                let _ = shared.unmap_all_from(memory);
            }
            for shared in &mut self.imported_shared_memories {
                let _ = shared.unmap_all_from(memory);
            }
            for shared in &mut self.kernel_shared_memories {
                let _ = shared.unmap_all_from(memory);
            }
        }
        for owned in &mut self.owned_sm_services {
            if let Some(entry) = *owned {
                let _ = process.close_handle(entry.handle);
            }
            *owned = None;
        }
        self.imported_shared_memories.clear();
        self.kernel_shared_memories.clear();
        for slot in &mut self.sessions {
            if let Some(session) = slot {
                if let Some(connection_id) = session.registered_service_connection_id {
                    if session.registered_server_side {
                        Self::unmap_staged_connection(process, connection_id);
                    }
                    Self::close_sm_service_connection(
                        connection_id,
                        session.registered_server_side,
                    );
                }
                *slot = None;
            }
        }
    }

    fn session_index_for_handle(
        &self,
        process: &GuestProcessSession,
        handle: u32,
    ) -> Result<usize, HorizonIpcError> {
        let object = process.handle_object(handle)
            .map_err(|_| HorizonIpcError::InvalidHandle)?;
        let GuestHandleObject::Session { object_id } = object else {
            return Err(HorizonIpcError::InvalidHandle);
        };
        self.sessions.iter().position(|entry| {
            entry.is_some_and(|session| session.object_id == object_id)
        }).ok_or(HorizonIpcError::InvalidHandle)
    }

    fn session_object_service(
        &self,
        session_index: usize,
        domain_object_id: u32,
    ) -> Result<IpcServiceKind, HorizonIpcError> {
        let session = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .ok_or(HorizonIpcError::InvalidHandle)?;
        if session.domain {
            session.service_for_domain_object(domain_object_id)
                .ok_or(HorizonIpcError::InvalidHandle)
        } else if domain_object_id == 0 {
            Ok(session.service)
        } else {
            Err(HorizonIpcError::InvalidHandle)
        }
    }

    fn current_sm_client_identity(process: &GuestProcessSession) -> Option<(u64, u64)> {
        let process_id = process.address_space_owner_process_id();
        let process_generation = process.process_object_generation();
        (process_id != 0 && process_generation != 0)
            .then_some((process_id, process_generation))
    }

    fn register_sm_client(
        &mut self,
        process: &GuestProcessSession,
        session_index: usize,
    ) -> Result<(), u64> {
        let identity = Self::current_sm_client_identity(process)
            .ok_or(RESULT_SM_INVALID_CLIENT)?;
        let session = self.sessions.get_mut(session_index)
            .and_then(Option::as_mut)
            .ok_or(RESULT_SM_INVALID_CLIENT)?;
        if session.service != IpcServiceKind::Sm || session.domain {
            return Err(RESULT_SM_INVALID_CLIENT);
        }
        session.sm_client_process_identity = Some(identity);
        Ok(())
    }

    fn detach_sm_client(
        &mut self,
        process: &GuestProcessSession,
        session_index: usize,
    ) -> Result<(), u64> {
        let identity = Self::current_sm_client_identity(process)
            .ok_or(RESULT_SM_INVALID_CLIENT)?;
        let session = self.sessions.get_mut(session_index)
            .and_then(Option::as_mut)
            .ok_or(RESULT_SM_INVALID_CLIENT)?;
        if session.service != IpcServiceKind::Sm
            || session.domain
            || session.sm_client_process_identity != Some(identity)
        {
            return Err(RESULT_SM_INVALID_CLIENT);
        }
        session.sm_client_process_identity = None;
        Ok(())
    }

    fn sm_client_is_registered(
        &self,
        process: &GuestProcessSession,
        session_index: usize,
    ) -> bool {
        let Some(identity) = Self::current_sm_client_identity(process) else {
            return false;
        };
        self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .is_some_and(|session| {
                session.service == IpcServiceKind::Sm
                    && session.sm_client_process_identity == Some(identity)
            })
    }

    fn export_shared_memory_handle(
        &self,
        process: &GuestProcessSession,
        handle: u32,
    ) -> Result<SmServiceHandleTransferObject, GuestSyncSvcResult> {
        let object = process.handle_object(handle)
            .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
        let GuestHandleObject::SharedMemory { object_id } = object else {
            return Err(GuestSyncSvcResult::InvalidHandle);
        };
        if self.hid_shared_memory.as_ref()
            .is_some_and(|shared| shared.object_id() == object_id)
        {
            let backing = self.hid_shared_memory.as_ref()
                .ok_or(GuestSyncSvcResult::InvalidHandle)?
                .export_shared_region()
                .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
            return Ok(SmServiceHandleTransferObject::SharedMemory { object_id, backing });
        }
        if let Some(shared) = self.imported_shared_memories.iter()
            .find(|shared| shared.object_id() == object_id)
        {
            let backing = shared.export_shared_region()
                .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
            return Ok(SmServiceHandleTransferObject::SharedMemory { object_id, backing });
        }
        if let Some(shared) = self.kernel_shared_memories.iter()
            .find(|shared| shared.object_id() == object_id)
        {
            return Ok(SmServiceHandleTransferObject::KernelSharedMemory(
                shared.export_transfer(),
            ));
        }
        Err(GuestSyncSvcResult::InvalidHandle)
    }

    fn ensure_imported_hid_shared_memory(
        &mut self,
        object_id: u64,
        backing: &GuestMemorySharedRegion,
    ) -> Result<(), GuestSyncSvcResult> {
        if object_id == 0 || backing.size() != HID_SHARED_MEMORY_SIZE {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        if let Some(shared) = self.hid_shared_memory.as_ref()
            .filter(|shared| shared.object_id() == object_id)
            .or_else(|| self.imported_shared_memories.iter()
                .find(|shared| shared.object_id() == object_id))
        {
            let existing_backing = shared.export_shared_region()
                .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
            return if existing_backing.same_backing(backing) {
                Ok(())
            } else {
                Err(GuestSyncSvcResult::InvalidHandle)
            };
        }
        if self.kernel_shared_memories.iter()
            .any(|shared| shared.object_id() == object_id)
        {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        self.imported_shared_memories.try_reserve(1)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        let shared = HidSharedMemory::from_shared_region(object_id, backing.clone())
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        self.imported_shared_memories.push(shared);
        Ok(())
    }

    fn import_shared_memory_handle(
        &mut self,
        process: &mut GuestProcessSession,
        object_id: u64,
        backing: &GuestMemorySharedRegion,
    ) -> Result<u32, GuestSyncSvcResult> {
        self.ensure_imported_hid_shared_memory(object_id, backing)?;
        process.insert_shared_memory_handle(object_id)
            .map_err(|_| GuestSyncSvcResult::OutOfHandles)
    }

    fn import_kernel_shared_memory_handle(
        &mut self,
        process: &mut GuestProcessSession,
        transfer: &KernelSharedMemoryTransfer,
    ) -> Result<u32, GuestSyncSvcResult> {
        if transfer.object_id() == 0 || transfer.size() == 0
            || transfer.size() % PAGE_SIZE != 0
            || transfer.guest_permission() & !0x3 != 0
        {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        if let Some(existing) = self.kernel_shared_memories.iter()
            .find(|shared| shared.object_id() == transfer.object_id())
        {
            if !existing.matches_transfer(transfer) {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            return process.insert_shared_memory_handle(transfer.object_id())
                .map_err(|_| GuestSyncSvcResult::OutOfHandles);
        }
        if self.hid_shared_memory.as_ref()
            .is_some_and(|shared| shared.object_id() == transfer.object_id())
            || self.imported_shared_memories.iter()
                .any(|shared| shared.object_id() == transfer.object_id())
        {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        self.kernel_shared_memories.try_reserve(1)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        let shared = KernelSharedMemory::from_transfer(transfer)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        let handle = process.insert_shared_memory_handle(transfer.object_id())
            .map_err(|_| GuestSyncSvcResult::OutOfHandles)?;
        self.kernel_shared_memories.push(shared);
        Ok(handle)
    }

    fn prune_orphaned_shared_memories(&mut self, process: &GuestProcessSession) {
        self.imported_shared_memories.retain(|shared| {
            process.handle_object_reference_count(
                GuestHandleObject::SharedMemory { object_id: shared.object_id() },
            ) != 0 || shared.has_mappings()
        });
        self.kernel_shared_memories.retain(|shared| {
            process.handle_object_reference_count(
                GuestHandleObject::SharedMemory { object_id: shared.object_id() },
            ) != 0 || shared.has_mappings()
        });
    }

    fn ensure_hid_shared_memory(&mut self) -> Result<u64, HorizonIpcError> {
        if self.hid_shared_memory.is_none() {
            let object_id = self.allocate_object_id()?;
            let mut shared = HidSharedMemory::new(object_id)?;
            shared.set_touch_active(self.touch_active);
            shared.set_npad_active(self.npad_active);
            shared.set_npad_state_index(self.npad_state_index);
            shared.set_touch_resolution(self.touch_width, self.touch_height);
            self.hid_shared_memory_object_id = object_id;
            self.hid_shared_memory = Some(shared);
        }
        Ok(self.hid_shared_memory_object_id)
    }

    fn hid_shared_memory_mut(
        &mut self,
        object_id: Option<u64>,
    ) -> Option<&mut HidSharedMemory> {
        let Some(object_id) = object_id else {
            return self.hid_shared_memory.as_mut();
        };
        if self.hid_shared_memory.as_ref()
            .is_some_and(|shared| shared.object_id() == object_id)
        {
            return self.hid_shared_memory.as_mut();
        }
        self.imported_shared_memories.iter_mut()
            .find(|shared| shared.object_id() == object_id)
    }

    fn insert_shared_memory_handle_for_object(
        &self,
        process: &mut GuestProcessSession,
        object_id: u64,
    ) -> Result<u32, HorizonIpcError> {
        if object_id == 0
            || !(self.hid_shared_memory.as_ref().is_some_and(|shared| shared.object_id() == object_id)
                || self.imported_shared_memories.iter().any(|shared| shared.object_id() == object_id)
                || self.kernel_shared_memories.iter().any(|shared| shared.object_id() == object_id))
        {
            return Err(HorizonIpcError::InvalidHandle);
        }
        process.insert_shared_memory_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)
    }

    fn insert_shared_memory_handle(
        &mut self,
        process: &mut GuestProcessSession,
    ) -> Result<u32, HorizonIpcError> {
        let object_id = self.ensure_hid_shared_memory()?;
        self.insert_shared_memory_handle_for_object(process, object_id)
    }

    fn insert_applet_resource_session(
        &mut self,
        process: &mut GuestProcessSession,
    ) -> Result<(u64, u32), HorizonIpcError> {
        let Some(slot) = self.sessions.iter().position(Option::is_none) else {
            return Err(HorizonIpcError::LimitReached);
        };
        let shared_memory_object_id = self.ensure_hid_shared_memory()?;
        let object_id = self.allocate_object_id()?;
        let handle = process.insert_session_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        let mut session = IpcSession::new(object_id, IpcServiceKind::AppletResource);
        session.applet_resource_shared_memory_object_id = Some(shared_memory_object_id);
        self.sessions[slot] = Some(session);
        Ok((object_id, handle))
    }

    /// Create a transferable KSharedMemory object over an existing guest range.
    /// The source mapping identity and both access policies are captured before
    /// the object handle is published.
    /// Create a kernel-owned, sparse zero-filled KSharedMemory object.
    fn create_shared_memory_object(
        &mut self,
        process: &mut GuestProcessSession,
        size: usize,
        owner_permission: u32,
        guest_permission: u32,
    ) -> Result<u32, HorizonIpcError> {
        if size == 0 || size % PAGE_SIZE != 0
            || size > MAX_KERNEL_SHARED_MEMORY_BYTES
            || !is_valid_shared_memory_permission(owner_permission)
            || !is_valid_shared_memory_permission(guest_permission)
        {
            return Err(HorizonIpcError::InvalidArgument);
        }
        let owner_process_id = process.address_space_owner_process_id();
        let owner_process_generation = process.process_object_generation();
        if owner_process_id == 0 || owner_process_generation == 0 {
            return Err(HorizonIpcError::InvalidState);
        }
        let current_bytes = self.kernel_shared_memories.iter()
            .try_fold(0usize, |total, shared| total.checked_add(shared.size()))
            .ok_or(HorizonIpcError::OutOfResource)?;
        if current_bytes.checked_add(size)
            .is_none_or(|total| total > MAX_KERNEL_SHARED_MEMORY_BYTES_TOTAL)
        {
            return Err(HorizonIpcError::OutOfResource);
        }
        self.kernel_shared_memories.try_reserve(1)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        let backing = GuestMemorySharedRegion::try_zeroed(size)
            .map_err(HorizonIpcError::Memory)?;
        let object_id = self.allocate_object_id()?;
        let shared = KernelSharedMemory::new(
            object_id, owner_process_id, owner_process_generation,
            owner_permission, guest_permission, backing,
        )?;
        let handle = process.insert_shared_memory_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        self.kernel_shared_memories.push(shared);
        Ok(handle)
    }

    pub fn create_shared_memory_handle(
        &mut self,
        process: &mut GuestProcessSession,
        address: u64,
        size: usize,
        owner_permission: u32,
        guest_permission: u32,
    ) -> Result<u32, HorizonIpcError> {
        if address == 0 || address % PAGE_SIZE as u64 != 0
            || size == 0 || size % PAGE_SIZE != 0
        {
            return Err(HorizonIpcError::InvalidArgument);
        }
        if owner_permission & !0x3 != 0 || guest_permission & !0x3 != 0 {
            return Err(HorizonIpcError::InvalidArgument);
        }
        let memory = process.address_space()
            .ok_or(HorizonIpcError::InvalidState)?;
        if owner_permission & 1 != 0 && !memory.validate_read(address, size) {
            return Err(HorizonIpcError::InvalidPointer);
        }
        if owner_permission & 2 != 0 && !memory.validate_write(address, size) {
            return Err(HorizonIpcError::InvalidPointer);
        }
        let identity = memory.mapped_region_identity(address, size)
            .map_err(HorizonIpcError::Memory)?;
        let backing = memory.export_shared_region(address, size, identity)
            .map_err(HorizonIpcError::Memory)?;
        self.kernel_shared_memories.try_reserve(1)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        let object_id = self.allocate_object_id()?;
        let shared = KernelSharedMemory::new(
            object_id,
            process.address_space_owner_process_id(),
            process.process_object_generation(),
            owner_permission,
            guest_permission,
            backing,
        )?;
        let handle = process.insert_shared_memory_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        self.kernel_shared_memories.push(shared);
        Ok(handle)
    }

    pub fn nvdrv_open(
        &mut self,
        device: NvDrvDevice,
    ) -> Result<u32, NvDrvError> {
        self.nvdrv.open(device)
    }

    pub fn nvdrv_ioctl<M: NvDrvMemoryApi>(
        &mut self,
        fd: u32,
        command: u32,
        input: &[u8],
        memory: &mut M,
    ) -> NvDrvReply {
        self.nvdrv.ioctl(fd, command, input, memory)
    }

    pub fn nvdrv_ioctl2<M: NvDrvMemoryApi>(
        &mut self,
        fd: u32,
        command: u32,
        input: &[u8],
        inline_input: &[u8],
        memory: &mut M,
    ) -> NvDrvReply {
        self.nvdrv.ioctl2(fd, command, input, inline_input, memory)
    }

    pub fn nvdrv_close<M: NvDrvMemoryApi>(
        &mut self,
        fd: u32,
        memory: &mut M,
    ) -> Result<(), NvDrvError> {
        self.nvdrv.close(fd, memory)
    }

    pub fn nvdrv_close_all<M: NvDrvMemoryApi>(
        &mut self,
        memory: &mut M,
    ) -> Result<(), NvDrvError> {
        self.nvdrv.close_all(memory)
    }

    pub fn nvdrv_open_file_count(&self) -> usize {
        self.nvdrv.open_file_count()
    }

    pub fn nvdrv_syncpoint_read(
        &self,
        id: u32,
    ) -> Result<u32, crate::nvhost_syncpoint::NvHostSyncpointError> {
        self.nvdrv.syncpoint_read(id)
    }

    pub fn nvdrv_syncpoint_read_max(
        &self,
        id: u32,
    ) -> Result<u32, crate::nvhost_syncpoint::NvHostSyncpointError> {
        self.nvdrv.syncpoint_read_max(id)
    }

    pub fn nvdrv_pending_gpu_submission_count(&self) -> usize {
        self.nvdrv.pending_gpu_submission_count()
    }

    pub fn nvdrv_take_pending_gpu_submission_ids(&mut self) -> Vec<u64> {
        self.nvdrv.take_pending_gpu_submission_ids()
    }

    /// Retire a GPU submission after its real Vulkan fence has signaled.
    /// Refresh NvDrv QueryEvent endpoints only after syncpoint min-values have
    /// advanced, so guest event waits observe actual GPU completion rather
    /// than command decoding or a merely queued submission.
    pub fn nvdrv_complete_gpu_submission(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
        submission_id: u64,
    ) -> Result<Vec<crate::nvhost_syncpoint::NvHostFence>, crate::nvhost_syncpoint::NvHostSyncpointError> {
        let completed = self.nvdrv.complete_gpu_submission(submission_id)?;
        self.refresh_nvdrv_events(process, sync_runtime);
        Ok(completed)
    }

    pub fn nvdrv_fail_gpu_submission(
        &mut self,
        submission_id: u64,
    ) -> Result<usize, NvDrvError> {
        self.nvdrv.fail_gpu_submission(submission_id)
    }

    /// The service-owned alias keeps transfer memory alive after the guest
    /// closes its original handle. The coordinator releases it only after
    /// NvDrv GPU allocations/mappings have been retired successfully.
    pub fn nvdrv_retained_transfer_memory_handle(&self) -> Option<u32> {
        self.nvdrv_transfer_memory_handle
    }

    pub fn clear_nvdrv_retained_transfer_memory_handle(&mut self) {
        self.nvdrv_transfer_memory_handle = None;
    }

    pub fn publish_input(
        &mut self,
        process: &mut GuestProcessSession,
        snapshot: &HidInputSnapshot,
    ) -> Result<(), HorizonIpcError> {
        if let Some(shared) = self.hid_shared_memory.as_mut() {
            let memory = process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?;
            shared.publish_input(memory, snapshot)?;
        }
        Ok(())
    }

    fn signal_npad_style_update_events(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
    ) {
        for event in &mut self.npad_style_update_events {
            let Some((write_handle, read_handle)) = *event else { continue; };
            // Style-update notifications are configuration edges, never
            // per-frame controller/touch samples.
            if process.handle_object(read_handle).is_err()
                || sync_runtime.signal_event(process, write_handle) != GuestSyncSvcResult::Success
            {
                if process.handle_object(write_handle).is_ok() {
                    let _ = sync_runtime.close_handle(process, write_handle);
                }
                *event = None;
            }
        }
    }

    fn acquire_npad_style_update_event(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
        npad_index: usize,
    ) -> Result<u32, HorizonIpcError> {
        let event = self.npad_style_update_events
            .get_mut(npad_index)
            .ok_or(HorizonIpcError::InvalidArgument)?;
        if let Some((write_handle, read_handle)) = *event {
            if process.handle_object(read_handle).is_ok()
                && process.handle_object(write_handle).is_ok()
            {
                // Each Acquire call returns a new handle-table alias, matching
                // Horizon's handle<copy> contract. The runtime retains the
                // anchor read handle so closing one guest copy cannot invalidate
                // the event for other consumers.
                return sync_runtime.duplicate_handle(process, read_handle)
                    .map_err(HorizonIpcError::Synchronization);
            }
            if process.handle_object(write_handle).is_ok() {
                let _ = sync_runtime.close_handle(process, write_handle);
            }
            *event = None;
        }

        let (write_handle, anchor_read_handle) = sync_runtime
            .create_event_pair(process, true)
            .map_err(HorizonIpcError::Synchronization)?;
        *event = Some((write_handle, anchor_read_handle));
        sync_runtime.duplicate_handle(process, anchor_read_handle)
            .map_err(HorizonIpcError::Synchronization)
    }

    pub fn reconcile_closed_handles(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
    ) {
        self.prune_orphaned_sessions(process);
        self.prune_orphaned_sm_services(process);
        self.prune_orphaned_shared_memories(process);
        for event in &mut self.npad_style_update_events {
            let Some((write_handle, read_handle)) = *event else { continue; };
            if process.handle_object(read_handle).is_err() {
                if process.handle_object(write_handle).is_ok() {
                    let _ = sync_runtime.close_handle(process, write_handle);
                }
                *event = None;
            }
        }
    }

    fn unmap_staged_message(
        process: &mut GuestProcessSession,
        message: &mut SmServiceMessage,
    ) {
        let Some(memory) = process.address_space_mut() else {
            // Process teardown will destroy the entire address space; there is
            // no receiver mapping left to reclaim independently.
            for transfer in &mut message.buffer_transfers {
                transfer.server_address = None;
                transfer.server_mapping_identity = None;
                transfer.server_mapping_size = None;
            }
            return;
        };
        for transfer in &mut message.buffer_transfers {
            if let (Some(address), Some(identity), Some(mapped_size)) = (
                transfer.server_address,
                transfer.server_mapping_identity,
                transfer.server_mapping_size,
            ) {
                if memory.mapped_region_identity(address, transfer.size).ok() == Some(identity) {
                    let _ = memory.unmap_ipc_staging_buffer(identity, mapped_size);
                }
            }
            transfer.server_address = None;
            transfer.server_mapping_identity = None;
            transfer.server_mapping_size = None;
        }
    }

    fn unmap_staged_connection(
        process: &mut GuestProcessSession,
        connection_id: u64,
    ) {
        if connection_id == 0 {
            return;
        }
        let mut registry = sm_service_registry_lock();
        if let Some(message) = registry.messages.iter_mut().flatten()
            .find(|message| message.connection_id == connection_id)
        {
            Self::unmap_staged_message(process, message);
        }
    }

    fn unmap_staged_port(
        process: &mut GuestProcessSession,
        port_object_id: u64,
    ) {
        if port_object_id == 0 {
            return;
        }
        let server_process_id = process.address_space_owner_process_id();
        let server_process_generation = process.process_object_generation();
        let mut registry = sm_service_registry_lock();
        let mut connection_ids = [0u64; MAXIMUM_REGISTERED_CONNECTIONS];
        let mut connection_count = 0usize;
        for connection in registry.connections.iter().flatten() {
            if connection.port_object_id == port_object_id
                && connection.server_process_id == server_process_id
                && connection.server_process_generation == server_process_generation
            {
                connection_ids[connection_count] = connection.connection_id;
                connection_count += 1;
            }
        }
        if connection_count == 0 {
            return;
        }
        for message in registry.messages.iter_mut().flatten() {
            if connection_ids[..connection_count].contains(&message.connection_id) {
                Self::unmap_staged_message(process, message);
            }
        }
    }

    fn unmap_staged_owner_connections(
        process: &mut GuestProcessSession,
    ) {
        let server_process_id = process.address_space_owner_process_id();
        let server_process_generation = process.process_object_generation();
        if server_process_id == 0 || server_process_generation == 0 {
            return;
        }
        let mut registry = sm_service_registry_lock();
        let mut connection_ids = [0u64; MAXIMUM_REGISTERED_CONNECTIONS];
        let mut connection_count = 0usize;
        for connection in registry.connections.iter().flatten() {
            if connection.server_process_id == server_process_id
                && connection.server_process_generation == server_process_generation
            {
                connection_ids[connection_count] = connection.connection_id;
                connection_count += 1;
            }
        }
        if connection_count == 0 {
            return;
        }
        for message in registry.messages.iter_mut().flatten() {
            if connection_ids[..connection_count].contains(&message.connection_id) {
                Self::unmap_staged_message(process, message);
            }
        }
    }

    fn prune_orphaned_sm_client_registrations(
        &mut self,
        process: &mut GuestProcessSession,
    ) {
        for slot in &mut self.owned_sm_services {
            let Some(owned) = *slot else { continue; };
            let client_object = GuestHandleObject::Session {
                object_id: owned.client_session_object_id,
            };
            if process.handle_object_reference_count(client_object) != 0 {
                continue;
            }

            let owner_process_id = process.address_space_owner_process_id();
            let owner_process_generation = process.process_object_generation();
            {
                let mut registry = sm_service_registry_lock();
                if let Some(index) = registry.entries.iter().position(|entry| {
                    entry.is_some_and(|registered| {
                        registered.port_object_id == owned.port_object_id
                            && registered.owner_process_id == owner_process_id
                            && registered.owner_process_generation == owner_process_generation
                    })
                }) {
                    registry.entries[index] = None;
                }
            }
            // Revoke new accepts and retire any staged request/reply state before
            // closing the owner anchor. Copied worker aliases become stale.
            Self::unmap_staged_port(process, owned.port_object_id);
            Self::close_sm_service_port_connections(owned.port_object_id);
            if process.handle_object(owned.handle).is_ok() {
                let _ = process.close_handle(owned.handle);
            }
            *slot = None;
        }
    }

    fn prune_orphaned_hid_shared_memory(&mut self, process: &GuestProcessSession) {
        let Some(shared) = self.hid_shared_memory.as_ref() else { return; };
        let object_id = shared.object_id();
        let referenced_by_session = self.sessions.iter().flatten().any(|session| {
            session.applet_resource_shared_memory_object_id == Some(object_id)
        });
        let referenced_by_handle = process.handle_object_reference_count(
            GuestHandleObject::SharedMemory { object_id },
        ) != 0;
        if !referenced_by_session && !referenced_by_handle && !shared.has_mappings() {
            self.hid_shared_memory = None;
            self.hid_shared_memory_object_id = 0;
        }
    }

    pub fn prune_orphaned_sessions(&mut self, process: &mut GuestProcessSession) {
        for slot in &mut self.sessions {
            let Some(session) = slot.as_ref().copied() else { continue; };
            let object = GuestHandleObject::Session { object_id: session.object_id };
            if process.handle_object_reference_count(object) == 0 {
                if let Some(connection_id) = session.registered_service_connection_id {
                    self.session_leases.retain(|lease| lease.object_id != session.object_id);
                    Self::close_sm_service_connection(
                        connection_id,
                        session.registered_server_side,
                    );
                }
                *slot = None;
            }
        }
        self.fsp_objects.retain(|object| self.sessions.iter().flatten()
            .any(|session| session.object_id == object.session_object_id));
        self.prune_orphaned_sm_client_registrations(process);
        self.prune_orphaned_sm_services(process);
        self.prune_orphaned_shared_memories(process);
        self.prune_orphaned_hid_shared_memory(process);
    }

    fn export_session_handle(
        &self,
        process: &GuestProcessSession,
        handle: u32,
        move_handle: bool,
    ) -> Result<SmServiceHandleTransferObject, GuestSyncSvcResult> {
        let session_index = self.session_index_for_handle(process, handle)
            .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
        let session = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .copied()
            .ok_or(GuestSyncSvcResult::InvalidHandle)?;
        if session.object_id == 0 {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }

        // An SM root session is transferable only before RegisterClient and
        // before this runtime owns any service registration. Its complete
        // domain object table is value state; process registration is re-bound
        // only when the receiver explicitly calls RegisterClient.
        if session.service == IpcServiceKind::Sm {
            if session.sm_client_process_identity.is_some()
                || session.registered_service_port_object_id.is_some()
                || session.registered_service_connection_id.is_some()
                || session.registered_server_side
                || self.owned_sm_services.iter().any(Option::is_some)
                || !self.pending_reply_and_receive.is_empty()
            {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            return Ok(SmServiceHandleTransferObject::BuiltinSmSession(session));
        }

        // NvDrv state is process-bound. Permit a move only for a sole,
        // pristine service session so the receiver can create its own empty
        // manager; never retarget open descriptors, GPU mappings or Initialize.
        if session.service == IpcServiceKind::NvDrv {
            let session_handle = GuestHandleObject::Session { object_id: session.object_id };
            let nvdrv_session_count = self.sessions.iter().flatten()
                .filter(|entry| entry.service == IpcServiceKind::NvDrv)
                .count();
            if !move_handle
                || session.domain
                || session.registered_service_port_object_id.is_some()
                || session.registered_service_connection_id.is_some()
                || session.registered_server_side
                || process.handle_object_reference_count(session_handle) != 1
                || nvdrv_session_count != 1
                || self.nvdrv.open_file_count() != 0
                || self.nvdrv.initialization().is_some()
                || self.nvdrv_transfer_memory_handle.is_some()
            {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            return Ok(SmServiceHandleTransferObject::BuiltinNvDrvSession(session));
        }

        // HID is a built-in service. A domain session carries its complete
        // object-ID table; an AppletResource child in that table references the
        // exact shared HID backing pinned below.
        if session.service == IpcServiceKind::Hid {
            if session.registered_service_port_object_id.is_some()
                || session.registered_service_connection_id.is_some()
                || session.registered_server_side
            {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            let backing = match session.applet_resource_shared_memory_object_id {
                Some(object_id) if object_id != 0 => {
                    let shared = self.hid_shared_memory.as_ref()
                        .filter(|shared| shared.object_id() == object_id)
                        .or_else(|| self.imported_shared_memories.iter()
                            .find(|shared| shared.object_id() == object_id))
                        .ok_or(GuestSyncSvcResult::InvalidHandle)?;
                    let backing = shared.export_shared_region()
                        .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
                    if backing.size() != HID_SHARED_MEMORY_SIZE {
                        return Err(GuestSyncSvcResult::InvalidHandle);
                    }
                    Some((object_id, backing))
                }
                Some(_) => return Err(GuestSyncSvcResult::InvalidHandle),
                None => {
                    if session.domain
                        && session.domain_objects.iter().flatten()
                            .any(|object| object.service == IpcServiceKind::AppletResource)
                    {
                        return Err(GuestSyncSvcResult::InvalidHandle);
                    }
                    None
                }
            };
            return Ok(SmServiceHandleTransferObject::BuiltinHidSession {
                session,
                backing,
            });
        }

        // AppletResource is a built-in, stateless service endpoint whose
        // externally visible kernel resource is its fixed HID shared-memory
        // object. Transfer the session and that exact backing as one unit.
        if session.service == IpcServiceKind::AppletResource {
            if session.domain
                || session.registered_service_port_object_id.is_some()
                || session.registered_service_connection_id.is_some()
                || session.registered_server_side
            {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            let shared_memory_object_id = session.applet_resource_shared_memory_object_id
                .filter(|object_id| *object_id != 0)
                .ok_or(GuestSyncSvcResult::InvalidHandle)?;
            let shared = self.hid_shared_memory.as_ref()
                .filter(|shared| shared.object_id() == shared_memory_object_id)
                .or_else(|| self.imported_shared_memories.iter()
                    .find(|shared| shared.object_id() == shared_memory_object_id))
                .ok_or(GuestSyncSvcResult::InvalidHandle)?;
            let backing = shared.export_shared_region()
                .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
            if backing.size() != HID_SHARED_MEMORY_SIZE {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            return Ok(SmServiceHandleTransferObject::AppletResourceSession {
                session,
                backing,
            });
        }

        if session.service != IpcServiceKind::Registered
            || (session.registered_server_side && !move_handle)
        {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        let connection_id = session.registered_service_connection_id
            .ok_or(GuestSyncSvcResult::InvalidHandle)?;
        let lease = self.session_leases.iter()
            .find(|lease| {
                lease.object_id == session.object_id
                    && lease.connection_id == connection_id
                    && lease.server_side == session.registered_server_side
            })
            .cloned()
            .ok_or(GuestSyncSvcResult::InvalidHandle)?;
        let registry = sm_service_registry_lock();
        let connection = registry.connections.iter().flatten()
            .find(|connection| connection.connection_id == connection_id)
            .ok_or(GuestSyncSvcResult::InvalidHandle)?;
        let endpoint_matches = if session.registered_server_side {
            connection.server_session_object_id == Some(session.object_id)
        } else {
            connection.client_session_object_id == session.object_id
        };
        if !endpoint_matches
            || !connection.client_open
            || !connection.server_open
            || connection.pending_request_sequence.is_some()
            || connection.in_flight_request_sequence.is_some()
            || connection.pending_reply_sequence.is_some()
            || registry.messages.iter().flatten()
                .any(|message| message.connection_id == connection_id)
            || self.pending_reply_and_receive.iter().any(|pending| {
                pending.targets[..pending.handle_count].iter().any(|target| {
                    matches!(target, PendingIpcWaitTarget::ServerSession {
                        connection_id: pending_id,
                    } if *pending_id == connection_id)
                })
            })
        {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        Ok(SmServiceHandleTransferObject::Session { session, lease })
    }

    fn import_session_handle(
        &mut self,
        process: &mut GuestProcessSession,
        session: IpcSession,
        lease: &SmServiceSessionLease,
    ) -> Result<u32, GuestSyncSvcResult> {
        if session.service != IpcServiceKind::Registered
            || session.object_id == 0
            || session.registered_service_connection_id != Some(lease.connection_id)
            || session.registered_server_side != lease.server_side
            || lease.object_id != session.object_id
        {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        let process_id = process.address_space_owner_process_id();
        let process_generation = process.process_object_generation();
        if process_id == 0 || process_generation == 0 {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        if let Some(existing) = self.sessions.iter().flatten()
            .find(|existing| existing.object_id == session.object_id)
        {
            if existing.registered_service_connection_id != session.registered_service_connection_id
                || existing.registered_server_side != session.registered_server_side
            {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            return process.insert_session_handle(session.object_id)
                .map_err(|_| GuestSyncSvcResult::OutOfHandles);
        }
        let Some(slot) = self.sessions.iter().position(Option::is_none) else {
            return Err(GuestSyncSvcResult::OutOfHandles);
        };
        self.session_leases.try_reserve(1)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;

        {
            let mut registry = sm_service_registry_lock();
            let connection = registry.connections.iter_mut().flatten()
                .find(|connection| connection.connection_id == lease.connection_id)
                .ok_or(GuestSyncSvcResult::InvalidHandle)?;
            let endpoint_matches = if session.registered_server_side {
                connection.server_session_object_id == Some(session.object_id)
                    && sm_service_session_reference_count(lease.connection_id, true) != 0
            } else {
                connection.client_session_object_id == session.object_id
                    && sm_service_session_reference_count(lease.connection_id, false) != 0
            };
            if !endpoint_matches
                || !connection.client_open
                || !connection.server_open
                || connection.pending_request_sequence.is_some()
                || connection.in_flight_request_sequence.is_some()
                || connection.pending_reply_sequence.is_some()
            {
                return Err(GuestSyncSvcResult::InvalidState);
            }
            let handle = process.insert_session_handle(session.object_id)
                .map_err(|_| GuestSyncSvcResult::OutOfHandles)?;
            if session.registered_server_side {
                connection.server_process_id = process_id;
                connection.server_process_generation = process_generation;
            }
            drop(registry);
            self.sessions[slot] = Some(session);
            self.session_leases.push(lease.clone());
            return Ok(handle);
        }
    }


    fn import_builtin_sm_session_handle(
        &mut self,
        process: &mut GuestProcessSession,
        session: IpcSession,
    ) -> Result<u32, GuestSyncSvcResult> {
        if session.service != IpcServiceKind::Sm
            || session.object_id == 0
            || session.sm_client_process_identity.is_some()
            || session.registered_service_port_object_id.is_some()
            || session.registered_service_connection_id.is_some()
            || session.registered_server_side
            || self.owned_sm_services.iter().any(Option::is_some)
        {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        if process.address_space_owner_process_id() == 0
            || process.process_object_generation() == 0
        {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        if let Some(existing) = self.sessions.iter().flatten()
            .find(|existing| existing.object_id == session.object_id)
        {
            if existing != &session {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
            return process.insert_session_handle(session.object_id)
                .map_err(|_| GuestSyncSvcResult::OutOfHandles);
        }
        let Some(slot) = self.sessions.iter().position(Option::is_none) else {
            return Err(GuestSyncSvcResult::OutOfHandles);
        };
        let handle = process.insert_session_handle(session.object_id)
            .map_err(|_| GuestSyncSvcResult::OutOfHandles)?;
        self.sessions[slot] = Some(session);
        Ok(handle)
    }

    fn import_builtin_nvdrv_session_handle(
        &mut self,
        process: &mut GuestProcessSession,
        session: IpcSession,
    ) -> Result<u32, GuestSyncSvcResult> {
        if session.service != IpcServiceKind::NvDrv
            || session.object_id == 0
            || session.domain
            || session.registered_service_port_object_id.is_some()
            || session.registered_service_connection_id.is_some()
            || session.registered_server_side
            || self.sessions.iter().flatten()
                .any(|existing| existing.service == IpcServiceKind::NvDrv)
            || self.nvdrv.open_file_count() != 0
            || self.nvdrv.initialization().is_some()
            || self.nvdrv_transfer_memory_handle.is_some()
        {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        if process.address_space_owner_process_id() == 0
            || process.process_object_generation() == 0
        {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        if self.sessions.iter().all(Option::is_some) {
            return Err(GuestSyncSvcResult::OutOfHandles);
        }
        let handle = process.insert_session_handle(session.object_id)
            .map_err(|_| GuestSyncSvcResult::OutOfHandles)?;
        let Some(slot) = self.sessions.iter().position(Option::is_none) else {
            let _ = process.close_handle(handle);
            return Err(GuestSyncSvcResult::OutOfHandles);
        };
        self.sessions[slot] = Some(session);
        Ok(handle)
    }

    fn import_builtin_hid_session_handle(
        &mut self,
        process: &mut GuestProcessSession,
        session: IpcSession,
        backing: Option<(u64, GuestMemorySharedRegion)>,
    ) -> Result<u32, GuestSyncSvcResult> {
        if session.service != IpcServiceKind::Hid
            || session.object_id == 0
            || session.registered_service_port_object_id.is_some()
            || session.registered_service_connection_id.is_some()
            || session.registered_server_side
        {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        if process.address_space_owner_process_id() == 0
            || process.process_object_generation() == 0
        {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        let has_applet_resource_domain_object = session.domain
            && session.domain_objects.iter().flatten()
                .any(|object| object.service == IpcServiceKind::AppletResource);
        match (session.applet_resource_shared_memory_object_id, backing) {
            (Some(object_id), Some((backing_id, shared_backing)))
                if object_id != 0
                    && object_id == backing_id
                    && shared_backing.size() == HID_SHARED_MEMORY_SIZE =>
            {
                self.ensure_imported_hid_shared_memory(object_id, &shared_backing)?;
            }
            (None, None) if !has_applet_resource_domain_object => {}
            _ => return Err(GuestSyncSvcResult::InvalidHandle),
        }

        if let Some(existing) = self.sessions.iter().flatten()
            .find(|existing| existing.object_id == session.object_id)
        {
            if existing != &session {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
        } else if self.sessions.iter().all(Option::is_some) {
            self.prune_orphaned_shared_memories(process);
            return Err(GuestSyncSvcResult::OutOfHandles);
        }

        let handle = match process.insert_session_handle(session.object_id) {
            Ok(handle) => handle,
            Err(_) => {
                self.prune_orphaned_shared_memories(process);
                return Err(GuestSyncSvcResult::OutOfHandles);
            }
        };
        if !self.sessions.iter().flatten()
            .any(|existing| existing.object_id == session.object_id)
        {
            let Some(slot) = self.sessions.iter().position(Option::is_none) else {
                let _ = process.close_handle(handle);
                self.prune_orphaned_shared_memories(process);
                return Err(GuestSyncSvcResult::OutOfHandles);
            };
            self.sessions[slot] = Some(session);
        }
        Ok(handle)
    }

    fn import_applet_resource_session_handle(
        &mut self,
        process: &mut GuestProcessSession,
        session: IpcSession,
        backing: &GuestMemorySharedRegion,
    ) -> Result<u32, GuestSyncSvcResult> {
        let shared_memory_object_id = session.applet_resource_shared_memory_object_id
            .filter(|object_id| *object_id != 0)
            .ok_or(GuestSyncSvcResult::InvalidHandle)?;
        if session.service != IpcServiceKind::AppletResource
            || session.object_id == 0
            || session.domain
            || session.registered_service_port_object_id.is_some()
            || session.registered_service_connection_id.is_some()
            || session.registered_server_side
            || backing.size() != HID_SHARED_MEMORY_SIZE
        {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        if process.address_space_owner_process_id() == 0
            || process.process_object_generation() == 0
        {
            return Err(GuestSyncSvcResult::InvalidState);
        }

        if let Some(existing) = self.sessions.iter().flatten()
            .find(|existing| existing.object_id == session.object_id)
        {
            if existing.service != IpcServiceKind::AppletResource
                || existing.domain
                || existing.applet_resource_shared_memory_object_id
                    != Some(shared_memory_object_id)
            {
                return Err(GuestSyncSvcResult::InvalidHandle);
            }
        } else if self.sessions.iter().all(Option::is_some) {
            return Err(GuestSyncSvcResult::OutOfHandles);
        }

        // Install/check the shared backing before publishing the session handle.
        // If handle allocation fails, the caller's rollback path prunes this
        // unreferenced receiver object.
        self.ensure_imported_hid_shared_memory(shared_memory_object_id, backing)?;
        let handle = match process.insert_session_handle(session.object_id) {
            Ok(handle) => handle,
            Err(_) => {
                self.prune_orphaned_shared_memories(process);
                return Err(GuestSyncSvcResult::OutOfHandles);
            }
        };
        if !self.sessions.iter().flatten()
            .any(|existing| existing.object_id == session.object_id)
        {
            let slot = self.sessions.iter().position(Option::is_none)
                .ok_or(GuestSyncSvcResult::OutOfHandles)?;
            self.sessions[slot] = Some(session);
        }
        Ok(handle)
    }

    fn queue_registered_sync_request(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        session_handle_raw: u64,
        message_buffer_address: u64,
        message_buffer_size_raw: u64,
        user_buffer: bool,
        sync_runtime: &mut GuestSyncRuntime,
    ) -> Option<Result<(), GuestSyncSvcResult>> {
        let handle = match u32::try_from(session_handle_raw) {
            Ok(handle) => handle,
            Err(_) => return Some(Err(GuestSyncSvcResult::InvalidHandle)),
        };
        let session_index = match self.session_index_for_handle(process, handle) {
            Ok(index) => index,
            Err(_) => return Some(Err(GuestSyncSvcResult::InvalidHandle)),
        };
        let session = match self.sessions.get(session_index).and_then(Option::as_ref) {
            Some(session) => *session,
            None => return Some(Err(GuestSyncSvcResult::InvalidHandle)),
        };
        if session.service != IpcServiceKind::Registered {
            return None;
        }
        if session.registered_server_side {
            return Some(Err(GuestSyncSvcResult::InvalidHandle));
        }
        let Some(connection_id) = session.registered_service_connection_id else {
            return Some(Err(GuestSyncSvcResult::InvalidState));
        };
        let Some(client_thread_incarnation) =
            process.thread(thread_id).map(|thread| thread.incarnation)
        else {
            return Some(Err(GuestSyncSvcResult::InvalidState));
        };
        let message_buffer_size = match usize::try_from(message_buffer_size_raw) {
            Ok(size) => size,
            Err(_) => return Some(Err(GuestSyncSvcResult::OutOfRange)),
        };
        if message_buffer_address == 0
            || message_buffer_size_raw == 0
            || message_buffer_size < HIPC_MESSAGE_SIZE
            || message_buffer_address.checked_add(message_buffer_size_raw).is_none()
            || (user_buffer && (
                message_buffer_address % PAGE_SIZE as u64 != 0
                    || message_buffer_size_raw % PAGE_SIZE as u64 != 0
            ))
        {
            return Some(Err(GuestSyncSvcResult::InvalidPointer));
        }
        let Some(memory) = process.address_space() else {
            return Some(Err(GuestSyncSvcResult::InvalidState));
        };
        if !memory.validate_read(message_buffer_address, message_buffer_size)
            || !memory.validate_write(message_buffer_address, message_buffer_size)
        {
            return Some(Err(GuestSyncSvcResult::InvalidPointer));
        }
        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        if memory.read(message_buffer_address, &mut request).is_err() {
            return Some(Err(GuestSyncSvcResult::InvalidPointer));
        }
        let Some(parsed) = parse_hipc_request(message_buffer_address, &request) else {
            return Some(Err(GuestSyncSvcResult::InvalidState));
        };
        let receive_list_minimum = match hipc_message_size_bytes(&request) {
            Some(size) => size,
            None => return Some(Err(GuestSyncSvcResult::InvalidState)),
        };
        let receive_list_offset = match hipc_receive_list_offset(
            &request, receive_list_minimum,
        ) {
            Some(offset) => offset,
            None => return Some(Err(GuestSyncSvcResult::InvalidState)),
        };
        if receive_list_offset > message_buffer_size {
            return Some(Err(GuestSyncSvcResult::InvalidPointer));
        }
        if matches!(parsed.message_type, HIPC_CMIF_CLOSE_SESSION | HIPC_TIPC_CLOSE) {
            return None;
        }
        // Buffer and event-handle descriptors are snapshotted into message-owned
        // state before the queue becomes visible to the receiver. Other handle
        // object kinds are rejected by the event exporter.
        let request_handle_transfers = match capture_ipc_handle_transfers(
            self, process, sync_runtime, &parsed,
        ) {
            Ok(transfers) => transfers,
            Err(error) => return Some(Err(error)),
        };
        let buffer_transfers = match capture_ipc_buffer_transfers(process, &parsed) {
            Ok(transfers) => transfers,
            Err(error) => return Some(Err(error)),
        };
        let client_message_buffer_identity = match memory
            .mapped_region_identity(message_buffer_address, message_buffer_size)
        {
            Ok(identity) => identity,
            Err(_) => return Some(Err(GuestSyncSvcResult::InvalidPointer)),
        };

        let client_process_id = process.address_space_owner_process_id();
        let client_process_generation = process.process_object_generation();
        if client_process_id == 0 || client_process_generation == 0 {
            return Some(Err(GuestSyncSvcResult::InvalidState));
        }
        let mut registry = sm_service_registry_lock();
        let Some(connection_slot) = registry.connections.iter().position(|entry| {
            entry.is_some_and(|connection| {
                connection.connection_id == connection_id
                    && connection.client_session_object_id == session.object_id
                    && sm_service_session_reference_count(connection_id, false) != 0
            })
        }) else {
            return Some(Err(GuestSyncSvcResult::InvalidHandle));
        };
        let connection = registry.connections[connection_slot].as_ref().copied()?;
        if !connection.client_open || !connection.server_open {
            return Some(Err(GuestSyncSvcResult::SessionClosed));
        }
        if connection.pending_request_sequence.is_some()
            || connection.in_flight_request_sequence.is_some()
            || connection.pending_reply_sequence.is_some()
        {
            return Some(Err(GuestSyncSvcResult::InvalidState));
        }
        let Some(message_slot) = registry.messages.iter().position(Option::is_none) else {
            return Some(Err(GuestSyncSvcResult::LimitReached));
        };
        let sequence = registry.next_message_sequence;
        let Some(next_sequence) = sequence.checked_add(1) else {
            return Some(Err(GuestSyncSvcResult::OutOfResource));
        };
        if sequence == 0 {
            return Some(Err(GuestSyncSvcResult::OutOfResource));
        }
        // A move consumes every sender alias as one preflighted batch only
        // after all descriptors, mappings and queue slots are validated.
        let mut moved_handles = [0u32; MAXIMUM_MOVE_HANDLES];
        let mut moved_count = 0usize;
        for transfer in request_handle_transfers.iter().filter(|transfer| transfer.move_handle) {
            moved_handles[moved_count] = transfer.source_handle;
            moved_count += 1;
        }
        let close_result = sync_runtime.close_ipc_handles_batch(
            process, &moved_handles[..moved_count],
        );
        if close_result != GuestSyncSvcResult::Success {
            return Some(Err(close_result));
        }
        registry.messages[message_slot] = Some(SmServiceMessage {
            sequence,
            connection_id,
            client_process_id,
            client_process_generation,
            client_session_object_id: session.object_id,
            client_thread_id: thread_id,
            client_thread_incarnation,
            client_message_buffer_address: message_buffer_address,
            client_message_buffer_size: message_buffer_size,
            client_message_buffer_identity,
            request,
            reply: None,
            buffer_transfers,
            reply_inline_pointer_outputs: Vec::new(),
            request_handle_transfers,
            reply_handle_transfers: Vec::new(),
        });
        registry.next_message_sequence = next_sequence;
        if let Some(entry) = registry.connections[connection_slot].as_mut() {
            // A copied client endpoint may be used by a different process
            // incarnation. Route this in-flight reply to the process that
            // actually issued this request, never to the original alias owner.
            entry.client_process_id = client_process_id;
            entry.client_process_generation = client_process_generation;
            entry.pending_request_sequence = Some(sequence);
        }
        drop(registry);
        self.prune_orphaned_sessions(process);
        Some(Ok(()))
    }

    fn queue_registered_reply(
        &mut self,
        process: &mut GuestProcessSession,
        reply_target_handle: u32,
        tls_address: u64,
        sync_runtime: &mut GuestSyncRuntime,
    ) -> Result<(), GuestSyncSvcResult> {
        let session_index = self.session_index_for_handle(process, reply_target_handle)
            .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
        let session = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .copied()
            .ok_or(GuestSyncSvcResult::InvalidHandle)?;
        if session.service != IpcServiceKind::Registered || !session.registered_server_side {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        let connection_id = session.registered_service_connection_id
            .ok_or(GuestSyncSvcResult::InvalidState)?;
        let mut reply = [0u8; HIPC_MESSAGE_SIZE];
        process.address_space().ok_or(GuestSyncSvcResult::InvalidState)?
            .read(tls_address, &mut reply)
            .map_err(|_| GuestSyncSvcResult::InvalidPointer)?;
        let word0 = read_u32(&reply, 0).ok_or(GuestSyncSvcResult::InvalidState)?;
        let word1 = read_u32(&reply, 4).ok_or(GuestSyncSvcResult::InvalidState)?;
        let pointer_count = ((word0 >> 16) & 0xF) as usize;
        let send_count = ((word0 >> 20) & 0xF) as usize;
        let receive_count = ((word0 >> 24) & 0xF) as usize;
        let exchange_count = ((word0 >> 28) & 0xF) as usize;
        let receive_static_mode = ((word1 >> 10) & 0xF) as usize;
        let raw_words = (word1 & 0x3FF) as usize;
        let has_handle_descriptor = (word1 & (1 << 31)) != 0;
        if (word0 & 0xFFFF) != u32::from(HIPC_CMIF_RESPONSE)
            || send_count != 0
            || receive_count != 0
            || exchange_count != 0
            || (receive_static_mode != 0 && receive_static_mode != 2)
            || (word1 & 0x000F_C000) != 0
            || raw_words > (HIPC_MESSAGE_SIZE - 16) / 4
        {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        // Horizon replies may carry PointerData, but not Send/Receive/Exchange
        // map buffers. Parse the complete response before transferring any
        // source handle so descriptor bounds and its ReceiveList index are known.
        let parsed_reply = parse_hipc_request(tls_address, &reply)
            .ok_or(GuestSyncSvcResult::InvalidState)?;
        if parsed_reply.message_type != HIPC_CMIF_RESPONSE
            || parsed_reply.pointer_count != pointer_count
            || parsed_reply.send_count != 0
            || parsed_reply.receive_count != 0
            || parsed_reply.exchange_count != 0
        {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        let mut copy_handles = [0u32; MAXIMUM_COPY_HANDLES];
        let mut move_handles = [0u32; MAXIMUM_MOVE_HANDLES];
        let mut copy_count = 0usize;
        let mut move_count = 0usize;
        if has_handle_descriptor {
            let header = read_u32(&reply, 8).ok_or(GuestSyncSvcResult::InvalidState)?;
            let has_pid = (header & 1) != 0;
            copy_count = ((header >> 1) & 0xF) as usize;
            move_count = ((header >> 5) & 0xF) as usize;
            if copy_count > MAXIMUM_COPY_HANDLES
                || move_count > MAXIMUM_MOVE_HANDLES
                || (header & 0xFFFF_FE00) != 0
            {
                return Err(GuestSyncSvcResult::InvalidState);
            }
            let mut offset = 12usize.checked_add(if has_pid { 8 } else { 0 })
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            for handle in copy_handles.iter_mut().take(copy_count) {
                *handle = read_u32(&reply, offset).ok_or(GuestSyncSvcResult::InvalidState)?;
                offset = offset.checked_add(4).ok_or(GuestSyncSvcResult::InvalidState)?;
            }
            for handle in move_handles.iter_mut().take(move_count) {
                *handle = read_u32(&reply, offset).ok_or(GuestSyncSvcResult::InvalidState)?;
                offset = offset.checked_add(4).ok_or(GuestSyncSvcResult::InvalidState)?;
            }
            if offset > HIPC_MESSAGE_SIZE {
                return Err(GuestSyncSvcResult::InvalidState);
            }
        }
        let reply_handle_transfers = capture_ipc_handle_values(
            self,
            process,
            sync_runtime,
            &copy_handles[..copy_count],
            &move_handles[..move_count],
        )?;

        let server_process_id = process.address_space_owner_process_id();
        let server_process_generation = process.process_object_generation();
        let mut registry = sm_service_registry_lock();
        let Some(connection_slot) = registry.connections.iter().position(|entry| {
            entry.is_some_and(|connection| {
                connection.connection_id == connection_id
                    && connection.server_process_id == server_process_id
                    && connection.server_process_generation == server_process_generation
                    && connection.server_session_object_id == Some(session.object_id)
            })
        }) else {
            return Err(GuestSyncSvcResult::InvalidHandle);
        };
        let connection = registry.connections[connection_slot]
            .as_ref().copied().ok_or(GuestSyncSvcResult::InvalidHandle)?;
        if !connection.client_open || !connection.server_open {
            drop(registry);
            Self::unmap_staged_connection(process, connection_id);
            return Err(GuestSyncSvcResult::SessionClosed);
        }
        let sequence = connection.in_flight_request_sequence
            .ok_or(GuestSyncSvcResult::InvalidState)?;
        let Some(message_slot) = registry.messages.iter().position(|entry| {
            entry.as_ref().is_some_and(|message| {
                message.sequence == sequence && message.connection_id == connection_id
            })
        }) else {
            return Err(GuestSyncSvcResult::InvalidState);
        };
        let message = registry.messages[message_slot]
            .as_mut().ok_or(GuestSyncSvcResult::InvalidState)?;
        if message.reply.is_some() {
            return Err(GuestSyncSvcResult::InvalidState);
        }

        // Horizon routes reply PointerData through the ReceiveList supplied
        // by the original client request. Types 1 and 2 pack all pointers into
        // one contiguous destination with 16-byte alignment; types 3..15 use
        // ReceiveIndex to select independent ReceiveListData entries.
        let mut inline_pointer_outputs: Vec<(usize, Vec<u8>)> = Vec::new();
        if parsed_reply.pointer_count != 0 {
            let client_word1 = read_u32(&message.request, 4)
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            let client_receive_mode = ((client_word1 >> 10) & 0xF) as usize;
            if client_receive_mode == 0 {
                return Err(GuestSyncSvcResult::InvalidPointer);
            }
            let client_message_size = hipc_message_size_bytes(&message.request)
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            let client_receive_offset = hipc_receive_list_offset(
                &message.request,
                client_message_size,
            ).ok_or(GuestSyncSvcResult::InvalidState)?;
            if client_receive_offset > message.client_message_buffer_size {
                return Err(GuestSyncSvcResult::InvalidPointer);
            }
            let reply_message_size = hipc_message_size_bytes(&reply)
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            if reply_message_size > message.client_message_buffer_size {
                return Err(GuestSyncSvcResult::InvalidPointer);
            }

            let mut seen_receive_indices = [false; MAXIMUM_RECEIVE_STATIC_BUFFERS];
            let mut pointer_outputs: Vec<(u64, Vec<u8>)> = Vec::new();
            pointer_outputs.try_reserve_exact(parsed_reply.pointer_count)
                .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
            inline_pointer_outputs.try_reserve_exact(parsed_reply.pointer_count)
                .map_err(|_| GuestSyncSvcResult::OutOfResource)?;

            let memory = process.address_space()
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            let mut total_pointer_bytes = 0usize;
            let mut packed_receive_offset = 0usize;
            for (pointer_index, pointer) in parsed_reply.pointer_buffers
                [..parsed_reply.pointer_count].iter().copied().enumerate()
            {
                pointer.address.checked_add(pointer.size)
                    .ok_or(GuestSyncSvcResult::InvalidPointer)?;
                let source_size = usize::try_from(pointer.size)
                    .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
                total_pointer_bytes = total_pointer_bytes.checked_add(source_size)
                    .ok_or(GuestSyncSvcResult::OutOfResource)?;
                if total_pointer_bytes > MAXIMUM_IPC_TRANSFER_BYTES {
                    return Err(GuestSyncSvcResult::LimitReached);
                }

                let mut data = Vec::new();
                data.try_reserve_exact(source_size)
                    .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
                data.resize(source_size, 0);
                if source_size != 0 {
                    if !memory.validate_read(pointer.address, source_size) {
                        return Err(GuestSyncSvcResult::InvalidPointer);
                    }
                    memory.read(pointer.address, &mut data)
                        .map_err(|_| GuestSyncSvcResult::InvalidPointer)?;
                }

                let client_destination = match client_receive_mode {
                    1 => {
                        // Inline ReceiveListData starts after the reply message,
                        // and every pointer output is packed at the next 16-byte
                        // boundary in the client's original command buffer.
                        let base = message.client_message_buffer_address
                            .checked_add(reply_message_size as u64)
                            .ok_or(GuestSyncSvcResult::InvalidPointer)?;
                        let current = base.checked_add(packed_receive_offset as u64)
                            .ok_or(GuestSyncSvcResult::InvalidPointer)?;
                        let destination = current.checked_add(15)
                            .ok_or(GuestSyncSvcResult::InvalidPointer)? & !15u64;
                        let relative = usize::try_from(destination
                            .checked_sub(message.client_message_buffer_address)
                            .ok_or(GuestSyncSvcResult::InvalidPointer)?)
                            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
                        let end = relative.checked_add(source_size)
                            .ok_or(GuestSyncSvcResult::OutOfResource)?;
                        if end > message.client_message_buffer_size {
                            return Err(GuestSyncSvcResult::InvalidPointer);
                        }
                        packed_receive_offset = end.checked_sub(reply_message_size)
                            .ok_or(GuestSyncSvcResult::InvalidState)?;
                        if source_size != 0 {
                            inline_pointer_outputs.push((relative, data));
                        }
                        destination
                    }
                    2 => {
                        // ReceiveIndex is ignored for a single ReceiveListData
                        // buffer; output PointerData entries share it in order.
                        let destination = message.buffer_transfers.iter()
                            .find(|transfer| {
                                transfer.kind == GuestIpcBufferDescriptorKind::ReceiveStatic
                                    && transfer.index == 0
                            })
                            .ok_or(GuestSyncSvcResult::InvalidPointer)?;
                        let relative = packed_receive_offset.checked_add(15)
                            .ok_or(GuestSyncSvcResult::OutOfResource)? & !15usize;
                        let end = relative.checked_add(source_size)
                            .ok_or(GuestSyncSvcResult::OutOfResource)?;
                        if end > destination.size {
                            return Err(GuestSyncSvcResult::InvalidPointer);
                        }
                        let server_base = destination.server_address
                            .ok_or(GuestSyncSvcResult::InvalidState)?;
                        let identity = destination.server_mapping_identity
                            .ok_or(GuestSyncSvcResult::InvalidState)?;
                        let server_address = server_base.checked_add(relative as u64)
                            .ok_or(GuestSyncSvcResult::InvalidPointer)?;
                        if memory.mapped_region_identity(server_base, destination.size).ok()
                            != Some(identity)
                            || !memory.validate_write(server_address, source_size)
                        {
                            return Err(GuestSyncSvcResult::InvalidPointer);
                        }
                        packed_receive_offset = end;
                        if source_size != 0 {
                            pointer_outputs.push((server_address, data));
                        }
                        destination.client_address.checked_add(relative as u64)
                            .ok_or(GuestSyncSvcResult::InvalidPointer)?
                    }
                    mode => {
                        let receive_index = usize::try_from(pointer.index)
                            .map_err(|_| GuestSyncSvcResult::InvalidState)?;
                        if receive_index >= mode - 2
                            || receive_index >= MAXIMUM_RECEIVE_STATIC_BUFFERS
                            || seen_receive_indices[receive_index]
                        {
                            return Err(GuestSyncSvcResult::InvalidState);
                        }
                        seen_receive_indices[receive_index] = true;
                        let destination = message.buffer_transfers.iter()
                            .find(|transfer| {
                                transfer.kind == GuestIpcBufferDescriptorKind::ReceiveStatic
                                    && transfer.index == receive_index
                            })
                            .ok_or(GuestSyncSvcResult::InvalidPointer)?;
                        if source_size > destination.size {
                            return Err(GuestSyncSvcResult::InvalidPointer);
                        }
                        let server_address = destination.server_address
                            .ok_or(GuestSyncSvcResult::InvalidState)?;
                        let identity = destination.server_mapping_identity
                            .ok_or(GuestSyncSvcResult::InvalidState)?;
                        if memory.mapped_region_identity(server_address, destination.size).ok()
                            != Some(identity)
                            || !memory.validate_write(server_address, source_size)
                        {
                            return Err(GuestSyncSvcResult::InvalidPointer);
                        }
                        if source_size != 0 {
                            pointer_outputs.push((server_address, data));
                        }
                        destination.client_address
                    }
                };

                rewrite_hipc_pointer_address(
                    &mut reply,
                    pointer_index,
                    client_destination,
                )?;
            }

            if !pointer_outputs.is_empty() {
                let mut writes: Vec<(u64, &[u8])> = Vec::new();
                writes.try_reserve_exact(pointer_outputs.len())
                    .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
                for (address, bytes) in &pointer_outputs {
                    writes.push((*address, bytes.as_slice()));
                }
                process.address_space_mut()
                    .ok_or(GuestSyncSvcResult::InvalidState)?
                    .write_batch_atomic(&writes).map_err(|error| match error {
                        MemoryError::AllocationFailure
                        | MemoryError::BudgetExceeded
                        | MemoryError::BackingBudgetExceeded => GuestSyncSvcResult::OutOfResource,
                        _ => GuestSyncSvcResult::InvalidPointer,
                    })?;
            }
        }

        // Snapshot every output staging buffer before releasing the receiver's
        // temporary mappings. The client copies these bytes back only after its
        // original mapping identity has been revalidated.
        {
            let memory = process.address_space_mut().ok_or(GuestSyncSvcResult::InvalidState)?;
            for transfer in &mut message.buffer_transfers {
                if transfer.kind.writes_client() {
                let server_address = transfer.server_address
                    .ok_or(GuestSyncSvcResult::InvalidState)?;
                let identity = transfer.server_mapping_identity
                    .ok_or(GuestSyncSvcResult::InvalidState)?;
                let mapped_size = transfer.server_mapping_size
                    .ok_or(GuestSyncSvcResult::InvalidState)?;
                let mut output = Vec::new();
                output.try_reserve_exact(transfer.size)
                    .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
                output.resize(transfer.size, 0);
                memory.read_kernel(server_address, &mut output)
                    .map_err(|_| GuestSyncSvcResult::InvalidPointer)?;
                transfer.output_data = output;
                memory.unmap_ipc_staging_buffer(identity, mapped_size)
                    .map_err(|_| GuestSyncSvcResult::InvalidState)?;
            } else if let (Some(identity), Some(mapped_size)) = (
                transfer.server_mapping_identity,
                transfer.server_mapping_size,
            ) {
                memory.unmap_ipc_staging_buffer(identity, mapped_size)
                    .map_err(|_| GuestSyncSvcResult::InvalidState)?;
            }
            transfer.server_address = None;
            transfer.server_mapping_identity = None;
                transfer.server_mapping_size = None;
            }
        }
        // Consume moved reply handles as one preflighted batch after every
        // output buffer has been captured and every temporary mapping released.
        let mut moved_handles = [0u32; MAXIMUM_MOVE_HANDLES];
        let mut moved_count = 0usize;
        for transfer in reply_handle_transfers.iter().filter(|transfer| transfer.move_handle) {
            moved_handles[moved_count] = transfer.source_handle;
            moved_count += 1;
        }
        let close_result = sync_runtime.close_ipc_handles_batch(
            process, &moved_handles[..moved_count],
        );
        if close_result != GuestSyncSvcResult::Success {
            return Err(close_result);
        }

        // The server's C descriptor configures the next ReplyAndReceive call;
        // do not expose that service-local pointer-buffer address to the client.
        if parsed_reply.receive_static_mode == 2 && parsed_reply.pointer_count != 0 {
            let raw_end = hipc_message_size_bytes(&reply)
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            let descriptor_offset = hipc_receive_list_offset(&reply, raw_end)
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            let descriptor_end = descriptor_offset.checked_add(8)
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            if descriptor_end > HIPC_MESSAGE_SIZE {
                return Err(GuestSyncSvcResult::InvalidState);
            }
            reply[descriptor_offset..descriptor_end].fill(0);
            let word1 = read_u32(&reply, 4).ok_or(GuestSyncSvcResult::InvalidState)?;
            write_u32(&mut reply, 4, word1 & !((0xF << 10) | (0x7FF << 20)));
        }
        message.reply_handle_transfers = reply_handle_transfers;
        message.reply_inline_pointer_outputs = inline_pointer_outputs;
        message.reply = Some(reply);
        registry.connections[connection_slot]
            .as_mut().ok_or(GuestSyncSvcResult::InvalidState)?
            .pending_reply_sequence = Some(sequence);
        drop(registry);
        self.prune_orphaned_sessions(process);
        Ok(())
    }

    fn try_receive_registered_request(
        &mut self,
        process: &mut GuestProcessSession,
        message_buffer_address: u64,
        connection_ids: &[u64],
        pointer_buffer: Option<GuestIpcPointerBufferRegion>,
        mut sync_runtime: Option<&mut GuestSyncRuntime>,
    ) -> Result<Option<(u32, u32)>, GuestSyncSvcResult> {
        let server_process_id = process.address_space_owner_process_id();
        let server_process_generation = process.process_object_generation();
        if server_process_id == 0 || server_process_generation == 0 {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        for (index, connection_id) in connection_ids.iter().copied().enumerate() {
            let mut registry = sm_service_registry_lock();
            let Some(connection_slot) = registry.connections.iter().position(|entry| {
                entry.is_some_and(|connection| {
                    connection.connection_id == connection_id
                        && connection.server_process_id == server_process_id
                        && connection.server_process_generation == server_process_generation
                })
            }) else {
                return Err(GuestSyncSvcResult::InvalidHandle);
            };
            let connection = registry.connections[connection_slot]
                .as_ref().copied().ok_or(GuestSyncSvcResult::InvalidHandle)?;
            if !connection.client_open || !connection.server_open
                || sm_service_session_reference_count(connection_id, true) == 0
            {
                return Ok(Some((index as u32, GuestSyncSvcResult::SessionClosed as u32)));
            }
            let Some(sequence) = connection.pending_request_sequence else {
                continue;
            };
            let Some(message_slot) = registry.messages.iter().position(|entry| {
                entry.as_ref().is_some_and(|message| {
                    message.sequence == sequence && message.connection_id == connection_id
                })
            }) else {
                return Err(GuestSyncSvcResult::InvalidState);
            };
            let request_service_ports_live = registry.messages[message_slot]
                .as_ref()
                .is_some_and(|message| {
                    ipc_handle_service_ports_are_live(
                        &message.request_handle_transfers,
                        &registry.entries,
                    )
                });
            let message = registry.messages[message_slot]
                .as_mut().ok_or(GuestSyncSvcResult::InvalidState)?;
            let mut server_request = message.request;
            let imported_handles = import_ipc_handle_transfers(
                self,
                process,
                sync_runtime.as_deref_mut(),
                &mut server_request,
                &message.request_handle_transfers,
                request_service_ports_live,
            )?;

            // Horizon's C descriptor (ReceiveListCount=2) identifies one
            // service-owned pointer buffer. Incoming PointerData payloads are
            // packed there in descriptor order at 16-byte boundaries; unlike
            // Send/Receive mappings these are not temporary staging mappings.
            let mut stage_error = None;
            {
                let memory = process.address_space_mut()
                    .ok_or(GuestSyncSvcResult::InvalidState)?;
                let mut pointer_offset = 0usize;
                for transfer in &mut message.buffer_transfers {
                    if stage_error.is_some() { break; }
                    let server_address = if transfer.kind == GuestIpcBufferDescriptorKind::Pointer {
                        let Some(pointer_buffer) = pointer_buffer else {
                            stage_error = Some(GuestSyncSvcResult::InvalidPointer);
                            break;
                        };
                        let mapping_is_current = pointer_buffer.identity.is_some_and(|identity| {
                            memory.mapped_region_identity(
                                pointer_buffer.address, pointer_buffer.size,
                            ).ok() == Some(identity)
                        });
                        if !mapping_is_current
                            || !memory.validate_read(pointer_buffer.address, pointer_buffer.size)
                            || !memory.validate_write(pointer_buffer.address, pointer_buffer.size)
                        {
                            stage_error = Some(GuestSyncSvcResult::InvalidPointer);
                            break;
                        }
                        let Some(aligned) = pointer_offset.checked_add(15)
                            .map(|value| value & !15usize) else {
                            stage_error = Some(GuestSyncSvcResult::OutOfResource);
                            break;
                        };
                        let Some(end) = aligned.checked_add(transfer.size) else {
                            stage_error = Some(GuestSyncSvcResult::OutOfResource);
                            break;
                        };
                        if end > pointer_buffer.size {
                            stage_error = Some(GuestSyncSvcResult::LimitReached);
                            break;
                        }
                        pointer_offset = end;
                        let Some(address) = pointer_buffer.address.checked_add(aligned as u64) else {
                            stage_error = Some(GuestSyncSvcResult::InvalidPointer);
                            break;
                        };
                        address
                    } else {
                        let (address, identity, mapped_size) = {
                            match memory.map_ipc_staging_buffer(
                                transfer.client_address,
                                transfer.size,
                                transfer.kind.server_permissions(),
                                &transfer.initial_data,
                            ) {
                                Ok(mapping) => mapping,
                                Err(MemoryError::AllocationFailure
                                    | MemoryError::BudgetExceeded
                                    | MemoryError::BackingBudgetExceeded) => {
                                    stage_error = Some(GuestSyncSvcResult::OutOfResource);
                                    break;
                                }
                                Err(_) => {
                                    stage_error = Some(GuestSyncSvcResult::InvalidPointer);
                                    break;
                                }
                            }
                        };
                        transfer.server_mapping_identity = Some(identity);
                        transfer.server_mapping_size = Some(mapped_size);
                        address
                    };
                    transfer.server_address = Some(server_address);
                    if let Err(error) = rewrite_hipc_descriptor_address(
                        &mut server_request, transfer, server_address,
                    ) {
                        stage_error = Some(error);
                        break;
                    }
                }
                if stage_error.is_none() {
                    let pointer_count = message.buffer_transfers.iter()
                        .filter(|transfer| transfer.kind == GuestIpcBufferDescriptorKind::Pointer)
                        .count();
                    let mut pointer_writes: Vec<(u64, &[u8])> = Vec::new();
                    if pointer_writes.try_reserve_exact(pointer_count).is_err() {
                        stage_error = Some(GuestSyncSvcResult::OutOfResource);
                    } else {
                        for transfer in message.buffer_transfers.iter()
                            .filter(|transfer| transfer.kind == GuestIpcBufferDescriptorKind::Pointer)
                        {
                            if let Some(address) = transfer.server_address {
                                pointer_writes.push((address, transfer.initial_data.as_slice()));
                            } else {
                                stage_error = Some(GuestSyncSvcResult::InvalidState);
                                break;
                            }
                        }
                        if stage_error.is_none() && !pointer_writes.is_empty()
                            && memory.write_batch_atomic(&pointer_writes).is_err()
                        {
                            stage_error = Some(GuestSyncSvcResult::InvalidPointer);
                        }
                    }
                }
                if stage_error.is_none()
                    && memory.write(message_buffer_address, &server_request).is_err()
                {
                    stage_error = Some(GuestSyncSvcResult::InvalidPointer);
                }
                if stage_error.is_some() {
                    for transfer in &mut message.buffer_transfers {
                        if transfer.kind != GuestIpcBufferDescriptorKind::Pointer {
                            if let (Some(identity), Some(mapped_size)) = (
                                transfer.server_mapping_identity, transfer.server_mapping_size,
                            ) {
                                let _ = memory.unmap_ipc_staging_buffer(identity, mapped_size);
                            }
                        }
                        transfer.server_address = None;
                        transfer.server_mapping_identity = None;
                        transfer.server_mapping_size = None;
                    }
                }
            }
            if let Some(error) = stage_error {
                drop(registry);
                rollback_imported_ipc_handles(
                    self, process, sync_runtime.as_deref_mut(), &imported_handles,
                );
                return Err(error);
            }

            let entry = registry.connections[connection_slot]
                .as_mut().ok_or(GuestSyncSvcResult::InvalidState)?;
            entry.pending_request_sequence = None;
            entry.in_flight_request_sequence = Some(sequence);
            return Ok(Some((index as u32, GuestSyncSvcResult::Success as u32)));
        }
        Ok(None)
    }

    fn reply_and_receive(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        context: &mut GuestSvcContext,
        sync_runtime: &mut GuestSyncRuntime,
    ) -> GuestSvcResult {
        let message_buffer_address = match process.thread_local_region(thread_id)
            .and_then(|address| address.checked_add(TLS_IPC_BUFFER_OFFSET))
        {
            Some(address) => address,
            None => {
                context.x[0] = GuestSyncSvcResult::InvalidState as u64;
                return GuestSvcResult {
                    disposition: GuestSvcDisposition::Handled,
                    svc_number: SVC_REPLY_AND_RECEIVE,
                };
            }
        };
        let handles_pointer = context.x[1];
        let handle_count = context.x[2];
        let reply_target = context.x[3];
        let timeout_ns = context.x[4];
        self.reply_and_receive_impl(
            process,
            thread_id,
            context,
            SVC_REPLY_AND_RECEIVE,
            message_buffer_address,
            HIPC_MESSAGE_SIZE as u64,
            handles_pointer,
            handle_count,
            reply_target,
            timeout_ns,
            sync_runtime,
        )
    }

    fn reply_and_receive_with_user_buffer(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        context: &mut GuestSvcContext,
        sync_runtime: &mut GuestSyncRuntime,
    ) -> GuestSvcResult {
        let message_buffer_address = context.x[1];
        let message_buffer_size = context.x[2];
        let handles_pointer = context.x[3];
        let handle_count = context.x[4];
        let reply_target = context.x[5];
        let timeout_ns = context.x[6];
        self.reply_and_receive_impl(
            process,
            thread_id,
            context,
            SVC_REPLY_AND_RECEIVE_WITH_USER_BUFFER,
            message_buffer_address,
            message_buffer_size,
            handles_pointer,
            handle_count,
            reply_target,
            timeout_ns,
            sync_runtime,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn reply_and_receive_impl(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        context: &mut GuestSvcContext,
        svc_number: u32,
        message_buffer_address: u64,
        message_buffer_size_raw: u64,
        handles_pointer: u64,
        handle_count_raw: u64,
        reply_target_raw: u64,
        timeout_ns: u64,
        sync_runtime: &mut GuestSyncRuntime,
    ) -> GuestSvcResult {
        let message_buffer_size = match usize::try_from(message_buffer_size_raw) {
            Ok(size) => size,
            Err(_) => {
                context.x[0] = GuestSyncSvcResult::OutOfRange as u64;
                return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
            }
        };
        let user_buffer = svc_number == SVC_REPLY_AND_RECEIVE_WITH_USER_BUFFER;
        if message_buffer_size_raw == 0
            || message_buffer_size < HIPC_MESSAGE_SIZE
            || message_buffer_address.checked_add(message_buffer_size_raw).is_none()
            || (user_buffer && (
                message_buffer_address % PAGE_SIZE as u64 != 0
                    || message_buffer_size_raw % PAGE_SIZE as u64 != 0
            ))
        {
            context.x[0] = GuestSyncSvcResult::InvalidPointer as u64;
            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
        }
        let mapped_buffer_size = if user_buffer {
            message_buffer_size
        } else {
            HIPC_MESSAGE_SIZE
        };
        let message_buffer_identity = match process.address_space().and_then(|memory| {
            (memory.validate_read(message_buffer_address, mapped_buffer_size)
                && memory.validate_write(message_buffer_address, mapped_buffer_size))
                .then(|| memory.mapped_region_identity(message_buffer_address, mapped_buffer_size).ok())
                .flatten()
        }) {
            Some(identity) => identity,
            None => {
                context.x[0] = GuestSyncSvcResult::InvalidPointer as u64;
                return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
            }
        };
        let handles_pointer = handles_pointer;
        let handle_count = match u32::try_from(handle_count_raw) {
            Ok(count) => count as usize,
            Err(_) => {
                context.x[0] = GuestSyncSvcResult::OutOfRange as u64;
                return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
            }
        };
        if handle_count == 0 || handle_count > MAXIMUM_SESSIONS {
            context.x[0] = GuestSyncSvcResult::OutOfRange as u64;
            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
        }
        let handle_bytes = match handle_count.checked_mul(core::mem::size_of::<u32>()) {
            Some(bytes) => bytes,
            None => {
                context.x[0] = GuestSyncSvcResult::OutOfRange as u64;
                return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
            }
        };
        if handles_pointer == 0 || process.address_space().is_none_or(|memory| {
            !memory.validate_read(handles_pointer, handle_bytes)
        }) {
            context.x[0] = GuestSyncSvcResult::InvalidPointer as u64;
            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
        }
        let mut handles = [0u32; MAXIMUM_SESSIONS];
        let mut handle_bytes_buffer = [0u8; MAXIMUM_SESSIONS * 4];
        if process.address_space().is_none_or(|memory| {
            memory.read(handles_pointer, &mut handle_bytes_buffer[..handle_bytes]).is_err()
        }) {
            context.x[0] = GuestSyncSvcResult::InvalidPointer as u64;
            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
        }

        let mut targets = [PendingIpcWaitTarget::Empty; MAXIMUM_SESSIONS];
        for index in 0..handle_count {
            handles[index] = read_u32(&handle_bytes_buffer, index * 4).unwrap_or(0);
            let object = match process.handle_object(handles[index]) {
                Ok(object) => object,
                Err(_) => {
                    context.x[0] = GuestSyncSvcResult::InvalidHandle as u64;
                    return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                }
            };
            match object {
                GuestHandleObject::Session { .. } => {
                    let session_index = match self.session_index_for_handle(process, handles[index]) {
                        Ok(index) => index,
                        Err(_) => {
                            context.x[0] = GuestSyncSvcResult::InvalidHandle as u64;
                            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                        }
                    };
                    let Some(session) = self.sessions.get(session_index).and_then(Option::as_ref) else {
                        context.x[0] = GuestSyncSvcResult::InvalidHandle as u64;
                        return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                    };
                    if session.service != IpcServiceKind::Registered || !session.registered_server_side {
                        context.x[0] = GuestSyncSvcResult::InvalidHandle as u64;
                        return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                    }
                    let Some(connection_id) = session.registered_service_connection_id else {
                        context.x[0] = GuestSyncSvcResult::InvalidState as u64;
                        return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                    };
                    let target = PendingIpcWaitTarget::ServerSession { connection_id };
                    if targets[..index].contains(&target) {
                        context.x[0] = GuestSyncSvcResult::InvalidHandle as u64;
                        return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                    }
                    targets[index] = target;
                }
                GuestHandleObject::ServicePort { object_id: port_object_id } => {
                    if !sm_service_port_is_live(port_object_id) {
                        context.x[0] = GuestSyncSvcResult::InvalidHandle as u64;
                        return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                    }
                    let target = PendingIpcWaitTarget::ServicePort { port_object_id };
                    if targets[..index].contains(&target) {
                        context.x[0] = GuestSyncSvcResult::InvalidHandle as u64;
                        return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                    }
                    targets[index] = target;
                }
                _ => {
                    context.x[0] = GuestSyncSvcResult::InvalidHandle as u64;
                    return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                }
            }
        }

        let reply_target = match u32::try_from(reply_target_raw) {
            Ok(handle) => handle,
            Err(_) => {
                context.x[0] = GuestSyncSvcResult::InvalidHandle as u64;
                return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
            }
        };
        let pointer_buffer = match read_server_pointer_buffer(
            process, message_buffer_address,
        ) {
            Ok(pointer_buffer) => pointer_buffer,
            // With no reply target, TLS is not necessarily a prepared
            // response yet (for example, the first wait on a service port).
            // An unparseable/empty TLS buffer therefore means there is no
            // receive-side PointerData buffer configured. If a request later
            // carries PointerData, try_receive_registered_request still
            // rejects it unless a valid buffer was supplied.
            Err(GuestSyncSvcResult::InvalidState) if reply_target == 0 => None,
            Err(error) => {
                context.x[0] = error as u32 as u64;
                return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
            }
        };
        if reply_target != 0 {
            if let Err(result) = self.queue_registered_reply(
                process, reply_target, message_buffer_address, sync_runtime,
            ) {
                context.x[0] = result as u32 as u64;
                return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
            }
        }

        for (handle_index, target) in targets[..handle_count].iter().copied().enumerate() {
            match target {
                PendingIpcWaitTarget::Empty => {}
                PendingIpcWaitTarget::ServerSession { connection_id } => {
                    match self.try_receive_registered_request(
                        process,
                        message_buffer_address,
                        &[connection_id],
                        pointer_buffer,
                        Some(sync_runtime),
                    ) {
                        Ok(Some((_, result))) => {
                            context.x[0] = u64::from(result);
                            context.x[1] = handle_index as u64;
                            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                        }
                        Err(result) => {
                            context.x[0] = result as u32 as u64;
                            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                        }
                        Ok(None) => {}
                    }
                }
                PendingIpcWaitTarget::ServicePort { port_object_id } => {
                    let registry = sm_service_registry_lock();
                    let pending = registry.connections.iter().flatten().any(|connection| {
                        connection.port_object_id == port_object_id
                            && connection.client_open
                            && connection.server_open
                            && connection.server_session_object_id.is_none()
                    });
                    if pending {
                        context.x[0] = GuestSyncSvcResult::Success as u64;
                        context.x[1] = handle_index as u64;
                        return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
                    }
                }
            }
        }

        if timeout_ns == 0 {
            context.x[0] = GuestSyncSvcResult::TimedOut as u64;
            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
        }
        let Some(thread) = process.thread(thread_id) else {
            context.x[0] = GuestSyncSvcResult::InvalidState as u64;
            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
        };
        // A completed wakeup is acknowledged before the scheduler resumes
        // the guest thread. That thread may re-enter ReplyAndReceive before
        // peek_ipc_completion gets another opportunity to reap its old wait
        // record. Drop records whose thread is no longer blocked (or whose
        // thread ID now names a different incarnation) before duplicate-wait
        // validation, otherwise a legitimate second wait is rejected as
        // InvalidState.
        self.pending_reply_and_receive.retain(|wait| {
            process.thread(wait.thread_id).is_some_and(|thread| {
                thread.incarnation == wait.thread_incarnation
                    && thread.state == crate::guest_process::GuestThreadState::Blocked
            })
        });
        if self.pending_reply_and_receive.iter().any(|wait| {
            wait.thread_id == thread_id
                || wait.targets[..wait.handle_count]
                    .iter().any(|target| targets[..handle_count].contains(target))
        }) {
            context.x[0] = GuestSyncSvcResult::InvalidState as u64;
            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
        }
        if self.pending_reply_and_receive.len() >= MAXIMUM_SESSIONS
            || self.pending_reply_and_receive.try_reserve(1).is_err()
        {
            context.x[0] = GuestSyncSvcResult::OutOfResource as u64;
            return GuestSvcResult { disposition: GuestSvcDisposition::Handled, svc_number };
        }
        let deadline = if timeout_ns == u64::MAX {
            None
        } else {
            Instant::now().checked_add(Duration::from_nanos(timeout_ns))
        };
        self.pending_reply_and_receive.push(PendingReplyAndReceive {
            thread_id,
            thread_incarnation: thread.incarnation,
            message_buffer_address,
            message_buffer_size,
            message_buffer_identity,
            targets,
            handle_count,
            pointer_buffer,
            deadline,
        });
        context.x[0] = GuestSyncSvcResult::Success as u64;
        GuestSvcResult { disposition: GuestSvcDisposition::Blocked, svc_number }
    }

    fn queue_ipc_wakeup(
        &mut self,
        thread_id: u64,
        thread_incarnation: u64,
        result: u32,
        handle_index: Option<u32>,
        connection_id: u64,
        message_sequence: Option<u64>,
        kind: GuestIpcWakeKind,
    ) -> bool {
        if self.pending_ipc_wakeups.try_reserve(1).is_err() {
            return false;
        }
        let sequence = self.next_ipc_wakeup_sequence;
        let Some(next_sequence) = sequence.checked_add(1) else {
            return false;
        };
        if sequence == 0 {
            return false;
        }
        self.next_ipc_wakeup_sequence = next_sequence;
        self.pending_ipc_wakeups.push_back(PendingIpcWake {
            completion: GuestIpcCompletion {
                sequence,
                thread_id,
                thread_incarnation,
                result,
                handle_index,
            },
            connection_id,
            message_sequence,
            kind,
        });
        true
    }

    /// Peek an IPC wakeup after materializing its message into the blocked
    /// thread's TLS. The scheduler acknowledges it only after ready-queue
    /// admission succeeds, so allocation failure cannot strand the thread.
    pub fn peek_ipc_completion(
        &mut self,
        process: &mut GuestProcessSession,
    ) -> Option<GuestIpcCompletion> {
        self.peek_ipc_completion_impl(process, None)
    }

    pub(crate) fn peek_ipc_completion_with_sync(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
    ) -> Option<GuestIpcCompletion> {
        self.peek_ipc_completion_impl(process, Some(sync_runtime))
    }

    fn peek_ipc_completion_impl(
        &mut self,
        process: &mut GuestProcessSession,
        mut sync_runtime: Option<&mut GuestSyncRuntime>,
    ) -> Option<GuestIpcCompletion> {
        if let Some(wakeup) = self.pending_ipc_wakeups.front() {
            return Some(wakeup.completion);
        }
        let process_id = process.address_space_owner_process_id();
        let process_generation = process.process_object_generation();
        if process_id == 0 || process_generation == 0 {
            return None;
        }

        // Client side: a server has completed the request, or the server
        // endpoint closed while this client was blocked in SendSyncRequest.
        {
            let registry = sm_service_registry_lock();
            for connection_slot in 0..registry.connections.len() {
                let Some(connection) = registry.connections[connection_slot] else { continue; };
                if connection.client_process_id != process_id
                    || connection.client_process_generation != process_generation
                {
                    continue;
                }
                let sequence = connection.pending_reply_sequence
                    .or_else(|| (!connection.server_open).then_some(
                        connection.in_flight_request_sequence
                            .or(connection.pending_request_sequence)
                    ).flatten());
                let Some(message_sequence) = sequence else { continue; };
                let Some(message_slot) = registry.messages.iter().position(|entry| {
                    entry.as_ref().is_some_and(|message| {
                        message.sequence == message_sequence
                            && message.connection_id == connection.connection_id
                            && message.client_process_id == process_id
                            && message.client_process_generation == process_generation
                    })
                }) else { continue; };
                let message = registry.messages[message_slot].as_ref()?;
                let Some(thread) = process.thread(message.client_thread_id) else { continue; };
                if thread.incarnation != message.client_thread_incarnation
                    || thread.state != crate::guest_process::GuestThreadState::Blocked
                {
                    continue;
                }
                let closed = !connection.client_open
                    || (!connection.server_open && connection.pending_reply_sequence.is_none());
                let mut result = if closed {
                    GuestSyncSvcResult::SessionClosed as u32
                } else {
                    GuestSyncSvcResult::Success as u32
                };
                if !closed {
                    let Some(reply) = message.reply else { continue; };
                    let outputs_valid = process.address_space().is_some_and(|memory| {
                        memory.mapped_region_identity(
                            message.client_message_buffer_address,
                            message.client_message_buffer_size,
                        ).ok() == Some(message.client_message_buffer_identity)
                            && memory.validate_write(
                                message.client_message_buffer_address,
                                message.client_message_buffer_size,
                            )
                            && message.reply_inline_pointer_outputs.iter().all(|(offset, data)| {
                                offset.checked_add(data.len()).is_some_and(|end| {
                                    end <= message.client_message_buffer_size
                                        && message.client_message_buffer_address
                                            .checked_add(*offset as u64)
                                            .is_some_and(|address| {
                                                memory.validate_write(address, data.len())
                                            })
                                })
                            })
                            && message.buffer_transfers.iter().all(|transfer| {
                                if !transfer.kind.writes_client() {
                                    return true;
                                }
                                transfer.output_data.len() == transfer.size
                                    && memory.mapped_region_identity(
                                        transfer.client_address,
                                        transfer.size,
                                    ).ok() == Some(transfer.client_mapping_identity)
                                    && memory.validate_write(transfer.client_address, transfer.size)
                            })
                    });
                    if !outputs_valid {
                        result = GuestSyncSvcResult::InvalidPointer as u32;
                    } else if self.pending_ipc_wakeups.try_reserve(1).is_err()
                        || self.next_ipc_wakeup_sequence == 0
                        || self.next_ipc_wakeup_sequence.checked_add(1).is_none()
                    {
                        // Reserve the wakeup before importing handles or
                        // changing guest memory. A retry cannot duplicate
                        // receiver handles or replay a committed copy-back.
                        return None;
                    } else {
                        let output_count = message.buffer_transfers.iter()
                            .filter(|transfer| transfer.kind.writes_client())
                            .count();
                        let write_count = output_count.checked_add(1);
                        let mut copyback_writes: Vec<(u64, &[u8])> = Vec::new();
                        let mut inline_reply_buffer: Option<Vec<u8>> = None;
                        if write_count.is_none()
                            || copyback_writes.try_reserve_exact(write_count.unwrap_or(0)).is_err()
                        {
                            result = GuestSyncSvcResult::OutOfResource as u32;
                        } else {
                            let reply_service_ports_live = ipc_handle_service_ports_are_live(
                                &message.reply_handle_transfers,
                                &registry.entries,
                            );
                            let mut client_reply = reply;
                            let imported_reply_handles = match import_ipc_handle_transfers(
                                self,
                                process,
                                sync_runtime.as_deref_mut(),
                                &mut client_reply,
                                &message.reply_handle_transfers,
                                reply_service_ports_live,
                            ) {
                                Ok(handles) => handles,
                                Err(error) => {
                                    result = error as u32;
                                    Vec::new()
                                }
                            };
                            if result == GuestSyncSvcResult::Success as u32 {
                                for transfer in &message.buffer_transfers {
                                    if transfer.kind.writes_client() {
                                        copyback_writes.push((
                                            transfer.client_address,
                                            &transfer.output_data,
                                        ));
                                    }
                                }
                                let mut combined_reply_len = HIPC_MESSAGE_SIZE;
                                for (offset, data) in &message.reply_inline_pointer_outputs {
                                    let Some(end) = offset.checked_add(data.len()) else {
                                        result = GuestSyncSvcResult::OutOfResource as u32;
                                        break;
                                    };
                                    combined_reply_len = combined_reply_len.max(end);
                                }
                                if result == GuestSyncSvcResult::Success as u32
                                    && !message.reply_inline_pointer_outputs.is_empty()
                                {
                                    if combined_reply_len > message.client_message_buffer_size {
                                        result = GuestSyncSvcResult::InvalidPointer as u32;
                                    } else {
                                        let mut combined = Vec::new();
                                        if combined.try_reserve_exact(combined_reply_len).is_err() {
                                            result = GuestSyncSvcResult::OutOfResource as u32;
                                        } else {
                                            combined.resize(combined_reply_len, 0);
                                            let read_result = process.address_space()
                                                .ok_or(GuestSyncSvcResult::InvalidState)
                                                .and_then(|memory| {
                                                    memory.read(
                                                        message.client_message_buffer_address,
                                                        &mut combined,
                                                    ).map_err(|_| GuestSyncSvcResult::InvalidPointer)
                                                });
                                            match read_result {
                                                Ok(()) => {
                                                    combined[..HIPC_MESSAGE_SIZE]
                                                        .copy_from_slice(&client_reply);
                                                    for (offset, data) in
                                                        &message.reply_inline_pointer_outputs
                                                    {
                                                        let end = offset + data.len();
                                                        combined[*offset..end].copy_from_slice(data);
                                                    }
                                                    inline_reply_buffer = Some(combined);
                                                }
                                                Err(error) => result = error as u32,
                                            }
                                        }
                                    }
                                }
                                if result == GuestSyncSvcResult::Success as u32 {
                                    let reply_bytes: &[u8] = inline_reply_buffer
                                        .as_deref()
                                        .unwrap_or(&client_reply);
                                    copyback_writes.push((
                                        message.client_message_buffer_address,
                                        reply_bytes,
                                    ));
                                    let write_result = process.address_space_mut()
                                        .map(|memory| memory.write_batch_atomic(&copyback_writes));
                                    match write_result {
                                        Some(Ok(())) => {}
                                        Some(Err(MemoryError::AllocationFailure
                                            | MemoryError::BudgetExceeded
                                            | MemoryError::BackingBudgetExceeded)) => {
                                            result = GuestSyncSvcResult::OutOfResource as u32;
                                        }
                                        Some(Err(_)) => {
                                            result = GuestSyncSvcResult::InvalidPointer as u32;
                                        }
                                        None => {
                                            result = GuestSyncSvcResult::InvalidState as u32;
                                        }
                                    }
                                }
                                if result != GuestSyncSvcResult::Success as u32 {
                                    rollback_imported_ipc_handles(
                                        self,
                                        process,
                                        sync_runtime.as_deref_mut(),
                                        &imported_reply_handles,
                                    );
                                }
                            }
                        }
                    }
                }
                let queued = self.queue_ipc_wakeup(
                    message.client_thread_id,
                    message.client_thread_incarnation,
                    result,
                    None,
                    connection.connection_id,
                    Some(message_sequence),
                    if closed { GuestIpcWakeKind::ClientClosed } else { GuestIpcWakeKind::ClientReply },
                );
                if queued {
                    return self.pending_ipc_wakeups.front().map(|wake| wake.completion);
                }
                return None;
            }
        }

        // Server side: resolve the first signaled endpoint in the original
        // ReplyAndReceive handle-array order, or complete a finite timeout.
        let now = Instant::now();
        let mut wait_index = 0usize;
        while wait_index < self.pending_reply_and_receive.len() {
            let wait = self.pending_reply_and_receive[wait_index];
            let thread_is_waiting = process.thread(wait.thread_id).is_some_and(|thread| {
                thread.incarnation == wait.thread_incarnation
                    && thread.state == crate::guest_process::GuestThreadState::Blocked
            });
            if !thread_is_waiting {
                self.pending_reply_and_receive.remove(wait_index);
                continue;
            }
            let mut ready: Option<(u32, u32, u64, Option<u64>, GuestIpcWakeKind)> = None;
            for (handle_index, target) in
                wait.targets[..wait.handle_count].iter().copied().enumerate()
            {
                match target {
                    PendingIpcWaitTarget::Empty => continue,
                    PendingIpcWaitTarget::ServicePort { port_object_id } => {
                        let (registered, pending_connection) = {
                            let registry = sm_service_registry_lock();
                            let registered = registry.entries.iter().flatten()
                                .any(|entry| entry.port_object_id == port_object_id);
                            let pending_connection = registry.connections.iter().flatten()
                                .any(|connection| {
                                    connection.port_object_id == port_object_id
                                        && connection.client_open
                                        && connection.server_open
                                        && connection.server_session_object_id.is_none()
                                });
                            (registered, pending_connection)
                        };
                        if !registered {
                            ready = Some((
                                handle_index as u32,
                                GuestSyncSvcResult::InvalidHandle as u32,
                                0,
                                None,
                                GuestIpcWakeKind::ServerClosed,
                            ));
                            break;
                        }
                        if pending_connection {
                            ready = Some((
                                handle_index as u32,
                                GuestSyncSvcResult::Success as u32,
                                0,
                                None,
                                GuestIpcWakeKind::ServerAccept,
                            ));
                            break;
                        }
                    }
                    PendingIpcWaitTarget::ServerSession { connection_id } => {
                        let connection = {
                            let registry = sm_service_registry_lock();
                            registry.connections.iter().flatten()
                                .find(|connection| {
                                    connection.connection_id == connection_id
                                        && connection.server_process_id == process_id
                                        && connection.server_process_generation == process_generation
                                }).copied()
                        };
                        let Some(connection) = connection else {
                            ready = Some((
                                handle_index as u32,
                                GuestSyncSvcResult::InvalidHandle as u32,
                                connection_id,
                                None,
                                GuestIpcWakeKind::ServerClosed,
                            ));
                            break;
                        };
                        if !connection.client_open || !connection.server_open {
                            Self::unmap_staged_connection(process, connection_id);
                            ready = Some((
                                handle_index as u32,
                                GuestSyncSvcResult::SessionClosed as u32,
                                connection_id,
                                connection.in_flight_request_sequence
                                    .or(connection.pending_request_sequence),
                                GuestIpcWakeKind::ServerClosed,
                            ));
                            break;
                        }
                        if connection.pending_request_sequence.is_none() {
                            continue;
                        }
                        let buffer_identity_is_current = process.address_space()
                            .and_then(|memory| memory.mapped_region_identity(
                                wait.message_buffer_address,
                                wait.message_buffer_size,
                            ).ok())
                            == Some(wait.message_buffer_identity);
                        let receive_result = if buffer_identity_is_current {
                            self.try_receive_registered_request(
                                process,
                                wait.message_buffer_address,
                                &[connection_id],
                                wait.pointer_buffer,
                                sync_runtime.as_deref_mut(),
                            )
                        } else {
                            Err(GuestSyncSvcResult::InvalidPointer)
                        };
                        match receive_result {
                            Ok(Some((_, result))) => {
                                let message_sequence = {
                                    let registry = sm_service_registry_lock();
                                    registry.connections.iter().flatten()
                                        .find(|entry| entry.connection_id == connection_id)
                                        .and_then(|entry| entry.in_flight_request_sequence)
                                };
                                ready = Some((
                                    handle_index as u32,
                                    result,
                                    connection_id,
                                    message_sequence,
                                    GuestIpcWakeKind::ServerRequest,
                                ));
                                break;
                            }
                            Err(result) => {
                                ready = Some((
                                    handle_index as u32,
                                    result as u32,
                                    connection_id,
                                    None,
                                    GuestIpcWakeKind::ServerRequest,
                                ));
                                break;
                            }
                            Ok(None) => {}
                        }
                    }
                }
            }
            if ready.is_none() && wait.deadline.is_some_and(|deadline| deadline <= now) {
                ready = Some((
                    u32::MAX,
                    GuestSyncSvcResult::TimedOut as u32,
                    0,
                    None,
                    GuestIpcWakeKind::ServerTimeout,
                ));
            }
            if let Some((index, result, connection_id, message_sequence, kind)) = ready {
                if self.queue_ipc_wakeup(
                    wait.thread_id,
                    wait.thread_incarnation,
                    result,
                    (kind != GuestIpcWakeKind::ServerTimeout).then_some(index),
                    connection_id,
                    message_sequence,
                    kind,
                ) {
                    self.pending_reply_and_receive.remove(wait_index);
                    return self.pending_ipc_wakeups.front().map(|wake| wake.completion);
                }
                return None;
            }
            wait_index += 1;
        }
        None
    }

    pub fn acknowledge_ipc_completion(&mut self, sequence: u64) -> bool {
        let Some(front) = self.pending_ipc_wakeups.front().copied() else { return false; };
        if front.completion.sequence != sequence {
            return false;
        }
        let Some(wakeup) = self.pending_ipc_wakeups.pop_front() else { return false; };
        let remove_message = match wakeup.kind {
            GuestIpcWakeKind::ClientReply | GuestIpcWakeKind::ServerClosed => true,
            GuestIpcWakeKind::ClientClosed => {
                let registry = sm_service_registry_lock();
                registry.connections.iter().flatten()
                    .find(|connection| connection.connection_id == wakeup.connection_id)
                    .is_none_or(|connection| !connection.server_open)
            }
            GuestIpcWakeKind::ServerRequest
            | GuestIpcWakeKind::ServerAccept
            | GuestIpcWakeKind::ServerTimeout => false,
        };
        if remove_message && wakeup.connection_id != 0 {
            let mut registry = sm_service_registry_lock();
            if let Some(message_sequence) = wakeup.message_sequence {
                if let Some(connection) = registry.connections.iter_mut().flatten()
                    .find(|connection| connection.connection_id == wakeup.connection_id)
                {
                    if connection.pending_request_sequence == Some(message_sequence) {
                        connection.pending_request_sequence = None;
                    }
                    if connection.in_flight_request_sequence == Some(message_sequence) {
                        connection.in_flight_request_sequence = None;
                    }
                    if connection.pending_reply_sequence == Some(message_sequence) {
                        connection.pending_reply_sequence = None;
                    }
                }
                if let Some(slot) = registry.messages.iter_mut()
                    .find(|slot| slot.as_ref().is_some_and(|message| {
                        message.sequence == message_sequence
                            && message.connection_id == wakeup.connection_id
                    }))
                {
                    *slot = None;
                }
                let both_closed = registry.connections.iter()
                    .position(|entry| entry.is_some_and(|connection| {
                        connection.connection_id == wakeup.connection_id
                            && !connection.client_open && !connection.server_open
                    }));
                if let Some(index) = both_closed {
                    if !registry.messages.iter().flatten()
                        .any(|message| message.connection_id == wakeup.connection_id)
                    {
                        registry.connections[index] = None;
                    }
                }
            }
        }
        true
    }

    pub fn dispatch_svc(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        svc_number: u32,
        context: &mut GuestSvcContext,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
    ) -> Option<GuestSvcResult> {
        if svc_number == SVC_REPLY_AND_RECEIVE {
            return Some(self.reply_and_receive(process, thread_id, context, sync_runtime));
        }
        if svc_number == SVC_REPLY_AND_RECEIVE_WITH_USER_BUFFER {
            return Some(self.reply_and_receive_with_user_buffer(
                process, thread_id, context, sync_runtime,
            ));
        }

        if svc_number == SVC_SEND_SYNC_REQUEST {
            let Some(message_buffer_address) = process.thread_local_region(thread_id)
                .and_then(|address| address.checked_add(TLS_IPC_BUFFER_OFFSET))
            else {
                context.x[0] = GuestSyncSvcResult::InvalidState as u32 as u64;
                return Some(GuestSvcResult {
                    disposition: GuestSvcDisposition::Handled,
                    svc_number,
                });
            };
            if let Some(result) = self.queue_registered_sync_request(
                process,
                thread_id,
                context.x[0],
                message_buffer_address,
                HIPC_MESSAGE_SIZE as u64,
                false,
                sync_runtime,
            ) {
                match result {
                    Ok(()) => {
                        context.x[0] = GuestSyncSvcResult::Success as u32 as u64;
                        return Some(GuestSvcResult {
                            disposition: GuestSvcDisposition::Blocked,
                            svc_number,
                        });
                    }
                    Err(code) => {
                        context.x[0] = code as u32 as u64;
                        return Some(GuestSvcResult {
                            disposition: GuestSvcDisposition::Handled,
                            svc_number,
                        });
                    }
                }
            }
        }

        if svc_number == SVC_SEND_SYNC_REQUEST_WITH_USER_BUFFER {
            if let Some(result) = self.queue_registered_sync_request(
                process,
                thread_id,
                context.x[2],
                context.x[0],
                context.x[1],
                true,
                sync_runtime,
            ) {
                match result {
                    Ok(()) => {
                        context.x[0] = GuestSyncSvcResult::Success as u32 as u64;
                        return Some(GuestSvcResult {
                            disposition: GuestSvcDisposition::Blocked,
                            svc_number,
                        });
                    }
                    Err(code) => {
                        context.x[0] = code as u32 as u64;
                        return Some(GuestSvcResult {
                            disposition: GuestSvcDisposition::Handled,
                            svc_number,
                        });
                    }
                }
            }
        }

        let result = match svc_number {
            SVC_CONNECT_TO_NAMED_PORT => self.connect_to_named_port(process, context),
            SVC_SEND_SYNC_REQUEST => {
                let Some(message_buffer_address) = process.thread_local_region(thread_id)
                    .and_then(|address| address.checked_add(TLS_IPC_BUFFER_OFFSET))
                else {
                    context.x[0] = GuestSyncSvcResult::InvalidState as u32 as u64;
                    return Some(GuestSvcResult {
                        disposition: GuestSvcDisposition::Handled,
                        svc_number,
                    });
                };
                self.send_sync_request(
                    process,
                    context.x[0],
                    message_buffer_address,
                    HIPC_MESSAGE_SIZE as u64,
                    false,
                    sync_runtime,
                    gpu_memory_map,
                    maxwell,
                )
            }
            SVC_SEND_SYNC_REQUEST_WITH_USER_BUFFER => self.send_sync_request(
                process,
                context.x[2],
                context.x[0],
                context.x[1],
                true,
                sync_runtime,
                gpu_memory_map,
                maxwell,
            ),
            SVC_ACCEPT_SESSION => self.accept_session(process, context),
            SVC_CLOSE_HANDLE => self.close_guest_handle(
                process, context, sync_runtime, gpu_memory_map, maxwell,
            ),
            SVC_CREATE_SHARED_MEMORY => self.create_kernel_shared_memory(process, context),
            SVC_MAP_SHARED_MEMORY => self.map_shared_memory(process, context),
            SVC_UNMAP_SHARED_MEMORY => self.unmap_shared_memory(process, context),
            SVC_CREATE_TRANSFER_MEMORY => self.create_transfer_memory(process, context),
            SVC_MAP_TRANSFER_MEMORY => self.map_transfer_memory(process, context),
            SVC_UNMAP_TRANSFER_MEMORY => self.unmap_transfer_memory(process, context),
            _ => return None,
        };
        context.x[0] = result as u32 as u64;
        Some(GuestSvcResult {
            disposition: GuestSvcDisposition::Handled,
            svc_number,
        })
    }

    fn close_guest_handle(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
    ) -> u32 {
        let handle = match u32::try_from(context.x[0]) {
            Ok(handle) if handle != 0 => handle,
            _ => return GuestSyncSvcResult::InvalidHandle as u32,
        };
        self.close_typed_handle(process, handle, sync_runtime, gpu_memory_map, maxwell)
    }

    fn close_typed_handle(
        &mut self,
        process: &mut GuestProcessSession,
        handle: u32,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
    ) -> u32 {
        if handle == 0 {
            return GuestSyncSvcResult::InvalidHandle as u32;
        }
        let object = match process.handle_object(handle) {
            Ok(object) => object,
            Err(_) => return GuestSyncSvcResult::InvalidHandle as u32,
        };
        // The final NvDrv session handle owns the per-process device manager.
        // Retire GPU mappings, NvMap allocations, descriptors and the retained
        // Initialize transfer-memory alias before closing that last capability.
        if let GuestHandleObject::Session { object_id } = object {
            let is_last_nvdrv_session_handle = process.handle_object_reference_count(object) == 1
                && self.sessions.iter().flatten().any(|session| {
                    session.object_id == object_id && session.service == IpcServiceKind::NvDrv
                });
            if is_last_nvdrv_session_handle {
                let close_result = {
                    let mut memory = ProcessNvDrvMemoryApi::new(
                        process, gpu_memory_map, maxwell,
                    );
                    self.nvdrv.close_all(&mut memory)
                };
                if close_result.is_err() {
                    return GuestSyncSvcResult::InvalidState as u32;
                }
                self.close_all_nvdrv_events(process, sync_runtime);
                self.nvdrv = NvDrvManager::new();
                if let Some(retained_handle) = self.nvdrv_transfer_memory_handle.take() {
                    if process.handle_object(retained_handle).is_ok() {
                        let _ = process.close_handle(retained_handle);
                    }
                }
            }
        }
        let result = match object {
            GuestHandleObject::Event { .. }
            | GuestHandleObject::Process { .. }
            | GuestHandleObject::Thread { .. }
            | GuestHandleObject::ThreadWait { .. } => sync_runtime.close_handle(process, handle),
            _ => process.close_handle(handle)
                .map(|_| GuestSyncSvcResult::Success)
                .unwrap_or(GuestSyncSvcResult::InvalidHandle),
        };
        if result == GuestSyncSvcResult::Success {
            self.prune_orphaned_sessions(process);
            self.prune_orphaned_shared_memories(process);
        }
        result as u32
    }

    /// SVC 0x50 CreateSharedMemory(out_handle_ptr, size, owner_permission,
    /// guest_permission). The backing is sparse until the first write.
    fn create_kernel_shared_memory(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let output_address = context.x[0];
        if output_address == 0
            || !process.address_space().is_some_and(|memory| memory.validate_write(output_address, 4))
        {
            return HorizonMemorySvcResult::InvalidAddress as u32;
        }
        let size = match usize::try_from(context.x[1]) {
            Ok(size) => size,
            Err(_) => return HorizonMemorySvcResult::InvalidSize as u32,
        };
        let owner_permission = match u32::try_from(context.x[2]) {
            Ok(permission) => permission,
            Err(_) => return HorizonMemorySvcResult::InvalidCombination as u32,
        };
        let guest_permission = match u32::try_from(context.x[3]) {
            Ok(permission) => permission,
            Err(_) => return HorizonMemorySvcResult::InvalidCombination as u32,
        };
        if size == 0 || size % PAGE_SIZE != 0 || size > MAX_KERNEL_SHARED_MEMORY_BYTES {
            return HorizonMemorySvcResult::InvalidSize as u32;
        }
        if !is_valid_shared_memory_permission(owner_permission)
            || !is_valid_shared_memory_permission(guest_permission)
        {
            return HorizonMemorySvcResult::InvalidCombination as u32;
        }
        let handle = match self.create_shared_memory_object(
            process, size, owner_permission, guest_permission,
        ) {
            Ok(handle) => handle,
            Err(HorizonIpcError::OutOfResource | HorizonIpcError::Memory(MemoryError::AllocationFailure)) => {
                return GuestSyncSvcResult::OutOfResource as u32;
            }
            Err(HorizonIpcError::InvalidArgument) => return HorizonMemorySvcResult::InvalidSize as u32,
            Err(_) => return GuestSyncSvcResult::InvalidState as u32,
        };
        let written = process.address_space_mut()
            .ok_or(MemoryError::MissingMapping)
            .and_then(|memory| memory.write(output_address, &handle.to_le_bytes()));
        if written.is_err() {
            let _ = process.close_handle(handle);
            self.prune_orphaned_shared_memories(process);
            return HorizonMemorySvcResult::InvalidAddress as u32;
        }
        0
    }

    /// SVC 0x15 CreateTransferMemory. The range is retained as a typed
    /// process-owned object; every later use rechecks the captured GuestMemory
    /// region generation so unmap/remap cannot retarget the handle.
    fn create_transfer_memory(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let output_address = context.x[0];
        let address = context.x[1];
        let size = context.x[2];
        let permission = match u32::try_from(context.x[3]) {
            Ok(value) => value,
            Err(_) => return HorizonMemorySvcResult::InvalidCombination as u32,
        };
        if output_address == 0
            || !process.address_space().is_some_and(|memory| memory.validate_write(output_address, 4))
        {
            return HorizonMemorySvcResult::InvalidAddress as u32;
        }
        if address == 0 || size == 0
            || address % PAGE_SIZE as u64 != 0
            || size % PAGE_SIZE as u64 != 0
        {
            return HorizonMemorySvcResult::InvalidSize as u32;
        }
        if permission & !0x3 != 0 || permission == 0x2 {
            return HorizonMemorySvcResult::InvalidCombination as u32;
        }
        let handle = match process.create_transfer_memory(address, size, permission) {
            Ok(handle) => handle,
            Err(GuestProcessError::InvalidTransferMemoryPermission) => {
                return HorizonMemorySvcResult::InvalidCombination as u32;
            }
            Err(GuestProcessError::InvalidTransferMemory) => {
                return HorizonMemorySvcResult::InvalidCurrentMemory as u32;
            }
            Err(_) => return GuestSyncSvcResult::OutOfResource as u32,
        };
        let write_result = process.address_space_mut()
            .ok_or(())
            .and_then(|memory| memory.write(output_address, &handle.to_le_bytes()).map_err(|_| ()));
        if write_result.is_err() {
            let _ = process.close_handle(handle);
            return HorizonMemorySvcResult::InvalidAddress as u32;
        }
        HorizonMemorySvcResult::Success as u32
    }

    /// SVC 0x51 MapTransferMemory. This creates a virtual alias to the
    /// process-owned physical page slots; guest bytes are never copied.
    fn map_transfer_memory(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let destination = context.x[0];
        let Ok(handle) = u32::try_from(context.x[1]) else {
            return GuestSyncSvcResult::InvalidHandle as u32;
        };
        let size = context.x[2];
        let permission = match u32::try_from(context.x[3]) {
            Ok(value) => value,
            Err(_) => return HorizonMemorySvcResult::InvalidCombination as u32,
        };
        if destination == 0 || destination % PAGE_SIZE as u64 != 0 {
            return HorizonMemorySvcResult::InvalidAddress as u32;
        }
        if size == 0 || size % PAGE_SIZE as u64 != 0
            || usize::try_from(size).is_err()
        {
            return HorizonMemorySvcResult::InvalidSize as u32;
        }
        if permission & !0x3 != 0 || permission == 0x2 {
            return HorizonMemorySvcResult::InvalidCombination as u32;
        }
        match process.map_transfer_memory(handle, destination, size, permission) {
            Ok(_) => HorizonMemorySvcResult::Success as u32,
            Err(GuestProcessError::InvalidTransferMemoryPermission) => {
                HorizonMemorySvcResult::InvalidCombination as u32
            }
            Err(GuestProcessError::InvalidTransferMemory) => {
                HorizonMemorySvcResult::InvalidCurrentMemory as u32
            }
            Err(GuestProcessError::Handle(_)) => {
                GuestSyncSvcResult::InvalidHandle as u32
            }
            Err(_) => GuestSyncSvcResult::OutOfResource as u32,
        }
    }

    /// SVC 0x52 UnmapTransferMemory only removes an exact transfer alias.
    fn unmap_transfer_memory(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let address = context.x[0];
        let size = match usize::try_from(context.x[1]) {
            Ok(value) => value,
            Err(_) => return HorizonMemorySvcResult::InvalidSize as u32,
        };
        if address == 0 || address % PAGE_SIZE as u64 != 0 {
            return HorizonMemorySvcResult::InvalidAddress as u32;
        }
        if size == 0 || size % PAGE_SIZE != 0 {
            return HorizonMemorySvcResult::InvalidSize as u32;
        }
        let Some(memory) = process.address_space_mut() else {
            return GuestSyncSvcResult::InvalidState as u32;
        };
        match memory.unmap_transfer_memory_alias(address, size) {
            Ok(()) => HorizonMemorySvcResult::Success as u32,
            Err(MemoryError::MissingMapping) => {
                HorizonMemorySvcResult::InvalidCurrentMemory as u32
            }
            Err(MemoryError::InvalidInput) => {
                HorizonMemorySvcResult::InvalidCurrentMemory as u32
            }
            Err(_) => GuestSyncSvcResult::InvalidState as u32,
        }
    }

    fn connect_to_named_port(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let output_address = context.x[0];
        let name_address = context.x[1];
        let mut name_bytes = [0u8; 8];
        let Some(memory) = process.address_space() else {
            return GuestSyncSvcResult::InvalidState as u32;
        };
        if output_address == 0 || !memory.validate_write(output_address, 4)
            || name_address == 0
        {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        let mut name_end = None;
        for index in 0..name_bytes.len() {
            let Some(address) = name_address.checked_add(index as u64) else {
                return GuestSyncSvcResult::InvalidPointer as u32;
            };
            if memory.read(address, &mut name_bytes[index..index + 1]).is_err() {
                return GuestSyncSvcResult::InvalidPointer as u32;
            }
            if name_bytes[index] == 0 {
                name_end = Some(index);
                break;
            }
        }
        let Some(end) = name_end else {
            return GuestSyncSvcResult::OutOfRange as u32;
        };
        let Ok(name) = core::str::from_utf8(&name_bytes[..end]) else {
            return GuestSyncSvcResult::OutOfRange as u32;
        };
        if name != "sm:" {
            return GuestSyncSvcResult::SessionClosed as u32;
        }
        match self.insert_session(process, IpcServiceKind::Sm) {
            Ok((_, handle)) => {
                let write_ok = process.address_space_mut().is_some_and(|memory| {
                    memory.write(output_address, &handle.to_le_bytes()).is_ok()
                });
                if write_ok {
                    GuestSyncSvcResult::Success as u32
                } else {
                    let _ = process.close_handle(handle);
                    self.prune_orphaned_sessions(process);
                    GuestSyncSvcResult::InvalidPointer as u32
                }
            }
            Err(HorizonIpcError::LimitReached) => GuestSyncSvcResult::LimitReached as u32,
            Err(_) => GuestSyncSvcResult::OutOfResource as u32,
        }
    }

    /// SVC 0x41 AcceptSession. The returned server-side session is paired with
    /// the exact client session created by SM lookup, including process-incarnation
    /// identity. A missing pending client is reported instead of fabricating a
    /// disconnected server endpoint.
    fn accept_session(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let output_address = context.x[0];
        let port_handle = match u32::try_from(context.x[1]) {
            Ok(handle) => handle,
            Err(_) => return GuestSyncSvcResult::InvalidHandle as u32,
        };
        if output_address == 0 || !process.address_space().is_some_and(|memory| {
            memory.validate_write(output_address, core::mem::size_of::<u32>())
        }) {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        let handle = match self.accept_registered_service_session(process, port_handle) {
            Ok(handle) => handle,
            Err(HorizonIpcError::InvalidHandle) => {
                return GuestSyncSvcResult::InvalidHandle as u32;
            }
            Err(HorizonIpcError::LimitReached) => {
                return GuestSyncSvcResult::LimitReached as u32;
            }
            Err(HorizonIpcError::OutOfResource) => {
                return GuestSyncSvcResult::OutOfResource as u32;
            }
            Err(HorizonIpcError::InvalidState) => {
                return GuestSyncSvcResult::InvalidState as u32;
            }
            Err(_) => return GuestSyncSvcResult::InvalidState as u32,
        };
        let write_result = process.address_space_mut().and_then(|memory| {
            memory.write(output_address, &handle.to_le_bytes()).ok()
        });
        if write_result.is_none() {
            let _ = process.close_handle(handle);
            self.prune_orphaned_sessions(process);
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        GuestSyncSvcResult::Success as u32
    }

    fn send_sync_request(
        &mut self,
        process: &mut GuestProcessSession,
        session_handle_raw: u64,
        command_buffer_address: u64,
        command_buffer_size_raw: u64,
        user_buffer: bool,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
    ) -> u32 {
        let Ok(handle) = u32::try_from(session_handle_raw) else {
            return GuestSyncSvcResult::InvalidHandle as u32;
        };
        let session_index = match self.session_index_for_handle(process, handle) {
            Ok(index) => index,
            Err(_) => return GuestSyncSvcResult::InvalidHandle as u32,
        };
        let command_buffer_size = match usize::try_from(command_buffer_size_raw) {
            Ok(size) => size,
            Err(_) => return GuestSyncSvcResult::OutOfRange as u32,
        };
        if command_buffer_address == 0
            || command_buffer_size_raw == 0
            || command_buffer_size < HIPC_MESSAGE_SIZE
            || command_buffer_address.checked_add(command_buffer_size_raw).is_none()
            || (user_buffer && (
                command_buffer_address % PAGE_SIZE as u64 != 0
                    || command_buffer_size_raw % PAGE_SIZE as u64 != 0
            ))
        {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        let Some(memory) = process.address_space() else {
            return GuestSyncSvcResult::InvalidState as u32;
        };
        if !memory.validate_read(command_buffer_address, command_buffer_size)
            || !memory.validate_write(command_buffer_address, command_buffer_size)
        {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        let mut request_bytes = [0u8; HIPC_MESSAGE_SIZE];
        if memory.read(command_buffer_address, &mut request_bytes).is_err() {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        let request = match parse_hipc_request(command_buffer_address, &request_bytes) {
            Some(request) => request,
            None => return GuestSyncSvcResult::InvalidState as u32,
        };
        if validate_receive_static_buffers(process, &request).is_err() {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        if request.message_type == HIPC_CMIF_CLOSE_SESSION
            || request.message_type == HIPC_TIPC_CLOSE
        {
            if request.pointer_count != 0 || request.send_count != 0
                || request.receive_count != 0 || request.exchange_count != 0
                || request.receive_static_mode != 0 || request.copy_count != 0
                || request.move_count != 0 || request.raw_len != 0
            {
                return GuestSyncSvcResult::InvalidState as u32;
            }
            // HIPC CloseSession and SVC CloseHandle must share the same typed
            // teardown path. In particular, the final NvDrv session alias
            // releases GPU/NvMap state and its retained Initialize memory.
            return self.close_typed_handle(
                process, handle, sync_runtime, gpu_memory_map, maxwell,
            );
        }
        let reply = match request.message_type {
            HIPC_CMIF_CONTROL | HIPC_CMIF_CONTROL_WITH_CONTEXT => {
                if request.pointer_count != 0 || request.send_count != 0
                    || request.receive_count != 0 || request.exchange_count != 0
                    || request.receive_static_mode != 0 || request.copy_count != 0
                    || request.move_count != 0
                {
                    return GuestSyncSvcResult::InvalidState as u32;
                }
                self.dispatch_control(process, handle, session_index, &request)
            }
            HIPC_CMIF_REQUEST | HIPC_CMIF_REQUEST_WITH_CONTEXT => {
                self.dispatch_cmif(
                    process, session_index, &request, sync_runtime, gpu_memory_map, maxwell,
                )
            }
            message_type if message_type >= HIPC_TIPC_COMMAND_BASE => {
                self.dispatch_tipc(process, session_index, &request)
            }
            _ => return GuestSyncSvcResult::InvalidState as u32,
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                return match error {
                    HorizonIpcError::InvalidHandle => GuestSyncSvcResult::InvalidHandle as u32,
                    HorizonIpcError::InvalidPointer => GuestSyncSvcResult::InvalidPointer as u32,
                    HorizonIpcError::LimitReached => GuestSyncSvcResult::LimitReached as u32,
                    HorizonIpcError::OutOfResource => GuestSyncSvcResult::OutOfResource as u32,
                    HorizonIpcError::Synchronization(result) => result as u32,
                    _ => GuestSyncSvcResult::InvalidState as u32,
                };
            }
        };
        if write_hipc_response(process, command_buffer_address, &reply).is_err() {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        GuestSyncSvcResult::Success as u32
    }

    /// Dispatch the TIPC command family used by newer Horizon service clients.
    /// TIPC command IDs are encoded as HIPC message types 16 + command_id.
    /// The response data begins with the Result code; it does not contain CMIF SFCO.
    fn dispatch_tipc(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        request: &ParsedHipcMessage,
    ) -> Result<CmifReply, HorizonIpcError> {
        let session = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .copied()
            .ok_or(HorizonIpcError::InvalidHandle)?;
        if session.service != IpcServiceKind::Sm || session.domain {
            return Err(HorizonIpcError::UnsupportedMessage);
        }
        if request.pointer_count != 0 || request.send_count != 0
            || request.receive_count != 0 || request.exchange_count != 0
            || request.receive_static_mode != 0 || request.copy_count != 0
            || request.move_count != 0
        {
            return Err(HorizonIpcError::UnsupportedMessage);
        }

        let command_id = request.message_type
            .checked_sub(HIPC_TIPC_COMMAND_BASE)
            .ok_or(HorizonIpcError::InvalidMessage)?;
        let mut result = RESULT_SUCCESS;
        let mut output_handle = None;

        match command_id {
            // RegisterClient associates this SM session with its exact owner
            // process incarnation. The PID itself is supplied by HIPC.
            0 => {
                if !request.has_pid || request.raw_len != 0 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                if let Err(error) = self.register_sm_client(process, session_index) {
                    result = error;
                }
            }
            // GetServiceHandle. SM uses the same fixed eight-byte service name
            // as its CMIF command and returns a moved session handle.
            1 => {
                if request.has_pid || request.raw_len != 8 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let name = match parse_sm_service_name(&request.raw[..8]) {
                    Ok(name) => name,
                    Err(error) => {
                        result = error;
                        [0; 8]
                    }
                };
                if result == RESULT_SUCCESS && !self.sm_client_is_registered(process, session_index) {
                    result = RESULT_SM_INVALID_CLIENT;
                }
                if result == RESULT_SUCCESS {
                    let (service_result, handle) =
                        self.get_sm_service_handle(process, session_index, name);
                    result = service_result;
                    output_handle = handle.map(|handle| (handle, false));
                }
            }
            // RegisterService: name[8], max_sessions[i32], is_light[bool], padding[3].
            2 => {
                if request.has_pid || request.raw_len != 16 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let name = match parse_sm_service_name(&request.raw[..8]) {
                    Ok(name) => name,
                    Err(error) => {
                        result = error;
                        [0; 8]
                    }
                };
                if result == RESULT_SUCCESS {
                    let max_sessions = read_u32(&request.raw, 8)
                        .ok_or(HorizonIpcError::InvalidMessage)? as i32;
                    let is_light = request.raw[12];
                    if max_sessions <= 0 || is_light > 1
                        || request.raw[13..16].iter().any(|byte| *byte != 0)
                    {
                        result = RESULT_SM_OUT_OF_SESSIONS;
                    } else {
                        match self.register_sm_service(
                            process,
                            session_index,
                            name,
                            max_sessions as u32,
                            is_light != 0,
                        ) {
                            Ok(handle) => output_handle = Some((handle, false)),
                            Err(error) => result = error,
                        }
                    }
                }
            }
            // UnregisterService: fixed eight-byte service name.
            3 => {
                if request.has_pid || request.raw_len != 8 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                if !self.sm_client_is_registered(process, session_index) {
                    result = RESULT_SM_INVALID_CLIENT;
                } else {
                    match parse_sm_service_name(&request.raw[..8]) {
                        Ok(name) => result =
                            self.unregister_sm_service(process, session_index, name),
                        Err(error) => result = error,
                    }
                }
            }
            // DetachClient retires this connection's registration state.
            4 => {
                if !request.has_pid || request.raw_len != 0 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                if let Err(error) = self.detach_sm_client(process, session_index) {
                    result = error;
                }
            }
            _ => result = RESULT_NOT_SUPPORTED,
        }

        let mut reply = CmifReply::empty();
        write_u32(&mut reply.raw, 0, result as u32);
        reply.raw_len = 4;
        reply.output_handle = output_handle;
        reply.tipc = true;
        Ok(reply)
    }

    fn dispatch_control(
        &mut self,
        process: &mut GuestProcessSession,
        session_handle: u32,
        session_index: usize,
        request: &ParsedHipcMessage,
    ) -> Result<CmifReply, HorizonIpcError> {
        if request.raw_len < CMIF_HEADER_SIZE
            || read_u32(&request.raw, 0) != Some(CMIF_SFCI)
        {
            return Err(HorizonIpcError::InvalidMessage);
        }
        let command_id = read_u32(&request.raw, 8).ok_or(HorizonIpcError::InvalidMessage)?;
        let mut body = [0u8; 8];
        let mut body_len = 0usize;
        let mut output_handle = None;

        match command_id {
            // ConvertSessionToDomain; the root service is domain object 1.
            0 => {
                validate_cmif_control_payload(request, 0)?;
                let session = self.sessions.get_mut(session_index)
                    .and_then(Option::as_mut)
                    .ok_or(HorizonIpcError::InvalidHandle)?;
                session.domain = true;
                write_u32(&mut body, 0, 1);
                body_len = 4;
            }
            // CopyFromCurrentDomain returns a new non-domain session handle
            // for the selected root/domain object without removing that object.
            1 => {
                validate_cmif_control_payload(request, 4)?;
                let object_id = read_u32(&request.raw, CMIF_HEADER_SIZE)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                let domain_parent = self.sessions.get(session_index)
                    .and_then(Option::as_ref)
                    .copied()
                    .ok_or(HorizonIpcError::InvalidHandle)?;
                let service = domain_parent.service_for_domain_object(object_id)
                    .ok_or(HorizonIpcError::InvalidHandle)?;
                let copied_fsp_state = if matches!(
                    service, IpcServiceKind::FspFile | IpcServiceKind::FspDirectory,
                ) {
                    let state = self.fsp_objects.iter()
                        .find(|object| object.session_object_id == domain_parent.object_id
                            && object.domain_object_id == object_id)
                        .map(|object| object.state.clone())
                        .ok_or(HorizonIpcError::InvalidHandle)?;
                    self.fsp_objects.try_reserve(1)
                        .map_err(|_| HorizonIpcError::OutOfResource)?;
                    Some(state)
                } else {
                    None
                };
                let (copied_object_id, handle) = self.insert_session(process, service)?;
                if let Some(state) = copied_fsp_state {
                    self.fsp_objects.push(FspObjectEntry {
                        session_object_id: copied_object_id,
                        domain_object_id: 0,
                        state,
                    });
                }
                if service == IpcServiceKind::AppletResource {
                    let Some(shared_memory_object_id) =
                        domain_parent.applet_resource_shared_memory_object_id
                    else {
                        let _ = process.close_handle(handle);
                        self.prune_orphaned_sessions(process);
                        return Err(HorizonIpcError::InvalidHandle);
                    };
                    let copied_index = self.session_index_for_handle(process, handle)?;
                    self.sessions[copied_index]
                        .as_mut()
                        .ok_or(HorizonIpcError::InvalidHandle)?
                        .applet_resource_shared_memory_object_id = Some(shared_memory_object_id);
                }
                output_handle = Some((handle, false));
            }
            // CloneCurrentObject creates another handle alias for the same
            // session object. The runtime session state remains shared.
            2 => {
                validate_cmif_control_payload(request, 0)?;
                let handle = process.duplicate_handle(session_handle)
                    .map_err(|_| HorizonIpcError::InvalidHandle)?;
                output_handle = Some((handle, false));
            }
            // QueryPointerBufferSize returns a u16, as consumed by libnx.
            3 => {
                validate_cmif_control_payload(request, 0)?;
                write_u16(&mut body, 0, POINTER_BUFFER_SIZE as u16);
                body_len = 2;
            }
            // CloneCurrentObjectEx carries a tag. Current Horizon service
            // implementations ignore the tag and return the same clone form.
            4 => {
                validate_cmif_control_payload(request, 4)?;
                let _tag = read_u32(&request.raw, CMIF_HEADER_SIZE)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                let handle = process.duplicate_handle(session_handle)
                    .map_err(|_| HorizonIpcError::InvalidHandle)?;
                output_handle = Some((handle, false));
            }
            _ => return Err(HorizonIpcError::UnsupportedMessage),
        }

        let mut reply = CmifReply::empty();
        reply.output_handle = output_handle;
        reply.raw_len = build_cmif_response(
            false, RESULT_SUCCESS, &body[..body_len], &[], &mut reply.raw,
        )?;
        Ok(reply)
    }

    fn dispatch_cmif(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        request: &ParsedHipcMessage,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
    ) -> Result<CmifReply, HorizonIpcError> {
        let session = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .copied()
            .ok_or(HorizonIpcError::InvalidHandle)?;
        let (domain, domain_object_id, header_offset, data_payload_size, domain_input_objects) =
            if session.domain {
                if request.raw_len < DOMAIN_HEADER_SIZE + CMIF_HEADER_SIZE {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let domain_word = read_u32(&request.raw, 0)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                let domain_command = (domain_word & 0xFF) as u8;
                let input_object_count = ((domain_word >> 8) & 0xFF) as usize;
                let payload_size = ((domain_word >> 16) & 0xFFFF) as usize;
                let object_id = read_u32(&request.raw, 4)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                if domain_command == 2 {
                    if object_id == 1 || input_object_count != 0 || payload_size != 0 {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    if request.pointer_count != 0 || request.send_count != 0
                        || request.receive_count != 0 || request.exchange_count != 0
                        || request.receive_static_mode != 0
                    {
                        return Err(HorizonIpcError::UnsupportedMessage);
                    }
                    let entry = self.sessions.get_mut(session_index)
                        .and_then(Option::as_mut)
                        .ok_or(HorizonIpcError::InvalidHandle)?;
                    let parent_object_id = entry.object_id;
                    if !entry.remove_domain_object(object_id) {
                        return Err(HorizonIpcError::InvalidHandle);
                    }
                    self.fsp_objects.retain(|object| {
                        object.session_object_id != parent_object_id
                            || object.domain_object_id != object_id
                    });
                    let mut reply = CmifReply::empty();
                    write_u64(&mut reply.raw, 0, 0);
                    reply.raw_len = 8;
                    return Ok(reply);
                }
                if domain_command != 1 || payload_size < CMIF_HEADER_SIZE
                    || DOMAIN_HEADER_SIZE.checked_add(payload_size)
                        .map_or(true, |end| end > request.raw_len)
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let domain_data_end = DOMAIN_HEADER_SIZE.checked_add(payload_size)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                let input_objects = parse_domain_input_objects(
                    &session,
                    &request.raw,
                    request.raw_len,
                    domain_data_end,
                    input_object_count,
                )?;
                (
                    true,
                    object_id,
                    DOMAIN_HEADER_SIZE,
                    payload_size,
                    input_objects,
                )
            } else {
                (false, 0, 0, request.raw_len, DomainInputObjects::empty())
            };

        let service = self.session_object_service(session_index, domain_object_id)?;
        let hid_shared_memory_object_id = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .and_then(|session| session.applet_resource_shared_memory_object_id);
        // The current implemented service-command subset has no methods with
        // CMIF input Service parameters. Resolve and validate the references
        // above, then fail closed rather than silently dropping arguments.
        if domain_input_objects.object_ids[..domain_input_objects.count]
            .iter().any(|object_id| *object_id == 0)
        {
            return Err(HorizonIpcError::InvalidHandle);
        }
        if domain_input_objects.count != 0 {
            return Err(HorizonIpcError::UnsupportedMessage);
        }
        let is_fsp_service = matches!(
            service,
            IpcServiceKind::FspProxy | IpcServiceKind::FspFileSystem
                | IpcServiceKind::FspFile | IpcServiceKind::FspDirectory
        );
        if service != IpcServiceKind::NvDrv && !is_fsp_service
            && (request.send_count != 0 || request.receive_count != 0
                || request.exchange_count != 0 || request.receive_static_mode != 0
                || request.receive_static_count != 0
                || request.copy_count != 0 || request.move_count != 0)
        {
            return Err(HorizonIpcError::UnsupportedMessage);
        }
        let cmif_offset = header_offset;
        if data_payload_size < CMIF_HEADER_SIZE
            || cmif_offset + CMIF_HEADER_SIZE > request.raw_len
            || read_u32(&request.raw, cmif_offset) != Some(CMIF_SFCI)
        {
            return Err(HorizonIpcError::InvalidMessage);
        }
        let command_id = read_u32(&request.raw, cmif_offset + 8)
            .ok_or(HorizonIpcError::InvalidMessage)?;
        let payload_offset = cmif_offset + CMIF_HEADER_SIZE;
        let payload_end = if domain {
            cmif_offset + data_payload_size
        } else {
            request.raw_len
        };
        if payload_end < payload_offset || payload_end > request.raw_len {
            return Err(HorizonIpcError::InvalidMessage);
        }
        let payload = &request.raw[payload_offset..payload_end];

        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut output_domain_ids = [0u32; 1];
        let mut output_domain_count = 0usize;
        let mut output_handle = None;
        let mut result = RESULT_SUCCESS;

        match service {
            IpcServiceKind::Sm => match command_id {
                // sm::Initialize / RegisterClient.
                0 => {
                    if domain || !request.has_pid || !payload.is_empty() {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    if let Err(error) = self.register_sm_client(process, session_index) {
                        result = error;
                    }
                }
                // sm::GetService / GetServiceHandle.
                1 => {
                    if request.has_pid || payload.len() != 8 {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    if !self.sm_client_is_registered(process, session_index) {
                        result = RESULT_SM_INVALID_CLIENT;
                    } else {
                        let name = match parse_sm_service_name(payload) {
                            Ok(name) => name,
                            Err(error) => {
                                result = error;
                                [0; 8]
                            }
                        };
                        if result == RESULT_SUCCESS {
                            if let Some(target) = builtin_service_for_name(&name) {
                                if domain {
                                    let entry = self.sessions.get_mut(session_index)
                                        .and_then(Option::as_mut)
                                        .ok_or(HorizonIpcError::InvalidHandle)?;
                                    output_domain_ids[0] = entry.add_domain_object(target)?;
                                    output_domain_count = 1;
                                } else {
                                    let (_, handle) = self.insert_session(process, target)?;
                                    output_handle = Some((handle, false));
                                }
                            } else if domain {
                                // Dynamic services are returned as sessions, not
                                // as a domain object until server-port routing exists.
                                result = RESULT_NOT_SUPPORTED;
                            } else {
                                let (service_result, handle) =
                                    self.get_sm_service_handle(process, session_index, name);
                                result = service_result;
                                output_handle = handle.map(|handle| (handle, false));
                            }
                        }
                    }
                }
                // sm::RegisterService(name, is_light, max_sessions).
                2 => {
                    if domain || request.has_pid || payload.len() != 16 {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    if !self.sm_client_is_registered(process, session_index) {
                        result = RESULT_SM_INVALID_CLIENT;
                    } else {
                        let name = match parse_sm_service_name(&payload[..8]) {
                            Ok(name) => name,
                            Err(error) => {
                                result = error;
                                [0; 8]
                            }
                        };
                        let is_light = payload[8];
                        if result == RESULT_SUCCESS {
                            if is_light > 1 || payload[9..12].iter().any(|byte| *byte != 0) {
                                return Err(HorizonIpcError::InvalidMessage);
                            }
                            let max_sessions = read_u32(payload, 12)
                                .ok_or(HorizonIpcError::InvalidMessage)? as i32;
                            if max_sessions <= 0 {
                                result = RESULT_SM_OUT_OF_SESSIONS;
                            } else {
                                match self.register_sm_service(
                                    process, session_index, name, max_sessions as u32, is_light != 0,
                                ) {
                                    Ok(handle) => output_handle = Some((handle, false)),
                                    Err(error) => result = error,
                                }
                            }
                        }
                    }
                }
                // sm::UnregisterService(name).
                3 => {
                    if domain || request.has_pid || payload.len() != 8 {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    if !self.sm_client_is_registered(process, session_index) {
                        result = RESULT_SM_INVALID_CLIENT;
                    } else {
                        match parse_sm_service_name(payload) {
                            Ok(name) => {
                                result = self.unregister_sm_service(process, session_index, name);
                            }
                            Err(error) => result = error,
                        }
                    }
                }
                // Atmosphere's legacy CMIF compatibility command for DetachClient.
                4 => {
                    if domain || !request.has_pid || !payload.is_empty() {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    if let Err(error) = self.detach_sm_client(process, session_index) {
                        result = error;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::Hid => match command_id {
                // hid::CreateAppletResource(nn::applet::AppletResourceUserId)
                0 => {
                    if payload.len() < 8 {
                        result = RESULT_NOT_SUPPORTED;
                    } else if domain {
                        let shared_memory_object_id = self.ensure_hid_shared_memory()?;
                        let entry = self.sessions.get_mut(session_index)
                            .and_then(Option::as_mut)
                            .ok_or(HorizonIpcError::InvalidHandle)?;
                        entry.applet_resource_shared_memory_object_id = Some(shared_memory_object_id);
                        output_domain_ids[0] = entry.add_domain_object(IpcServiceKind::AppletResource)?;
                        output_domain_count = 1;
                    } else {
                        let shared_memory_object_id = self.ensure_hid_shared_memory()?;
                        let root = self.sessions.get_mut(session_index)
                            .and_then(Option::as_mut)
                            .ok_or(HorizonIpcError::InvalidHandle)?;
                        root.applet_resource_shared_memory_object_id = Some(shared_memory_object_id);
                        let (_, handle) = self.insert_applet_resource_session(process)?;
                        output_handle = Some((handle, false));
                    }
                }
                // hid::ActivateTouchScreen(nn::applet::AppletResourceUserId)
                11 => {
                    if payload.len() < 8 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        self.touch_active = true;
                        if let Some(shared) = self.hid_shared_memory_mut(hid_shared_memory_object_id) {
                            shared.set_touch_active(true);
                        }
                    }
                }
                // SetSupportedNpadStyleSet(pid, appletResourceUserId, styleSet)
                100 => {
                    if request.has_pid && payload.len() >= 16 {
                        self.supported_npad_style_set = read_u32(payload, 0)
                            .ok_or(HorizonIpcError::InvalidMessage)?;
                        self.signal_npad_style_update_events(process, sync_runtime);
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                // GetSupportedNpadStyleSet(pid, appletResourceUserId)
                101 => {
                    if request.has_pid && payload.len() >= 8 {
                        write_u32(&mut body, 0, self.supported_npad_style_set);
                        body_len = 4;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                // SetSupportedNpadIdType(appletResourceUserId, array<NpadIdType, 9>).
                102 => {
                    if payload.len() < 8 || request.pointer_count != 1 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let pointer = request.pointer_buffers[0];
                        if pointer.address == 0 || pointer.size == 0
                            || pointer.size > (MAXIMUM_SUPPORTED_NPAD_IDS * 4) as u64
                            || pointer.size % 4 != 0
                        {
                            result = RESULT_NOT_SUPPORTED;
                        } else {
                            let size = pointer.size as usize;
                            let mut bytes = [0u8; MAXIMUM_SUPPORTED_NPAD_IDS * 4];
                            let read_ok = process.address_space().is_some_and(|memory| {
                                memory.read(pointer.address, &mut bytes[..size]).is_ok()
                            });
                            if !read_ok {
                                result = RESULT_NOT_SUPPORTED;
                            } else {
                                let mut selected_index = None;
                                let mut first_player_index = None;
                                let mut handheld_supported = false;
                                let mut unknown_supported = false;
                                for raw in bytes[..size].chunks_exact(4) {
                                    let npad_id = i32::from_le_bytes([
                                        raw[0], raw[1], raw[2], raw[3],
                                    ]);
                                    match npad_id {
                                        0 => selected_index = Some(0), // Player1 preferred
                                        1..=7 => {
                                            if first_player_index.is_none() {
                                                first_player_index = Some(npad_id as usize);
                                            }
                                        }
                                        16 => unknown_supported = true,
                                        32 => handheld_supported = true,
                                        _ => {}
                                    }
                                }
                                if selected_index.is_none() {
                                    selected_index = first_player_index
                                        .or_else(|| handheld_supported.then_some(8))
                                        .or_else(|| unknown_supported.then_some(9));
                                }
                                if let Some(index) = selected_index {
                                    if self.npad_state_index != index {
                                        self.npad_state_index = index;
                                        if let Some(shared) = self.hid_shared_memory_mut(hid_shared_memory_object_id) {
                                            let _ = shared.set_npad_state_index(index);
                                        }
                                        self.signal_npad_style_update_events(process, sync_runtime);
                                    }
                                } else {
                                    result = RESULT_NOT_SUPPORTED;
                                }
                            }
                        }
                    }
                }
                // AcquireNpadStyleSetUpdateEventHandle(npadId, appletResourceUserId, styleSet).
                106 => {
                    if payload.len() >= 20 {
                        let requested_npad_id = read_u32(payload, 0)
                            .ok_or(HorizonIpcError::InvalidMessage)?;
                        match npad_index_from_id(requested_npad_id) {
                            Some(npad_index) => {
                                output_handle = Some((
                                    self.acquire_npad_style_update_event(
                                        process,
                                        sync_runtime,
                                        npad_index,
                                    )?,
                                    true,
                                ));
                            }
                            None => result = RESULT_NOT_SUPPORTED,
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                // ActivateNpad(appletResourceUserId)
                103 => {
                    if payload.len() >= 8 {
                        if !self.npad_active {
                            self.npad_active = true;
                            if let Some(shared) = self.hid_shared_memory_mut(hid_shared_memory_object_id) {
                                shared.set_npad_active(true);
                            }
                            self.signal_npad_style_update_events(process, sync_runtime);
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                // DeactivateNpad(appletResourceUserId)
                104 => {
                    if payload.len() >= 8 {
                        if self.npad_active {
                            self.npad_active = false;
                            if let Some(shared) = self.hid_shared_memory_mut(hid_shared_memory_object_id) {
                                shared.set_npad_active(false);
                            }
                            self.signal_npad_style_update_events(process, sync_runtime);
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                // ActivateNpadWithRevision(revision, appletResourceUserId)
                109 => {
                    if payload.len() >= 16 {
                        if !self.npad_active {
                            self.npad_active = true;
                            if let Some(shared) = self.hid_shared_memory_mut(hid_shared_memory_object_id) {
                                shared.set_npad_active(true);
                            }
                            self.signal_npad_style_update_events(process, sync_runtime);
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                // SetNpadCommunicationMode(communicationMode, appletResourceUserId)
                1000 => {
                    if payload.len() >= 16 {
                        self.npad_communication_mode = read_u64(payload, 0)
                            .ok_or(HorizonIpcError::InvalidMessage)?;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                1001 => {
                    write_u64(&mut body, 0, self.npad_communication_mode);
                    body_len = 8;
                }
                // SetTouchScreenConfiguration(configuration, appletResourceUserId)
                1002 => {
                    if payload.len() < 16 {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                // SetTouchScreenResolution(width, height, appletResourceUserId)
                1004 => {
                    if payload.len() >= 16 {
                        let width = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        let height = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                        if width == 0 || height == 0 || width > 8192 || height > 8192 {
                            result = RESULT_NOT_SUPPORTED;
                        } else {
                            self.touch_width = width;
                            self.touch_height = height;
                            if let Some(shared) = self.hid_shared_memory_mut(hid_shared_memory_object_id) {
                                let _ = shared.set_touch_resolution(width, height);
                            }
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::AppletResource => {
                if command_id == 0 {
                    let shared_memory_object_id = self.sessions.get(session_index)
                        .and_then(Option::as_ref)
                        .and_then(|session| session.applet_resource_shared_memory_object_id);
                    let shared_memory_object_id = match shared_memory_object_id {
                        Some(object_id) => object_id,
                        None => self.ensure_hid_shared_memory()?,
                    };
                    let handle = self.insert_shared_memory_handle_for_object(
                        process, shared_memory_object_id,
                    )?;
                    output_handle = Some((handle, true));
                } else {
                    result = RESULT_NOT_SUPPORTED;
                }
            }
            IpcServiceKind::AocManager => {
                self.dispatch_aoc_cmif(
                    process, request, sync_runtime, command_id, payload,
                    &mut body, &mut body_len, &mut output_handle, &mut result,
                )?;
            }
            IpcServiceKind::FspProxy | IpcServiceKind::FspFileSystem
            | IpcServiceKind::FspFile | IpcServiceKind::FspDirectory => {
                self.dispatch_fsp_cmif(
                    process, session_index, session, service, domain, domain_object_id,
                    request, command_id, payload, &mut body, &mut body_len,
                    &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                    &mut result,
                )?;
            }
            IpcServiceKind::NvDrv => {
                self.dispatch_nvdrv_cmif(
                    process, request, command_id, payload, sync_runtime,
                    gpu_memory_map, maxwell, &mut body, &mut body_len, &mut output_handle,
                )?;
            }
            // Registered client requests are transferred through the
            // cross-process queue before reaching this service-command switch.
            // The server guest receives the raw HIPC request from its TLS buffer
            // and executes its own service implementation.
            IpcServiceKind::Registered => {
                result = RESULT_NOT_SUPPORTED;
            }
        }

        let mut reply = CmifReply::empty();
        reply.output_handle = output_handle;
        reply.raw_len = build_cmif_response(
            domain,
            result,
            &body[..body_len],
            &output_domain_ids[..output_domain_count],
            &mut reply.raw,
        )?;
        Ok(reply)
    }

    fn query_nvdrv_event(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
        fd: u32,
        event_id: u32,
    ) -> Result<u32, NvResultCode> {
        let device = self.nvdrv.device_for_fd(fd).ok_or(NvResultCode::InvalidState)?;
        let (kind, initially_signaled) = match device {
            NvDrvDevice::NvHostCtrl => {
                let user_event_id = decode_nvhost_ctrl_user_event_id(event_id)
                    .filter(|user_event_id| {
                        self.nvdrv.ctrl_user_event_state(fd, *user_event_id).is_some()
                    });
                if let Some(user_event_id) = user_event_id {
                    let signaled = self.nvdrv.ctrl_user_event_state(fd, user_event_id)
                        .ok_or(NvResultCode::InvalidState)?;
                    (
                        NvDrvEventKind::UserEvent {
                            event_id: user_event_id,
                            last_signaled: signaled,
                        },
                        signaled,
                    )
                } else {
                    let id = decode_nvhost_ctrl_event_syncpoint(event_id)
                        .ok_or(NvResultCode::NotSupported)?;
                    let last_value = self.nvdrv.syncpoint_read(id)
                        .map_err(|_| NvResultCode::InvalidState)?;
                    (NvDrvEventKind::Syncpoint { id, last_value }, false)
                }
            }
            NvDrvDevice::NvHostGpu if event_id == 3 =>
                (NvDrvEventKind::GpuErrorNotifier, false),
            NvDrvDevice::NvHostCtrlGpu if event_id == 1 =>
                (NvDrvEventKind::GpuErrorNotifier, false),
            NvDrvDevice::NvHostCtrlGpu if event_id == 2 =>
                (NvDrvEventKind::GpuUnknownEvent, false),
            _ => return Err(NvResultCode::NotSupported),
        };
        if let Some(existing) = self.nvdrv_events.iter().find(|event| {
            event.fd == fd && event.event_id == event_id
        }) {
            return sync_runtime.duplicate_handle(process, existing.read_handle)
                .map_err(|_| NvResultCode::InsufficientMemory);
        }
        self.nvdrv_events.try_reserve(1).map_err(|_| NvResultCode::InsufficientMemory)?;
        let (write_handle, read_handle) = sync_runtime.create_event_pair(process, initially_signaled)
            .map_err(|_| NvResultCode::InsufficientMemory)?;
        let client_handle = match sync_runtime.duplicate_handle(process, read_handle) {
            Ok(handle) => handle,
            Err(_) => {
                let _ = sync_runtime.close_handle(process, write_handle);
                let _ = sync_runtime.close_handle(process, read_handle);
                return Err(NvResultCode::InsufficientMemory);
            }
        };
        self.nvdrv_events.push(NvDrvEventEndpoint {
            fd, event_id, kind, write_handle, read_handle,
        });
        Ok(client_handle)
    }

    fn refresh_nvdrv_events(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
    ) {
        for index in 0..self.nvdrv_events.len() {
            let update = {
                let event = &mut self.nvdrv_events[index];
                match &mut event.kind {
                    NvDrvEventKind::Syncpoint { id, last_value } => {
                        match self.nvdrv.syncpoint_read(*id) {
                            Ok(current) if current != *last_value => {
                                *last_value = current;
                                Some((event.write_handle, true))
                            }
                            _ => None,
                        }
                    }
                    NvDrvEventKind::UserEvent { event_id, last_signaled } => {
                        let current = self.nvdrv.ctrl_user_event_state(event.fd, *event_id)
                            .unwrap_or(false);
                        if current != *last_signaled {
                            *last_signaled = current;
                            Some((event.write_handle, current))
                        } else {
                            None
                        }
                    }
                    NvDrvEventKind::GpuErrorNotifier
                    | NvDrvEventKind::GpuUnknownEvent => None,
                }
            };
            if let Some((handle, true)) = update {
                let _ = sync_runtime.signal_event(process, handle);
            } else if let Some((handle, false)) = update {
                let _ = sync_runtime.clear_event(process, handle);
            }
        }
    }

    fn signal_nvdrv_gpu_error_events(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
        fd: u32,
    ) {
        if self.nvdrv.device_for_fd(fd) != Some(NvDrvDevice::NvHostGpu)
            || self.nvdrv.nvhost_gpu_error_notifier_enabled(fd) != Some(true)
            || self.nvdrv.nvhost_gpu_event_id_enabled(fd, 3) != Some(true)
        {
            return;
        }
        let nvdrv = &self.nvdrv;
        for event in self.nvdrv_events.iter().filter(|event| {
            event.kind == NvDrvEventKind::GpuErrorNotifier
                && (
                    event.fd == fd
                    || nvdrv.device_for_fd(event.fd) == Some(NvDrvDevice::NvHostCtrlGpu)
                )
        }) {
            let _ = sync_runtime.signal_event(process, event.write_handle);
        }
    }

    fn clear_nvdrv_gpu_error_events(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
        fd: u32,
    ) {
        if self.nvdrv.device_for_fd(fd) != Some(NvDrvDevice::NvHostGpu) {
            return;
        }
        let nvdrv = &self.nvdrv;
        for event in self.nvdrv_events.iter().filter(|event| {
            event.kind == NvDrvEventKind::GpuErrorNotifier
                && (
                    event.fd == fd
                    || nvdrv.device_for_fd(event.fd) == Some(NvDrvDevice::NvHostCtrlGpu)
                )
        }) {
            let _ = sync_runtime.clear_event(process, event.write_handle);
        }
    }

    fn close_nvdrv_events_for_fd(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
        fd: u32,
    ) {
        let mut index = 0;
        while index < self.nvdrv_events.len() {
            if self.nvdrv_events[index].fd != fd {
                index += 1;
                continue;
            }
            let event = self.nvdrv_events.swap_remove(index);
            let _ = sync_runtime.close_handle(process, event.write_handle);
            let _ = sync_runtime.close_handle(process, event.read_handle);
        }
    }

    fn close_all_nvdrv_events(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
    ) {
        while let Some(event) = self.nvdrv_events.pop() {
            let _ = sync_runtime.close_handle(process, event.write_handle);
            let _ = sync_runtime.close_handle(process, event.read_handle);
        }
    }

    fn read_fsp_path(
        process: &GuestProcessSession,
        request: &ParsedHipcMessage,
    ) -> Result<String, HorizonIpcError> {
        let (address, size) = if request.pointer_count == 1 && request.send_count == 0 {
            (request.pointer_buffers[0].address, request.pointer_buffers[0].size)
        } else if request.pointer_count == 0 && request.send_count == 1 {
            (request.send_buffers[0].address, request.send_buffers[0].size)
        } else {
            return Err(HorizonIpcError::UnsupportedMessage);
        };
        let size = usize::try_from(size).map_err(|_| HorizonIpcError::InvalidMessage)?;
        if address == 0 || size == 0 || size > crate::fsp_srv::HORIZON_DIRECTORY_ENTRY_NAME_SIZE {
            return Err(HorizonIpcError::InvalidPointer);
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|_| HorizonIpcError::OutOfResource)?;
        bytes.resize(size, 0);
        process.address_space().ok_or(HorizonIpcError::InvalidState)?
            .read(address, &mut bytes).map_err(|_| HorizonIpcError::InvalidPointer)?;
        decode_fsp_path_buffer(&bytes).map_err(|_| HorizonIpcError::InvalidArgument)
    }

    fn publish_fsp_object(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        parent_session: IpcSession,
        domain: bool,
        service: IpcServiceKind,
        state: FspObjectState,
        output_domain_ids: &mut [u32; 1],
        output_domain_count: &mut usize,
        output_handle: &mut Option<(u32, bool)>,
    ) -> Result<(), HorizonIpcError> {
        self.fsp_objects.try_reserve(1).map_err(|_| HorizonIpcError::OutOfResource)?;
        if domain {
            let object_id = self.sessions.get_mut(session_index)
                .and_then(Option::as_mut)
                .ok_or(HorizonIpcError::InvalidHandle)?
                .add_domain_object(service)?;
            self.fsp_objects.push(FspObjectEntry {
                session_object_id: parent_session.object_id,
                domain_object_id: object_id,
                state,
            });
            output_domain_ids[0] = object_id;
            *output_domain_count = 1;
        } else {
            let (object_id, handle) = self.insert_session(process, service)?;
            self.fsp_objects.push(FspObjectEntry {
                session_object_id: object_id,
                domain_object_id: 0,
                state,
            });
            *output_handle = Some((handle, false));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_aoc_cmif(
        &mut self,
        process: &mut GuestProcessSession,
        request: &ParsedHipcMessage,
        sync_runtime: &mut GuestSyncRuntime,
        command_id: u32,
        payload: &[u8],
        body: &mut [u8; 24],
        body_len: &mut usize,
        output_handle: &mut Option<(u32, bool)>,
        result: &mut u64,
    ) -> Result<(), HorizonIpcError> {
        *body_len = 0;
        *output_handle = None;
        let Some(application_id) = self.aoc_application_id else {
            *result = RESULT_NOT_SUPPORTED;
            return Ok(());
        };
        let needs_pid = matches!(command_id, 2 | 3 | 5 | 7 | 10);
        if request.has_pid != needs_pid
            || (needs_pid && request.process_id.is_none())
            || request.pointer_count != 0 || request.send_count != 0
            || request.exchange_count != 0 || request.receive_static_count != 0
            || request.receive_static_mode != 0 || request.copy_count != 0
            || request.move_count != 0
        {
            return Err(HorizonIpcError::UnsupportedMessage);
        }
        if needs_pid && !request.process_id.is_some_and(|pid| process.owns_address_space(pid)) {
            return Err(HorizonIpcError::InvalidHandle);
        }
        let (requested_application_id, offset, maximum) = match command_id {
            0 | 2 | 4 | 5 => {
                if payload.len() != 8 || request.receive_count != 0 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                (read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?, 0usize, 0usize)
            }
            1 | 3 => {
                if payload.len() != 16 || request.receive_count != 1 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                (
                    read_u64(payload, 8).ok_or(HorizonIpcError::InvalidMessage)?,
                    read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)? as usize,
                    read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)? as usize,
                )
            }
            6 | 7 => {
                if payload.len() != 12 || request.receive_count != 0 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                (
                    read_u64(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?,
                    read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)? as usize,
                    0usize,
                )
            }
            8 | 10 => {
                if !payload.is_empty() || request.receive_count != 0 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                (application_id, 0usize, 0usize)
            }
            9 => {
                if !payload.is_empty() || request.receive_count != 0 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                (application_id, 0usize, 0usize)
            }
            _ => {
                *result = RESULT_NOT_SUPPORTED;
                return Ok(());
            }
        };
        if requested_application_id != application_id {
            *result = RESULT_NOT_SUPPORTED;
            return Ok(());
        }
        match command_id {
            0 | 2 => {
                write_u32(body, 0, self.aoc_add_on_content_indices.len() as u32);
                *body_len = 4;
            }
            1 | 3 => {
                if offset > self.aoc_add_on_content_indices.len() {
                    *result = RESULT_APPLICATION_RECORD_NOT_FOUND;
                    return Ok(());
                }
                let output = request.receive_buffers[0];
                let size = usize::try_from(output.size).map_err(|_| HorizonIpcError::InvalidMessage)?;
                if size > crate::fsp_srv::MAX_FSP_READ_BYTES || size % 4 != 0 {
                    return Err(HorizonIpcError::InvalidPointer);
                }
                let capacity = size / 4;
                // offset == len is a successful empty list; only offset > len
                // returns ApplicationRecordNotFound above.
                let count = maximum.min(capacity)
                    .min(self.aoc_add_on_content_indices.len() - offset);
                let byte_len = count.checked_mul(4).ok_or(HorizonIpcError::InvalidMessage)?;
                if byte_len != 0 {
                    if output.address == 0 {
                        return Err(HorizonIpcError::InvalidPointer);
                    }
                    let mut encoded = Vec::new();
                    encoded.try_reserve_exact(byte_len).map_err(|_| HorizonIpcError::OutOfResource)?;
                    for index in &self.aoc_add_on_content_indices[offset..offset + count] {
                        encoded.extend_from_slice(&index.to_le_bytes());
                    }
                    process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?
                        .write(output.address, &encoded).map_err(|_| HorizonIpcError::InvalidPointer)?;
                }
                write_u32(body, 0, count as u32);
                *body_len = 4;
            }
            4 | 5 => {
                let base_id = (application_id & !0x1fff)
                    .checked_add(0x1000).ok_or(HorizonIpcError::InvalidArgument)?;
                write_u64(body, 0, base_id);
                *body_len = 8;
            }
            6 | 7 => {
                let index = u32::try_from(offset).map_err(|_| HorizonIpcError::InvalidMessage)?;
                if !self.aoc_add_on_content_indices.contains(&index) {
                    *result = RESULT_APPLICATION_RECORD_NOT_FOUND;
                }
            }
            9 => {
                write_u64(body, 0, 0);
                *body_len = 8;
            }
            8 | 10 => {
                let read_handle = if let Some((_, read_handle)) = self.aoc_change_event {
                    read_handle
                } else {
                    let (write_handle, read_handle) =
                        sync_runtime.create_event_pair(process, false)
                            .map_err(HorizonIpcError::Synchronization)?;
                    self.aoc_change_event = Some((write_handle, read_handle));
                    read_handle
                };
                let client_handle = sync_runtime.duplicate_handle(process, read_handle)
                    .map_err(HorizonIpcError::Synchronization)?;
                *output_handle = Some((client_handle, true));
            }
            _ => *result = RESULT_NOT_SUPPORTED,
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_fsp_cmif(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        session: IpcSession,
        service: IpcServiceKind,
        domain: bool,
        domain_object_id: u32,
        request: &ParsedHipcMessage,
        command_id: u32,
        payload: &[u8],
        body: &mut [u8; 24],
        body_len: &mut usize,
        output_domain_ids: &mut [u32; 1],
        output_domain_count: &mut usize,
        output_handle: &mut Option<(u32, bool)>,
        result: &mut u64,
    ) -> Result<(), HorizonIpcError> {
        *body_len = 0;
        *output_handle = None;
        if request.has_pid || request.receive_static_mode != 0
            || request.receive_static_count != 0 || request.copy_count != 0
            || request.move_count != 0 || request.exchange_count != 0
        {
            return Err(HorizonIpcError::UnsupportedMessage);
        }
        let object_key = if domain { domain_object_id } else { 0 };
        match service {
            IpcServiceKind::FspProxy => {
                if request.pointer_count != 0 || request.send_count != 0
                    || request.receive_count != 0 || request.exchange_count != 0
                    || request.receive_static_count != 0
                {
                    *result = RESULT_NOT_SUPPORTED;
                    return Ok(());
                }
                let backend = match command_id {
                    2 if payload.is_empty() => self.fsp_backend.as_ref().cloned(),
                    9 if payload.len() == 8 => {
                        let program_id = read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        self.fsp_add_on_backends.iter()
                            .find(|(title_id, _)| *title_id == program_id)
                            .map(|(_, backend)| Arc::clone(backend))
                    }
                    _ => None,
                };
                let Some(backend) = backend else {
                    *result = RESULT_NOT_SUPPORTED;
                    return Ok(());
                };
                self.publish_fsp_object(
                    process, session_index, session, domain,
                    IpcServiceKind::FspFileSystem, FspObjectState::FileSystem(backend),
                    output_domain_ids, output_domain_count, output_handle,
                )?;
            }
            IpcServiceKind::FspFileSystem => {
                let state = self.fsp_objects.iter().find(|object| {
                    object.session_object_id == session.object_id
                        && object.domain_object_id == object_key
                }).map(|object| object.state.clone());
                let Some(FspObjectState::FileSystem(backend)) = state else {
                    *result = RESULT_NOT_SUPPORTED;
                    return Ok(());
                };
                match command_id {
                    // IFileSystem::GetEntryType(out EntryType, path).
                    7 => {
                        if !payload.is_empty() || request.receive_count != 0
                            || request.exchange_count != 0
                        {
                            return Err(HorizonIpcError::InvalidMessage);
                        }
                        let path = Self::read_fsp_path(process, request)?;
                        match backend.entry_type(&path) {
                            Ok(entry_type) => {
                                write_u32(body, 0, entry_type.entry_type_wire_value());
                                *body_len = 4;
                            }
                            Err(_) => *result = RESULT_NOT_SUPPORTED,
                        }
                    }
                    // IFileSystem::OpenFile(out IFile, path, ReadOnly).
                    8 => {
                        if payload.len() != 4 || request.receive_count != 0
                            || request.exchange_count != 0
                        {
                            return Err(HorizonIpcError::InvalidMessage);
                        }
                        let mode = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        if mode != 1 {
                            *result = RESULT_NOT_SUPPORTED;
                            return Ok(());
                        }
                        let path = Self::read_fsp_path(process, request)?;
                        match backend.open_file_handle(&path) {
                            Ok(file_handle) => {
                                let file_size = match file_handle.as_ref() {
                                    Some(handle) => handle.file_size(),
                                    None => match backend.file_size(&path) {
                                        Ok(size) => size,
                                        Err(_) => {
                                            *result = RESULT_NOT_SUPPORTED;
                                            return Ok(());
                                        }
                                    },
                                };
                                self.publish_fsp_object(
                                    process, session_index, session, domain,
                                    IpcServiceKind::FspFile,
                                    FspObjectState::File {
                                        backend: Arc::clone(&backend),
                                        file_handle,
                                        path,
                                        file_size,
                                    },
                                    output_domain_ids, output_domain_count, output_handle,
                                )?;
                            }
                            Err(_) => *result = RESULT_NOT_SUPPORTED,
                        }
                    }
                    // IFileSystem::OpenDirectory(out IDirectory, path, mode).
                    9 => {
                        if payload.len() != 4 || request.receive_count != 0
                            || request.exchange_count != 0
                        {
                            return Err(HorizonIpcError::InvalidMessage);
                        }
                        let mode = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        if mode == 0 || mode & !0x3 != 0 {
                            *result = RESULT_NOT_SUPPORTED;
                            return Ok(());
                        }
                        let path = Self::read_fsp_path(process, request)?;
                        match backend.read_directory(&path) {
                            Ok(entries) => self.publish_fsp_object(
                                process, session_index, session, domain,
                                IpcServiceKind::FspDirectory,
                                FspObjectState::Directory(Arc::new(Mutex::new(
                                    FspDirectoryState { entries, cursor: 0 },
                                ))),
                                output_domain_ids, output_domain_count, output_handle,
                            )?,
                            Err(_) => *result = RESULT_NOT_SUPPORTED,
                        }
                    }
                    // Commit is a no-op for immutable RomFS.
                    10 if payload.is_empty() && request.pointer_count == 0
                        && request.send_count == 0 && request.receive_count == 0 => {}
                    _ => *result = RESULT_NOT_SUPPORTED,
                }
            }
            IpcServiceKind::FspFile => {
                let state = self.fsp_objects.iter().find(|object| {
                    object.session_object_id == session.object_id
                        && object.domain_object_id == object_key
                }).map(|object| object.state.clone());
                let Some(FspObjectState::File { backend, file_handle, path, file_size }) = state else {
                    return Err(HorizonIpcError::InvalidHandle);
                };
                match command_id {
                    // IFile::Read(out bytes_read, offset, size, option).
                    0 => {
                        if payload.len() != 20 || request.pointer_count != 0
                            || request.send_count != 0 || request.receive_count != 1
                            || request.exchange_count != 0 || request.receive_static_count != 0
                        {
                            return Err(HorizonIpcError::InvalidMessage);
                        }
                        let offset = read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        let requested = read_u64(payload, 8).ok_or(HorizonIpcError::InvalidMessage)?;
                        let option = read_u32(payload, 16).ok_or(HorizonIpcError::InvalidMessage)?;
                        let output = request.receive_buffers[0];
                        let requested_usize = usize::try_from(requested)
                            .map_err(|_| HorizonIpcError::InvalidMessage)?;
                        if option != 0 || requested_usize > MAX_FSP_READ_BYTES
                            || requested > output.size
                        {
                            *result = RESULT_NOT_SUPPORTED;
                            return Ok(());
                        }
                        if offset > file_size {
                            *result = RESULT_NOT_SUPPORTED;
                            return Ok(());
                        }
                        let count = usize::try_from(requested.min(file_size - offset))
                            .map_err(|_| HorizonIpcError::InvalidMessage)?;
                        let bytes = match file_handle.as_ref() {
                            Some(handle) => handle.read_file_range(offset, count as u64),
                            None => backend.read_file_range(&path, offset, count as u64),
                        };
                        let bytes = match bytes {
                            Ok(bytes) if bytes.len() == count => bytes,
                            _ => {
                                *result = RESULT_NOT_SUPPORTED;
                                return Ok(());
                            }
                        };
                        if count != 0 {
                            if output.address == 0 {
                                return Err(HorizonIpcError::InvalidPointer);
                            }
                            process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?
                                .write(output.address, &bytes)
                                .map_err(|_| HorizonIpcError::InvalidPointer)?;
                        }
                        write_u64(body, 0, count as u64);
                        *body_len = 8;
                    }
                    // Flush is a no-op for immutable content.
                    2 if payload.is_empty() && request.pointer_count == 0
                        && request.send_count == 0 && request.receive_count == 0 => {}
                    // IFile::GetSize(out s64).
                    4 if payload.is_empty() && request.pointer_count == 0
                        && request.send_count == 0 && request.receive_count == 0 => {
                        write_u64(body, 0, file_size);
                        *body_len = 8;
                    }
                    _ => *result = RESULT_NOT_SUPPORTED,
                }
            }
            IpcServiceKind::FspDirectory => match command_id {
                // I_Directory::Read(out count, out DirectoryEntry[]).
                0 => {
                    if !payload.is_empty() || request.pointer_count != 0
                        || request.send_count != 0 || request.receive_count != 1
                    {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    let output = request.receive_buffers[0];
                    let output_size = usize::try_from(output.size)
                        .map_err(|_| HorizonIpcError::InvalidMessage)?;
                    if output_size > MAX_FSP_READ_BYTES
                        || output_size % HORIZON_DIRECTORY_ENTRY_SIZE != 0
                    {
                        return Err(HorizonIpcError::InvalidPointer);
                    }
                    let capacity = output_size / HORIZON_DIRECTORY_ENTRY_SIZE;
                    let directory = self.fsp_objects.iter().find(|object| {
                        object.session_object_id == session.object_id
                            && object.domain_object_id == object_key
                    }).and_then(|object| match &object.state {
                        FspObjectState::Directory(state) => Some(Arc::clone(state)),
                        _ => None,
                    }).ok_or(HorizonIpcError::InvalidHandle)?;
                    let mut state = directory.lock().map_err(|_| HorizonIpcError::InvalidState)?;
                    let count = capacity.min(state.entries.len().saturating_sub(state.cursor));
                    let byte_count = count.checked_mul(HORIZON_DIRECTORY_ENTRY_SIZE)
                        .ok_or(HorizonIpcError::OutOfResource)?;
                    let mut encoded = Vec::new();
                    encoded.try_reserve_exact(byte_count)
                        .map_err(|_| HorizonIpcError::OutOfResource)?;
                    encoded.resize(byte_count, 0);
                    for (index, entry) in state.entries[state.cursor..state.cursor + count]
                        .iter().enumerate()
                    {
                        let start = index * HORIZON_DIRECTORY_ENTRY_SIZE;
                        encode_directory_entry(
                            entry,
                            &mut encoded[start..start + HORIZON_DIRECTORY_ENTRY_SIZE],
                        ).map_err(|_| HorizonIpcError::InvalidState)?;
                    }
                    if !encoded.is_empty() {
                        if output.address == 0 {
                            return Err(HorizonIpcError::InvalidPointer);
                        }
                        process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?
                            .write(output.address, &encoded)
                            .map_err(|_| HorizonIpcError::InvalidPointer)?;
                    }
                    state.cursor = state.cursor.checked_add(count)
                        .ok_or(HorizonIpcError::OutOfResource)?;
                    write_u64(body, 0, count as u64);
                    *body_len = 8;
                }
                // I_Directory::GetEntryCount(out s64).
                1 if payload.is_empty() && request.pointer_count == 0
                    && request.send_count == 0 && request.receive_count == 0 => {
                    let directory = self.fsp_objects.iter().find(|object| {
                        object.session_object_id == session.object_id
                            && object.domain_object_id == object_key
                    }).and_then(|object| match &object.state {
                        FspObjectState::Directory(state) => Some(Arc::clone(state)),
                        _ => None,
                    }).ok_or(HorizonIpcError::InvalidHandle)?;
                    let state = directory.lock().map_err(|_| HorizonIpcError::InvalidState)?;
                    write_u64(body, 0, state.entries.len() as u64);
                    *body_len = 8;
                }
                _ => *result = RESULT_NOT_SUPPORTED,
            },
            _ => *result = RESULT_NOT_SUPPORTED,
        }
        Ok(())
    }

    fn dispatch_nvdrv_cmif(
        &mut self,
        process: &mut GuestProcessSession,
        request: &ParsedHipcMessage,
        command_id: u32,
        payload: &[u8],
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
        body: &mut [u8; 24],
        body_len: &mut usize,
        output_handle: &mut Option<(u32, bool)>,
    ) -> Result<(), HorizonIpcError> {
        body.fill(0);
        *body_len = 0;
        *output_handle = None;
        match command_id {
            // INvDrvServices::Open(path) -> (fd, nv_result).
            0 => {
                if request.copy_count != 0 || request.move_count != 0
                    || request.receive_static_mode != 0 || request.receive_static_count != 0
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let path = read_nvdrv_open_path(process, request)?;
                let result = match path.as_slice() {
                    b"/dev/nvmap" => self.nvdrv.open(NvDrvDevice::NvMap),
                    b"/dev/nvhost-as-gpu" => self.nvdrv.open(NvDrvDevice::NvHostAsGpu),
                    b"/dev/nvhost-gpu" => self.nvdrv.open(NvDrvDevice::NvHostGpu),
                    b"/dev/nvhost-ctrl" => self.nvdrv.open(NvDrvDevice::NvHostCtrl),
                    b"/dev/nvhost-ctrl-gpu" => self.nvdrv.open(NvDrvDevice::NvHostCtrlGpu),
                    _ => Err(NvDrvError::Unsupported),
                };
                let (fd, nv_result) = match result {
                    Ok(fd) => (fd, NvResultCode::Success),
                    Err(error) => (0, error.result()),
                };
                write_u32(body, 0, fd);
                write_u32(body, 4, nv_result as u32);
                *body_len = 8;
            }
            // INvDrvServices::Ioctl(fd, request, input-buffer, output-buffer).
            1 => {
                if request.copy_count != 0 || request.move_count != 0 {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let fd = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let command = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                let direction = (command >> 30) & 0x3;
                let command_size = ((command >> 16) & 0x3FFF) as usize;
                if command_size > MAXIMUM_NVDRV_IOCTL_BYTES
                    || (command_size == 0 && direction != 0)
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                if request.pointer_count != 1 || request.send_count != 1
                    || request.receive_count != 1 || request.receive_static_count != 1
                    || request.receive_static_mode != 3 || request.exchange_count != 0
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let input_size = if direction & 1 != 0 { command_size } else { 0 };
                let output_size = if direction & 2 != 0 { command_size } else { 0 };
                validate_nvdrv_auto_buffer_payload(payload, 8, output_size)?;
                let input = read_nvdrv_auto_input(
                    process, request, 0, Some(input_size), MAXIMUM_NVDRV_IOCTL_BYTES,
                )?;
                let output_buffer = select_nvdrv_auto_output_buffer(request, output_size)?;
                if let Some(buffer) = output_buffer {
                    validate_nvdrv_output_buffer(process, buffer, command_size)?;
                }
                let reply = {
                    let mut memory = ProcessNvDrvMemoryApi::new(
                        process, gpu_memory_map, maxwell,
                    );
                    self.nvdrv.ioctl(fd, command, &input, &mut memory)
                };
                if reply.result == NvResultCode::Success
                    && self.nvdrv.device_for_fd(fd) == Some(NvDrvDevice::NvHostGpu)
                    && command == crate::nvdrv::NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL
                    && read_u32(&input, 0) == Some(2)
                    && read_u32(&input, 4) == Some(3)
                {
                    self.clear_nvdrv_gpu_error_events(process, sync_runtime, fd);
                } else if reply.result == NvResultCode::Success
                    && self.nvdrv.device_for_fd(fd) == Some(NvDrvDevice::NvHostGpu)
                    && command == crate::nvdrv::NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER
                    && read_u32(&input, 16) == Some(0)
                {
                    self.clear_nvdrv_gpu_error_events(process, sync_runtime, fd);
                } else if reply.result == NvResultCode::Success
                    && self.nvdrv.device_for_fd(fd) == Some(NvDrvDevice::NvHostCtrl)
                    && (
                        command == crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_SYNCPT_INCR
                        || matches!(
                            command,
                            crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_REGISTER
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_UNREGISTER
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_SIGNAL
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_WAIT
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_KILL
                        )
                    )
                {
                    self.refresh_nvdrv_events(process, sync_runtime);
                } else if matches!(
                    reply.result, NvResultCode::IoctlFailed | NvResultCode::ResourceError,
                ) && self.nvdrv.device_for_fd(fd) == Some(NvDrvDevice::NvHostGpu) {
                    self.signal_nvdrv_gpu_error_events(process, sync_runtime, fd);
                }
                if let Some(output_buffer) = output_buffer {
                    if reply.result == NvResultCode::Success || !reply.output.is_empty() {
                        if reply.output.len() != command_size
                            || output_buffer.size < reply.output.len() as u64
                        {
                            write_u32(body, 0, NvResultCode::InvalidSize as u32);
                        } else {
                            // EVENT_WAIT may return Timeout while still carrying
                            // the allocated event id in its in/out ioctl buffer.
                            write_nvdrv_output(process, output_buffer, &reply.output)?;
                            write_u32(body, 0, reply.result as u32);
                        }
                    } else {
                        write_u32(body, 0, reply.result as u32);
                    }
                } else {
                    write_u32(body, 0, reply.result as u32);
                }
                *body_len = 4;
            }
            // INvDrvServices::Close(fd).
            2 => {
                validate_nvdrv_payload(payload, 4)?;
                if request.send_count != 0 || request.receive_count != 0
                    || request.exchange_count != 0 || request.receive_static_mode != 0
                    || request.receive_static_count != 0
                    || request.pointer_count != 0 || request.copy_count != 0
                    || request.move_count != 0
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let fd = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let result = {
                    let mut memory = ProcessNvDrvMemoryApi::new(
                        process, gpu_memory_map, maxwell,
                    );
                    self.nvdrv.close(fd, &mut memory)
                };
                let code = result.map_or_else(|error| error.result(), |_| NvResultCode::Success);
                if code == NvResultCode::Success {
                    self.close_nvdrv_events_for_fd(process, sync_runtime, fd);
                }
                write_u32(body, 0, code as u32);
                *body_len = 4;
            }
            // INvDrvServices::Initialize(u32 size, copy process, copy transfer-memory).
            // Only the current process pseudo-handle or an exact process object
            // already owned by this guest may be supplied. Both handles must be
            // copy descriptors; moved/foreign/stale handles fail closed.
            3 => {
                validate_nvdrv_payload(payload, 4)?;
                if request.copy_count != 2 || request.move_count != 0 || request.has_pid
                    || request.pointer_count != 0 || request.send_count != 0
                    || request.receive_count != 0 || request.exchange_count != 0
                    || request.receive_static_mode != 0
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let process_handle = request.copy_handles[0];
                let process_id = if process_handle == CUR_PROCESS_HANDLE {
                    process.address_space_owner_process_id()
                } else {
                    process.resolve_process_handle(process_handle)
                        .map_err(|_| HorizonIpcError::InvalidHandle)?
                };
                if process_id == 0 || process_id != process.address_space_owner_process_id() {
                    return Err(HorizonIpcError::InvalidHandle);
                }
                let transfer_handle = request.copy_handles[1];
                let requested_size = read_u32(payload, 0)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                let retained_handle = if self.nvdrv.initialization().is_none() {
                    if self.nvdrv_transfer_memory_handle.is_some() {
                        return Err(HorizonIpcError::InvalidState);
                    }
                    Some(process.duplicate_handle(transfer_handle)
                        .map_err(|_| HorizonIpcError::InvalidHandle)?)
                } else {
                    if self.nvdrv_transfer_memory_handle.is_none() {
                        return Err(HorizonIpcError::InvalidState);
                    }
                    None
                };
                let effective_handle = retained_handle.unwrap_or(transfer_handle);
                let transfer_memory = match process.transfer_memory_info(effective_handle) {
                    Ok(info) => info,
                    Err(_) => {
                        if let Some(handle) = retained_handle {
                            let _ = process.close_handle(handle);
                        }
                        return Err(HorizonIpcError::InvalidHandle);
                    }
                };
                let initialize = self.nvdrv.initialize(process_id, transfer_memory, requested_size);
                let result = match initialize {
                    Ok(()) => {
                        if let Some(handle) = retained_handle {
                            self.nvdrv_transfer_memory_handle = Some(handle);
                        }
                        NvResultCode::Success
                    }
                    Err(error) => {
                        if let Some(handle) = retained_handle {
                            let _ = process.close_handle(handle);
                        }
                        error.result()
                    }
                };
                write_u32(body, 0, result as u32);
                *body_len = 4;
            }
            // INvDrvServices::QueryEvent(fd, event_id) -> (result, copy event handle).
            4 => {
                validate_nvdrv_payload(payload, 8)?;
                if request.has_pid || request.copy_count != 0 || request.move_count != 0
                    || !nvdrv_request_has_no_buffers(request)
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let fd = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let event_id = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                match self.query_nvdrv_event(process, sync_runtime, fd, event_id) {
                    Ok(handle) => {
                        write_u32(body, 0, NvResultCode::Success as u32);
                        *output_handle = Some((handle, true));
                    }
                    Err(error) => write_u32(body, 0, error as u32),
                }
                *body_len = 4;
            }
            // INvDrvServices::MapSharedMem(fd, nvmap_handle, copy transfer-memory).
            // The NvMap device attaches the exact transfer-memory range as a
            // generation-checked GPU allocation; NvMap FREE owns its reclamation.
            5 => {
                validate_nvdrv_payload(payload, 8)?;
                if request.has_pid || request.copy_count != 1 || request.move_count != 0
                    || !nvdrv_request_has_no_buffers(request)
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let fd = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let nvmap_handle = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                let result = match process.transfer_memory_info(request.copy_handles[0]) {
                    Err(_) => Err(NvDrvError::InvalidState),
                    Ok(transfer_memory)
                        if transfer_memory.source_process_id
                            != process.address_space_owner_process_id()
                            || transfer_memory.source_process_generation
                                != process.process_object_generation() =>
                    {
                        Err(NvDrvError::InvalidState)
                    }
                    Ok(transfer_memory) => {
                        let mut memory = ProcessNvDrvMemoryApi::new(
                            process, gpu_memory_map, maxwell,
                        );
                        self.nvdrv.map_shared_memory(fd, nvmap_handle, transfer_memory, &mut memory)
                    }
                };
                let code = result.map_or_else(|error| error.result(), |_| NvResultCode::Success);
                write_u32(body, 0, code as u32);
                *body_len = 4;
            }
            // INvDrvServices::GetStatus() -> (NvDrvStatus[0x10], result).
            6 => {
                if !payload.is_empty() || request.has_pid || request.copy_count != 0
                    || request.move_count != 0 || !nvdrv_request_has_no_buffers(request)
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let status = self.nvdrv.status();
                body[..status.len()].copy_from_slice(&status);
                let result = if self.nvdrv.initialization().is_some() {
                    NvResultCode::Success
                } else {
                    NvResultCode::NotInitialized
                };
                write_u32(body, status.len(), result as u32);
                *body_len = status.len() + 4;
            }
            // SetAruidWithoutCheck(u64 aruid). It is checked against this
            // process identity because this runtime does not expose applet
            // resource identities independently from the guest process.
            7 => {
                validate_nvdrv_payload(payload, 8)?;
                if request.has_pid || request.copy_count != 0 || request.move_count != 0
                    || !nvdrv_request_has_no_buffers(request)
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let aruid = read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let result = if aruid != process.address_space_owner_process_id() {
                    NvResultCode::InvalidState
                } else {
                    self.nvdrv.set_aruid(aruid)
                        .map_or_else(|error| error.result(), |_| NvResultCode::Success)
                };
                write_u32(body, 0, result as u32);
                *body_len = 4;
            }
            // SetAruid(PID descriptor, u64 aruid).
            8 => {
                validate_nvdrv_payload(payload, 8)?;
                if !request.has_pid || request.copy_count != 0 || request.move_count != 0
                    || !nvdrv_request_has_no_buffers(request)
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let aruid = read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let result = if request.process_id != Some(process.address_space_owner_process_id())
                    || aruid != process.address_space_owner_process_id()
                {
                    NvResultCode::InvalidState
                } else {
                    self.nvdrv.set_aruid(aruid)
                        .map_or_else(|error| error.result(), |_| NvResultCode::Success)
                };
                write_u32(body, 0, result as u32);
                *body_len = 4;
            }
            // DumpStatus has no parameters and intentionally produces no body.
            9 => {
                if !payload.is_empty() || request.has_pid || request.copy_count != 0
                    || request.move_count != 0 || !nvdrv_request_has_no_buffers(request)
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
            }
            // InitializeDevtools(copy transfer-memory, size). The debug-memory
            // service is not present in the retail runtime, so validate the
            // supplied capability and return NotSupported without side effects.
            10 => {
                validate_nvdrv_payload(payload, 4)?;
                if request.has_pid || request.copy_count != 1 || request.move_count != 0
                    || !nvdrv_request_has_no_buffers(request)
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let size = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let result = match process.transfer_memory_info(request.copy_handles[0]) {
                    Ok(info) if size != 0 && size as u64 <= info.size => NvResultCode::NotSupported,
                    Ok(_) => NvResultCode::InvalidSize,
                    Err(_) => NvResultCode::InvalidState,
                };
                write_u32(body, 0, result as u32);
                *body_len = 4;
            }
            // INvDrvServices::Ioctl2(fd, request, argp, inline-input, output).
            // Bounded GPFIFO2 and its retry variant share one checked
            // submission decoder and fence-completion path.
            11 => {
                if request.copy_count != 0 || request.move_count != 0 {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                if request.pointer_count != 2 || request.exchange_count != 0
                    || request.send_count != 2 || request.receive_count != 1
                    || request.receive_static_count != 1 || request.receive_static_mode != 3
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let fd = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let command = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                let direction = (command >> 30) & 0x3;
                let command_size = ((command >> 16) & 0x3FFF) as usize;
                if command_size != 24 {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let output_size = if direction & 2 != 0 { command_size } else { 0 };
                let input_size = if direction & 1 != 0 { command_size } else { 0 };
                validate_nvdrv_auto_buffer_payload(payload, 8, output_size)?;
                let header = read_nvdrv_auto_input(
                    process, request, 0, Some(input_size), MAXIMUM_NVDRV_IOCTL_BYTES,
                )?;
                if header.len() != 24 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let inline_input = read_nvdrv_auto_input(
                    process, request, 1, None, MAX_NVHOST_GPFIFO_INLINE_BYTES,
                )?;
                let output_buffer = select_nvdrv_auto_output_buffer(request, output_size)?;
                if let Some(buffer) = output_buffer {
                    validate_nvdrv_output_buffer(process, buffer, 24)?;
                }
                let reply = {
                    let mut memory = ProcessNvDrvMemoryApi::new(
                        process, gpu_memory_map, maxwell,
                    );
                    self.nvdrv.ioctl2(fd, command, &header, &inline_input, &mut memory)
                };
                if matches!(
                    reply.result, NvResultCode::IoctlFailed | NvResultCode::ResourceError,
                ) && self.nvdrv.device_for_fd(fd) == Some(NvDrvDevice::NvHostGpu) {
                    self.signal_nvdrv_gpu_error_events(process, sync_runtime, fd);
                }
                if !reply.output.is_empty() {
                    let output_buffer = output_buffer.ok_or(HorizonIpcError::InvalidMessage)?;
                    if reply.output.len() > 24 || reply.output.len() as u64 > output_buffer.size {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    write_nvdrv_output(process, output_buffer, &reply.output)?;
                }
                write_u32(body, 0, reply.result as u32);
                *body_len = 4;
            }
            // Ioctl3: one type-0x21 input and two type-0x22 output buffers.
            // GM20B characteristics and TPC-mask requests split the argument
            // response from their documented inline output payload.
            12 => {
                if request.copy_count != 0 || request.move_count != 0 || request.has_pid
                    || request.pointer_count != 1 || request.send_count != 1
                    || request.receive_count != 2 || request.receive_static_count != 2
                    || request.receive_static_mode != 4 || request.exchange_count != 0
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                validate_nvdrv_payload(payload, 8)?;
                let fd = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let command = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                let direction = (command >> 30) & 0x3;
                let command_size = ((command >> 16) & 0x3FFF) as usize;
                if command_size == 0 || command_size > MAXIMUM_NVDRV_IOCTL_BYTES {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let input_size = if direction & 1 != 0 { command_size } else { 0 };
                let output_size = if direction & 2 != 0 { command_size } else { 0 };
                let input = read_nvdrv_auto_input(
                    process, request, 0,
                    (input_size != 0).then_some(input_size),
                    MAXIMUM_NVDRV_IOCTL_BYTES,
                )?;
                let output_buffer = select_nvdrv_auto_output_buffer_at(
                    request, 0, Some(output_size),
                )?;
                let extra_output = select_nvdrv_auto_output_buffer_at(request, 1, None)?;
                if let Some(buffer) = output_buffer {
                    validate_nvdrv_output_buffer(process, buffer, command_size)?;
                }

                let device = self.nvdrv.device_for_fd(fd);
                if let Some(extra) = extra_output {
                    let required_size = if device == Some(NvDrvDevice::NvHostCtrlGpu)
                        && command == crate::nvdrv::NVHOST_CTRL_GPU_GET_CHARACTERISTICS
                    {
                        Some(160usize)
                    } else if device == Some(NvDrvDevice::NvHostCtrlGpu)
                        && command == crate::nvdrv::NVHOST_CTRL_GPU_GET_TPC_MASKS
                    {
                        Some(4usize)
                    } else {
                        None
                    }.ok_or(HorizonIpcError::UnsupportedMessage)?;
                    if extra.size != required_size as u64 {
                        return Err(HorizonIpcError::InvalidPointer);
                    }
                    validate_nvdrv_output_buffer(process, extra, required_size)?;
                    let primary = output_buffer.ok_or(HorizonIpcError::InvalidPointer)?;
                    let primary_end = primary.address.checked_add(primary.size)
                        .ok_or(HorizonIpcError::InvalidPointer)?;
                    let extra_end = extra.address.checked_add(extra.size)
                        .ok_or(HorizonIpcError::InvalidPointer)?;
                    if primary.address < extra_end && extra.address < primary_end {
                        return Err(HorizonIpcError::InvalidPointer);
                    }
                }
                let is_ctrl_gpu = device == Some(NvDrvDevice::NvHostCtrlGpu);
                let mut inline_reply = Vec::new();
                let reply = if is_ctrl_gpu
                    && command == crate::nvdrv::NVHOST_CTRL_GPU_GET_CHARACTERISTICS
                {
                    // Ioctl3 keeps the full 176-byte argp structure in its
                    // primary input/output buffers and duplicates the 160-byte
                    // GM20B characteristics payload into inline_output.
                    if command_size != 176 || input.len() != 176
                        || extra_output.is_none_or(|buffer| buffer.size != 160)
                    {
                        NvDrvReply {
                            result: NvResultCode::InvalidSize,
                            output: Vec::new(),
                        }
                    } else {
                        let mut memory = ProcessNvDrvMemoryApi::new(
                            process, gpu_memory_map, maxwell,
                        );
                        let raw = self.nvdrv.ioctl(fd, command, &input, &mut memory);
                        if raw.result == NvResultCode::Success && raw.output.len() == 176 {
                            inline_reply.try_reserve_exact(160)
                                .map_err(|_| HorizonIpcError::OutOfResource)?;
                            inline_reply.extend_from_slice(&raw.output[16..176]);
                            raw
                        } else if raw.result == NvResultCode::Success {
                            NvDrvReply {
                                result: NvResultCode::InvalidSize,
                                output: Vec::new(),
                            }
                        } else {
                            raw
                        }
                    }
                } else if is_ctrl_gpu
                    && command == crate::nvdrv::NVHOST_CTRL_GPU_GET_TPC_MASKS
                {
                    let mut memory = ProcessNvDrvMemoryApi::new(
                        process, gpu_memory_map, maxwell,
                    );
                    let mut raw = self.nvdrv.ioctl(fd, command, &input, &mut memory);
                    if raw.result == NvResultCode::Success {
                        if let Some(buffer) = extra_output {
                            if buffer.size != 4 || raw.output.len() != 24 {
                                raw = NvDrvReply {
                                    result: NvResultCode::InvalidSize,
                                    output: Vec::new(),
                                };
                            } else {
                                inline_reply.try_reserve_exact(4)
                                    .map_err(|_| HorizonIpcError::OutOfResource)?;
                                inline_reply.extend_from_slice(&raw.output[16..20]);
                            }
                        }
                    }
                    raw
                } else if extra_output.is_some() {
                    NvDrvReply {
                        result: NvResultCode::NotSupported,
                        output: Vec::new(),
                    }
                } else {
                    let mut memory = ProcessNvDrvMemoryApi::new(
                        process, gpu_memory_map, maxwell,
                    );
                    self.nvdrv.ioctl(fd, command, &input, &mut memory)
                };

                if reply.result == NvResultCode::Success
                    && device == Some(NvDrvDevice::NvHostCtrl)
                    && (
                        command == crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_SYNCPT_INCR
                        || matches!(
                            command,
                            crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_REGISTER
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_UNREGISTER
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_SIGNAL
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_WAIT
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC
                                | crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_KILL
                        )
                    )
                {
                    self.refresh_nvdrv_events(process, sync_runtime);
                } else if matches!(
                    reply.result, NvResultCode::IoctlFailed | NvResultCode::ResourceError,
                ) && device == Some(NvDrvDevice::NvHostGpu) {
                    self.signal_nvdrv_gpu_error_events(process, sync_runtime, fd);
                }

                if let Some(buffer) = output_buffer {
                    if reply.result == NvResultCode::Success || !reply.output.is_empty() {
                        if reply.output.len() != command_size {
                            write_u32(body, 0, NvResultCode::InvalidSize as u32);
                        } else {
                            // Preserve EventWait's timeout status and its
                            // in/out event-id payload as separate outputs.
                            write_nvdrv_output(process, buffer, &reply.output)?;
                            if let Some(extra_buffer) = extra_output {
                                if inline_reply.is_empty() {
                                    write_u32(body, 0, NvResultCode::InvalidSize as u32);
                                } else {
                                    write_nvdrv_output(process, extra_buffer, &inline_reply)?;
                                    write_u32(body, 0, reply.result as u32);
                                }
                            } else {
                                write_u32(body, 0, reply.result as u32);
                            }
                        }
                    } else {
                        write_u32(body, 0, reply.result as u32);
                    }
                } else {
                    write_u32(body, 0, reply.result as u32);
                }
                *body_len = 4;
            }
            // SetGraphicsFirmwareMemoryMarginEnabled(u64). The platform
            // configuration gate is not exposed; the guest flag is retained.
            13 => {
                validate_nvdrv_payload(payload, 8)?;
                if request.has_pid || request.copy_count != 0 || request.move_count != 0
                    || !nvdrv_request_has_no_buffers(request)
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let configuration = read_u64(payload, 0)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                self.nvdrv.finish_initialize(configuration);
            }
            _ => {
                write_u32(body, 0, NvResultCode::NotSupported as u32);
                *body_len = 4;
            }
        }
        Ok(())
    }

    fn map_shared_memory(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let Ok(handle) = u32::try_from(context.x[0]) else {
            return GuestSyncSvcResult::InvalidHandle as u32;
        };
        let object = match process.handle_object(handle) {
            Ok(object) => object,
            Err(_) => return GuestSyncSvcResult::InvalidHandle as u32,
        };
        let GuestHandleObject::SharedMemory { object_id } = object else {
            return GuestSyncSvcResult::InvalidHandle as u32;
        };
        if object_id == 0 {
            return GuestSyncSvcResult::InvalidHandle as u32;
        }
        let address = context.x[1];
        let size = match usize::try_from(context.x[2]) {
            Ok(size) => size,
            Err(_) => return GuestSyncSvcResult::OutOfRange as u32,
        };
        let permission = match u32::try_from(context.x[3]) {
            Ok(permission) => permission,
            Err(_) => return GuestSyncSvcResult::InvalidState as u32,
        };
        if address == 0 || address % PAGE_SIZE as u64 != 0 {
            return ((102 << 9) | 1) as u32;
        }
        if size == 0 || size % PAGE_SIZE != 0 {
            return ((101 << 9) | 1) as u32;
        }
        if let Some(shared) = self.kernel_shared_memories.iter_mut()
            .find(|shared| shared.object_id() == object_id)
        {
            if size != shared.size() {
                return ((101 << 9) | 1) as u32;
            }
            let process_id = process.address_space_owner_process_id();
            let process_generation = process.process_object_generation();
            let Some(memory) = process.address_space_mut() else {
                return GuestSyncSvcResult::InvalidState as u32;
            };
            return match shared.map_into_for_process(
                process_id,
                process_generation,
                memory, address, size, permission,
            ) {
                Ok(()) => 0,
                Err(KernelSharedMemoryError::InvalidPermission) => ((108 << 9) | 1) as u32,
                Err(KernelSharedMemoryError::InvalidArgument) => ((101 << 9) | 1) as u32,
                Err(KernelSharedMemoryError::InvalidMapping)
                | Err(KernelSharedMemoryError::Memory(MemoryError::OverlappingMapping)) => {
                    ((106 << 9) | 1) as u32
                }
                Err(_) => GuestSyncSvcResult::OutOfResource as u32,
            };
        }
        if size != HID_SHARED_MEMORY_SIZE {
            return ((101 << 9) | 1) as u32;
        }
        let shared = match self.hid_shared_memory.as_mut()
            .filter(|shared| shared.object_id() == object_id)
        {
            Some(shared) => shared,
            None => match self.imported_shared_memories.iter_mut()
                .find(|shared| shared.object_id() == object_id)
            {
                Some(shared) => shared,
                None => return GuestSyncSvcResult::InvalidHandle as u32,
            },
        };
        let Some(memory) = process.address_space_mut() else {
            return GuestSyncSvcResult::InvalidState as u32;
        };
        match shared.map_into(memory, address, size, permission) {
            Ok(()) => 0,
            Err(HidSharedMemoryError::InvalidPermission) => ((108 << 9) | 1) as u32,
            Err(HidSharedMemoryError::InvalidAddress) => ((102 << 9) | 1) as u32,
            Err(HidSharedMemoryError::Memory(MemoryError::OverlappingMapping))
            | Err(HidSharedMemoryError::InvalidMapping) => ((106 << 9) | 1) as u32,
            Err(_) => GuestSyncSvcResult::OutOfResource as u32,
        }
    }

    fn unmap_shared_memory(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let Ok(handle) = u32::try_from(context.x[0]) else {
            return GuestSyncSvcResult::InvalidHandle as u32;
        };
        let object = match process.handle_object(handle) {
            Ok(object) => object,
            Err(_) => return GuestSyncSvcResult::InvalidHandle as u32,
        };
        let GuestHandleObject::SharedMemory { object_id } = object else {
            return GuestSyncSvcResult::InvalidHandle as u32;
        };
        if object_id == 0 {
            return GuestSyncSvcResult::InvalidHandle as u32;
        }
        let address = context.x[1];
        let size = match usize::try_from(context.x[2]) {
            Ok(size) => size,
            Err(_) => return GuestSyncSvcResult::OutOfRange as u32,
        };
        if address == 0 || address % PAGE_SIZE as u64 != 0 {
            return ((102 << 9) | 1) as u32;
        }
        if size == 0 || size % PAGE_SIZE != 0 {
            return ((101 << 9) | 1) as u32;
        }
        if let Some(shared) = self.kernel_shared_memories.iter_mut()
            .find(|shared| shared.object_id() == object_id)
        {
            if size != shared.size() {
                return ((101 << 9) | 1) as u32;
            }
            let Some(memory) = process.address_space_mut() else {
                return GuestSyncSvcResult::InvalidState as u32;
            };
            return match shared.unmap_from(memory, address, size) {
                Ok(()) => 0,
                Err(KernelSharedMemoryError::InvalidArgument) => ((101 << 9) | 1) as u32,
                Err(KernelSharedMemoryError::InvalidMapping)
                | Err(KernelSharedMemoryError::Memory(MemoryError::MissingMapping)) => {
                    ((106 << 9) | 1) as u32
                }
                Err(_) => GuestSyncSvcResult::InvalidState as u32,
            };
        }
        if size != HID_SHARED_MEMORY_SIZE {
            return ((101 << 9) | 1) as u32;
        }
        let shared = match self.hid_shared_memory.as_mut()
            .filter(|shared| shared.object_id() == object_id)
        {
            Some(shared) => shared,
            None => match self.imported_shared_memories.iter_mut()
                .find(|shared| shared.object_id() == object_id)
            {
                Some(shared) => shared,
                None => return GuestSyncSvcResult::InvalidHandle as u32,
            },
        };
        let Some(memory) = process.address_space_mut() else {
            return GuestSyncSvcResult::InvalidState as u32;
        };
        match shared.unmap_from(memory, address, size) {
            Ok(()) => 0,
            Err(HidSharedMemoryError::Memory(MemoryError::MissingMapping))
            | Err(HidSharedMemoryError::InvalidMapping) => ((106 << 9) | 1) as u32,
            Err(_) => GuestSyncSvcResult::InvalidState as u32,
        }
    }

    pub fn abi_self_check() -> bool {
        MAXIMUM_SESSIONS == 16
            && MAXIMUM_DOMAIN_OBJECTS == 8
            && MAXIMUM_DOMAIN_INPUT_OBJECTS == 9
            && CMIF_MAXIMUM_DOMAIN_OBJECT_ALIGNMENT_TAIL == 19
            && MAXIMUM_MAPPED_BUFFERS == 4
            && MAXIMUM_RECEIVE_STATIC_BUFFERS == 13
            && HIPC_MESSAGE_SIZE == 0x100
            && CMIF_HEADER_SIZE == 0x10
            && DOMAIN_HEADER_SIZE == 0x10
            && SVC_CONNECT_TO_NAMED_PORT == 0x1F
            && SVC_SEND_SYNC_REQUEST == 0x21
            && SVC_MAP_SHARED_MEMORY == 0x13
            && SVC_UNMAP_SHARED_MEMORY == 0x14
            && SVC_CLOSE_HANDLE == 0x16
            && SVC_CREATE_SHARED_MEMORY == 0x50
            && SVC_CREATE_TRANSFER_MEMORY == 0x15
            && SVC_MAP_TRANSFER_MEMORY == 0x51
            && SVC_UNMAP_TRANSFER_MEMORY == 0x52
            && HIPC_TIPC_CLOSE == 15
            && HIPC_TIPC_COMMAND_BASE == 16
            && CUR_PROCESS_HANDLE == 0xFFFF_8001
            && MAXIMUM_COPY_HANDLES == 4
            && MAXIMUM_MOVE_HANDLES == 4
            && CMIF_SFCI == 0x4943_4653
            && CMIF_SFCO == 0x4F43_4653
            && TLS_IPC_BUFFER_OFFSET == 0x80
    }
}

impl CmifReply {
    fn empty() -> Self {
        Self {
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: 0,
            output_handle: None,
            tipc: false,
        }
    }
}

fn hipc_receive_list_offset(
    bytes: &[u8; HIPC_MESSAGE_SIZE],
    minimum_offset: usize,
) -> Option<usize> {
    let word1 = read_u32(bytes, 4)?;
    let offset_words = ((word1 >> 20) & 0x7FF) as usize;
    let offset = if offset_words == 0 {
        minimum_offset
    } else {
        offset_words.checked_mul(4)?
    };
    (offset >= minimum_offset).then_some(offset)
}

/// Return the end of the serialized HIPC message, including raw-data padding.
fn hipc_message_size_bytes(bytes: &[u8; HIPC_MESSAGE_SIZE]) -> Option<usize> {
    let word0 = read_u32(bytes, 0)?;
    let word1 = read_u32(bytes, 4)?;
    let pointer_count = ((word0 >> 16) & 0xF) as usize;
    let send_count = ((word0 >> 20) & 0xF) as usize;
    let receive_count = ((word0 >> 24) & 0xF) as usize;
    let exchange_count = ((word0 >> 28) & 0xF) as usize;
    let raw_total = ((word1 & 0x3FF) as usize).checked_mul(4)?;
    let has_handle_desc = (word1 & (1 << 31)) != 0;
    let mut cursor = 8usize;
    if has_handle_desc {
        let header = read_u32(bytes, cursor)?;
        cursor = cursor.checked_add(4)?;
        let has_pid = header & 1 != 0;
        let copy_count = ((header >> 1) & 0xF) as usize;
        let move_count = ((header >> 5) & 0xF) as usize;
        if copy_count > MAXIMUM_COPY_HANDLES || move_count > MAXIMUM_MOVE_HANDLES {
            return None;
        }
        if has_pid {
            cursor = cursor.checked_add(8)?;
        }
        cursor = cursor.checked_add(copy_count.checked_add(move_count)?.checked_mul(4)?)?;
    }
    cursor = cursor.checked_add(pointer_count.checked_mul(8)?)?;
    cursor = cursor.checked_add(send_count.checked_mul(12)?)?;
    cursor = cursor.checked_add(receive_count.checked_mul(12)?)?;
    cursor = cursor.checked_add(exchange_count.checked_mul(12)?)?;
    cursor.checked_add(raw_total)
}

fn parse_hipc_request(
    tls_address: u64,
    bytes: &[u8; HIPC_MESSAGE_SIZE],
) -> Option<ParsedHipcMessage> {
    let word0 = read_u32(bytes, 0)?;
    let word1 = read_u32(bytes, 4)?;
    let message_type = (word0 & 0xFFFF) as u16;
    let pointer_count = ((word0 >> 16) & 0xF) as usize;
    let send_count = ((word0 >> 20) & 0xF) as usize;
    let receive_count = ((word0 >> 24) & 0xF) as usize;
    let exchange_count = ((word0 >> 28) & 0xF) as usize;
    let raw_total = ((word1 & 0x3FF) as usize).checked_mul(4)?;
    let receive_static_mode = ((word1 >> 10) & 0xF) as usize;
    let has_handle_desc = (word1 & (1 << 31)) != 0;
    if pointer_count > MAXIMUM_POINTER_BUFFERS
        || send_count > MAXIMUM_MAPPED_BUFFERS
        || receive_count > MAXIMUM_MAPPED_BUFFERS
        || exchange_count > MAXIMUM_MAPPED_BUFFERS
        || (word1 & 0x000F_C000) != 0
    {
        return None;
    }

    let mut cursor = 8usize;
    let mut has_pid = false;
    let mut process_id = None;
    let mut copy_handles = [0u32; MAXIMUM_COPY_HANDLES];
    let mut copy_count = 0usize;
    let mut move_handles = [0u32; MAXIMUM_MOVE_HANDLES];
    let mut move_count = 0usize;
    if has_handle_desc {
        let header = read_u32(bytes, cursor)?;
        cursor = cursor.checked_add(4)?;
        has_pid = (header & 1) != 0;
        copy_count = ((header >> 1) & 0xF) as usize;
        move_count = ((header >> 5) & 0xF) as usize;
        if copy_count > MAXIMUM_COPY_HANDLES
            || move_count > MAXIMUM_MOVE_HANDLES
            || (header & 0xFFFF_FE00) != 0
        {
            return None;
        }
        if has_pid {
            process_id = Some(read_u64(bytes, cursor)?);
            cursor = cursor.checked_add(8)?;
        }
        for handle in copy_handles.iter_mut().take(copy_count) {
            *handle = read_u32(bytes, cursor)?;
            cursor = cursor.checked_add(4)?;
        }
        for handle in move_handles.iter_mut().take(move_count) {
            *handle = read_u32(bytes, cursor)?;
            cursor = cursor.checked_add(4)?;
        }
    }
    let mut pointer_buffers = [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS];
    for index in 0..pointer_count {
        let word0 = u64::from(read_u32(bytes, cursor)?);
        let word1 = u64::from(read_u32(bytes, cursor.checked_add(4)?)?);
        let address = word1
            | ((word0 << 20) & 0x000F_0000_0000)
            | ((word0 << 30) & 0x0070_0000_0000);
        // Pointer0: 4-bit index, reserved bits 4..5 and 9..11,
        // 7 high address bits, and a 16-bit size.
        if (word0 as u32) & 0x0E30 != 0 {
            return None;
        }
        let descriptor_index = (word0 as u32) & 0x0F;
        let size = (word0 >> 16) & 0xFFFF;
        pointer_buffers[index] = GuestIpcPointerBuffer {
            address,
            index: descriptor_index,
            size,
        };
        cursor = cursor.checked_add(8)?;
    }
    let mut send_buffers = [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS];
    for buffer in send_buffers.iter_mut().take(send_count) {
        *buffer = parse_hipc_mapped_buffer(bytes, cursor)?;
        cursor = cursor.checked_add(12)?;
    }
    let mut receive_buffers = [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS];
    for buffer in receive_buffers.iter_mut().take(receive_count) {
        *buffer = parse_hipc_mapped_buffer(bytes, cursor)?;
        cursor = cursor.checked_add(12)?;
    }
    let mut exchange_buffers = [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS];
    for buffer in exchange_buffers.iter_mut().take(exchange_count) {
        *buffer = parse_hipc_mapped_buffer(bytes, cursor)?;
        cursor = cursor.checked_add(12)?;
    }
    if cursor > HIPC_MESSAGE_SIZE {
        return None;
    }

    // ReceiveListData follows the complete raw-data word area. Mode 1 uses
    // inline data and has no descriptor. Mode 2 describes exactly one
    // ReceiveListData entry; modes 3..15 encode (mode - 2) entries.
    let receive_static_count = match receive_static_mode {
        0 | 1 => 0,
        2 => 1,
        mode => mode.checked_sub(2)?,
    };
    if receive_static_count > MAXIMUM_RECEIVE_STATIC_BUFFERS {
        return None;
    }
    let raw_end = cursor.checked_add(raw_total)?;
    if raw_end > HIPC_MESSAGE_SIZE {
        return None;
    }
    let receive_list_offset = hipc_receive_list_offset(bytes, raw_end)?;
    let mut receive_static_buffers =
        [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS];
    for (index, buffer) in receive_static_buffers.iter_mut()
        .take(receive_static_count).enumerate()
    {
        let descriptor_offset = receive_list_offset.checked_add(index.checked_mul(8)?)?;
        *buffer = parse_hipc_receive_static(bytes, descriptor_offset)?;
    }
    let receive_static_end = receive_list_offset
        .checked_add(receive_static_count.checked_mul(8)?)?;
    if receive_static_count != 0 && receive_static_end > HIPC_MESSAGE_SIZE {
        return None;
    }

    // CMIF aligns its serialized data start to 16 bytes. TIPC uses the
    // HIPC data-word area directly, without the CMIF alignment prefix.
    // Close requests may carry no data words at all.
    let (raw_start, raw_len) = if raw_total == 0 {
        (cursor, 0)
    } else if message_type >= HIPC_TIPC_COMMAND_BASE {
        (cursor, raw_total)
    } else {
        let absolute = (tls_address as usize).checked_add(cursor)?;
        let aligned_absolute = absolute.checked_add(15)? & !15usize;
        let raw_start = aligned_absolute.checked_sub(tls_address as usize)?;
        let pad = raw_start.checked_sub(cursor)?;
        let raw_len = raw_total.checked_sub(pad)?;
        (raw_start, raw_len)
    };
    if raw_start > HIPC_MESSAGE_SIZE || raw_len > HIPC_MESSAGE_SIZE - raw_start {
        return None;
    }

    let mut raw = [0u8; HIPC_MESSAGE_SIZE];
    raw[..raw_len].copy_from_slice(&bytes[raw_start..raw_start + raw_len]);
    Some(ParsedHipcMessage {
        message_type,
        raw,
        raw_len,
        has_pid,
        process_id,
        copy_handles,
        copy_count,
        move_handles,
        move_count,
        pointer_buffers,
        pointer_count,
        send_buffers,
        send_count,
        receive_buffers,
        receive_count,
        exchange_buffers,
        exchange_count,
        receive_static_mode: receive_static_mode as u8,
        receive_static_buffers,
        receive_static_count,
    })
}

#[cfg(test)]
mod copy_handle_descriptor_tests {
    use super::*;

    fn ready_process_for_control_tests() -> GuestProcessSession {
        use crate::guest_memory::{GuestMemory, Permissions};
        use crate::guest_process::GuestThreadState;

        let memory = GuestMemory::new((PAGE_SIZE * 16) as u64).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x71).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process.address_space_mut().unwrap().map(
            0x1000,
            PAGE_SIZE * 4,
            Permissions::READ_WRITE,
            None,
        ).unwrap();
        process.add_thread(
            1,
            crate::a64_cpu::A64State::default(),
            GuestThreadState::Ready,
            32,
            0,
        ).unwrap();
        process.set_thread_resource_lease(1, None, Some(0x1000)).unwrap();
        process
    }

    fn ready_process_for_control_tests_with_id(
        process_id: u64,
    ) -> GuestProcessSession {
        use crate::guest_memory::GuestMemory;

        let memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(process_id).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process
    }

    fn control_request(command_id: u32, payload: Option<u32>) -> ParsedHipcMessage {
        let mut request = ParsedHipcMessage {
            message_type: HIPC_CMIF_CONTROL,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE + payload.map_or(0, |_| 4) + 8,
            has_pid: false,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };
        write_u32(&mut request.raw, 0, CMIF_SFCI);
        write_u32(&mut request.raw, 8, command_id);
        if let Some(value) = payload {
            write_u32(&mut request.raw, CMIF_HEADER_SIZE, value);
        }
        request
    }

    fn sm_tipc_request(command_id: u16, payload: &[u8]) -> ParsedHipcMessage {
        let mut request = ParsedHipcMessage {
            message_type: HIPC_TIPC_COMMAND_BASE + command_id,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: payload.len(),
            has_pid: false,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };
        request.raw[..payload.len()].copy_from_slice(payload);
        request
    }

    fn sm_cmif_request(command_id: u32, payload: &[u8]) -> ParsedHipcMessage {
        let mut request = sm_tipc_request(0, &[]);
        request.message_type = HIPC_CMIF_REQUEST;
        request.raw_len = CMIF_HEADER_SIZE + payload.len();
        write_u32(&mut request.raw, 0, CMIF_SFCI);
        write_u32(&mut request.raw, 8, command_id);
        request.raw[CMIF_HEADER_SIZE..request.raw_len].copy_from_slice(payload);
        request
    }

    fn sm_register_tipc_payload(name: [u8; 8], max_sessions: u32, is_light: bool)
        -> [u8; 16] {
        let mut payload = [0u8; 16];
        payload[..8].copy_from_slice(&name);
        write_u32(&mut payload, 8, max_sessions);
        payload[12] = u8::from(is_light);
        payload
    }

    fn sm_register_cmif_payload(name: [u8; 8], is_light: bool, max_sessions: u32)
        -> [u8; 16] {
        let mut payload = [0u8; 16];
        payload[..8].copy_from_slice(&name);
        payload[8] = u8::from(is_light);
        write_u32(&mut payload, 12, max_sessions);
        payload
    }

    fn register_tipc_sm_client(
        runtime: &mut GuestIpcRuntime,
        process: &mut GuestProcessSession,
        session_index: usize,
    ) {
        let mut request = sm_tipc_request(0, &[]);
        request.has_pid = true;
        let reply = runtime.dispatch_tipc(process, session_index, &request).unwrap();
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_SUCCESS as u32));
    }

    fn register_cmif_sm_client(
        runtime: &mut GuestIpcRuntime,
        process: &mut GuestProcessSession,
        session_index: usize,
    ) {
        let mut request = sm_cmif_request(0, &[]);
        request.has_pid = true;
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let reply = runtime.dispatch_cmif(
            process, session_index, &request,
            &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
        ).unwrap();
        assert_eq!(read_u32(&reply.raw, CMIF_HEADER_SIZE + 8), Some(RESULT_SUCCESS as u32));
    }

    #[test]
    fn tipc_sm_registry_enforces_owner_uniqueness_quota_and_unregister() {
        let mut owner_process = ready_process_for_control_tests();
        let mut client_process = ready_process_for_control_tests();
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let (_, client_sm_handle) = client_runtime.insert_session(
            &mut client_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_sm_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        let client_sm_index = client_runtime.session_index_for_handle(
            &client_process, client_sm_handle,
        ).unwrap();

        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);

        let name = *b"tstsvc01";
        let registration = sm_register_tipc_payload(name, 1, false);
        let request = sm_tipc_request(2, &registration);
        let reply = owner_runtime.dispatch_tipc(
            &mut owner_process, owner_sm_index, &request,
        ).unwrap();
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_SUCCESS as u32));
        let (port_handle, is_copy) = reply.output_handle
            .expect("RegisterService returns a moved server-port handle");
        assert!(!is_copy);
        let GuestHandleObject::ServicePort { object_id: port_object_id } =
            owner_process.handle_object(port_handle).unwrap()
        else {
            panic!("RegisterService must return a typed service-port handle");
        };

        let duplicate = owner_runtime.dispatch_tipc(
            &mut owner_process,
            owner_sm_index,
            &sm_tipc_request(2, &registration),
        ).unwrap();
        assert_eq!(
            read_u32(&duplicate.raw, 0),
            Some(RESULT_SM_ALREADY_REGISTERED as u32),
        );
        assert!(duplicate.output_handle.is_none());

        let foreign_unregister = client_runtime.dispatch_tipc(
            &mut client_process,
            client_sm_index,
            &sm_tipc_request(3, &name),
        ).unwrap();
        assert_eq!(
            read_u32(&foreign_unregister.raw, 0),
            Some(RESULT_SM_NOT_ALLOWED as u32),
        );

        let (get_result, first_client_handle) =
            client_runtime.get_sm_service_handle(&mut client_process, client_sm_index, name);
        assert_eq!(get_result, RESULT_SUCCESS);
        let first_client_handle = first_client_handle.unwrap();
        let first_session_index = client_runtime.session_index_for_handle(
            &client_process, first_client_handle,
        ).unwrap();
        assert_eq!(
            client_runtime.sessions[first_session_index]
                .as_ref().unwrap().registered_service_port_object_id,
            Some(port_object_id),
        );
        let (quota_result, quota_handle) =
            owner_runtime.get_sm_service_handle(&mut owner_process, owner_sm_index, name);
        assert_eq!(quota_result, RESULT_SM_OUT_OF_SESSIONS);
        assert!(quota_handle.is_none());

        client_process.close_handle(first_client_handle).unwrap();
        client_runtime.prune_orphaned_sessions(&mut client_process);
        let (released_quota_result, second_client_handle) =
            owner_runtime.get_sm_service_handle(&mut owner_process, owner_sm_index, name);
        assert_eq!(released_quota_result, RESULT_SUCCESS);
        let second_client_handle = second_client_handle.unwrap();
        owner_process.close_handle(second_client_handle).unwrap();
        owner_runtime.prune_orphaned_sessions(&mut owner_process);

        let unregister = owner_runtime.dispatch_tipc(
            &mut owner_process,
            owner_sm_index,
            &sm_tipc_request(3, &name),
        ).unwrap();
        assert_eq!(read_u32(&unregister.raw, 0), Some(RESULT_SUCCESS as u32));
        assert_eq!(
            owner_process.handle_object(port_handle),
            Err(crate::guest_process::GuestProcessError::Handle(
                crate::guest_handles::GuestHandleError::InvalidHandle,
            )),
        );

        let absent = client_runtime.dispatch_tipc(
            &mut client_process,
            client_sm_index,
            &sm_tipc_request(3, &name),
        ).unwrap();
        assert_eq!(
            read_u32(&absent.raw, 0),
            Some(RESULT_SM_NOT_REGISTERED as u32),
        );
        owner_runtime.release_process_services(&mut owner_process);
        client_runtime.release_process_services(&mut client_process);
    }

    #[test]
    fn sm_registry_acquire_and_liveness_race_with_unregister_without_reviving_port() {
        let mut owner_process = ready_process_for_control_tests_with_id(0xA4D0);
        let mut owner_runtime = GuestIpcRuntime::new();
        let (_, sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let sm_index = owner_runtime.session_index_for_handle(&owner_process, sm_handle).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, sm_index);
        let name = *b"racer001";
        let port_handle = owner_runtime.register_sm_service(
            &mut owner_process, sm_index, name, 16, false,
        ).unwrap();
        let port_object_id = match owner_process.handle_object(port_handle).unwrap() {
            GuestHandleObject::ServicePort { object_id } => object_id,
            _ => unreachable!(),
        };

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let attempts = Arc::new(AtomicUsize::new(0));
        let acquisitions = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(std::sync::Barrier::new(5));
        let mut workers = Vec::new();
        for _ in 0..4 {
            let stop = Arc::clone(&stop);
            let attempts = Arc::clone(&attempts);
            let acquisitions = Arc::clone(&acquisitions);
            let start = Arc::clone(&start);
            workers.push(std::thread::spawn(move || {
                start.wait();
                while !stop.load(Ordering::Acquire) {
                    if let Ok(Some(service)) =
                        GuestIpcRuntime::acquire_sm_service_session(name)
                    {
                        acquisitions.fetch_add(1, Ordering::Relaxed);
                        GuestIpcRuntime::release_sm_service_session(service.port_object_id);
                    }
                    // This read races with acquire/release and the owner's
                    // unregister lock acquisition. It must remain a consistent
                    // registry snapshot and never resurrect a removed entry.
                    let _ = sm_service_port_is_live(port_object_id);
                    attempts.fetch_add(1, Ordering::Release);
                    std::thread::yield_now();
                }
            }));
        }
        start.wait();
        while attempts.load(Ordering::Acquire) < 16 {
            std::thread::yield_now();
        }

        assert_eq!(
            owner_runtime.unregister_sm_service(&mut owner_process, sm_index, name),
            RESULT_SUCCESS,
        );
        stop.store(true, Ordering::Release);
        for worker in workers {
            worker.join().expect("registry stress worker must not panic");
        }

        assert!(acquisitions.load(Ordering::Acquire) > 0);
        assert!(!sm_service_port_is_live(port_object_id));
        assert_eq!(
            GuestIpcRuntime::acquire_sm_service_session(name),
            Ok(None),
        );
        owner_runtime.release_process_services(&mut owner_process);
    }

    #[test]
    fn registered_service_port_owner_handle_can_move_to_worker_without_moving_registration() {
        let mut owner_process = ready_process_for_control_tests_with_id(0xA4C0);
        let mut client_process = ready_process_for_control_tests_with_id(0xA4C1);
        let mut worker_process = ready_process_for_control_tests_with_id(0xA4C2);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let mut worker_runtime = GuestIpcRuntime::new();
        let mut owner_sync = GuestSyncRuntime::new();
        let mut worker_sync = GuestSyncRuntime::new();

        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let (_, client_sm_handle) = client_runtime.insert_session(
            &mut client_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_sm_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        let client_sm_index = client_runtime.session_index_for_handle(
            &client_process, client_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);

        let name = *b"movport1";
        let owner_port_handle = owner_runtime.register_sm_service(
            &mut owner_process, owner_sm_index, name, 2, false,
        ).unwrap();
        let port_object_id = match owner_process.handle_object(owner_port_handle).unwrap() {
            GuestHandleObject::ServicePort { object_id } => object_id,
            _ => unreachable!(),
        };

        // A real move descriptor exports the owner anchor and installs a
        // receiver-local alias. Consume the sender handle after import succeeds.
        let transfers = capture_ipc_handle_values(
            &owner_runtime, &owner_process, &owner_sync, &[], &[owner_port_handle],
        ).unwrap();
        let mut descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut descriptor, 4, 1 << 31);
        write_u32(&mut descriptor, 8, 1 << 5);
        write_u32(&mut descriptor, 12, owner_port_handle);
        let imported = import_ipc_handle_transfers(
            &mut worker_runtime, &mut worker_process, Some(&mut worker_sync),
            &mut descriptor, &transfers, true,
        ).unwrap();
        let worker_port_handle = imported[0];
        assert_eq!(
            worker_process.handle_object(worker_port_handle),
            Ok(GuestHandleObject::ServicePort { object_id: port_object_id }),
        );
        assert_eq!(
            owner_sync.close_ipc_handles_batch(&mut owner_process, &[owner_port_handle]),
            GuestSyncSvcResult::Success,
        );
        owner_runtime.prune_orphaned_sessions(&mut owner_process);
        assert!(owner_process.handle_object(owner_port_handle).is_err());
        assert!(sm_service_port_is_live(port_object_id));
        assert!(owner_runtime.owned_sm_services.iter().flatten()
            .any(|owned| owned.port_object_id == port_object_id));

        // The original owner may still unregister. The worker can accept the
        // client session while the registration is live.
        let (get_result, client_handle) = client_runtime.get_sm_service_handle(
            &mut client_process, client_sm_index, name,
        );
        assert_eq!(get_result, RESULT_SUCCESS);
        let client_handle = client_handle.unwrap();
        let client_session_index = client_runtime.session_index_for_handle(
            &client_process, client_handle,
        ).unwrap();
        let client_session = client_runtime.sessions[client_session_index].unwrap();
        let connection_id = client_session.registered_service_connection_id.unwrap();

        worker_process.address_space_mut().unwrap().map(
            0x1000, PAGE_SIZE, Permissions::READ_WRITE, None,
        ).unwrap();
        let accept_context = GuestSvcContext {
            thread_id: 1,
            pc: 0,
            sp: 0,
            pstate: 0,
            x: [0x1000, u64::from(worker_port_handle), 0, 0, 0, 0, 0, 0],
        };
        assert_eq!(
            worker_runtime.accept_session(&mut worker_process, &accept_context),
            GuestSyncSvcResult::Success as u32,
        );
        let mut server_handle_bytes = [0u8; 4];
        worker_process.address_space().unwrap()
            .read(0x1000, &mut server_handle_bytes).unwrap();
        let server_handle = u32::from_le_bytes(server_handle_bytes);
        let server_index = worker_runtime.session_index_for_handle(
            &worker_process, server_handle,
        ).unwrap();
        let server_session = worker_runtime.sessions[server_index].unwrap();
        assert_eq!(server_session.registered_service_connection_id, Some(connection_id));
        assert!(server_session.registered_server_side);

        assert_eq!(
            owner_runtime.unregister_sm_service(&mut owner_process, owner_sm_index, name),
            RESULT_SUCCESS,
        );
        assert!(!sm_service_port_is_live(port_object_id));
        assert_eq!(
            worker_runtime.accept_registered_service_session(
                &mut worker_process, worker_port_handle,
            ),
            Err(HorizonIpcError::InvalidHandle),
        );
        assert!(worker_process.handle_object(worker_port_handle).is_ok());

        client_process.close_handle(client_handle).unwrap();
        client_runtime.prune_orphaned_sessions(&mut client_process);
        worker_process.close_handle(server_handle).unwrap();
        worker_runtime.prune_orphaned_sessions(&mut worker_process);
        worker_process.close_handle(worker_port_handle).unwrap();
        owner_runtime.release_process_services(&mut owner_process);
        client_runtime.release_process_services(&mut client_process);
        worker_runtime.release_process_services(&mut worker_process);
    }

    #[test]
    fn registered_service_port_copy_transfer_allows_worker_to_accept_session() {
        let mut owner_process = ready_process_for_control_tests_with_id(0x71);
        let mut client_process = ready_process_for_control_tests_with_id(0x72);
        let mut worker_process = ready_process_for_control_tests_with_id(0x73);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let mut worker_runtime = GuestIpcRuntime::new();

        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let (_, client_sm_handle) = client_runtime.insert_session(
            &mut client_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_sm_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        let client_sm_index = client_runtime.session_index_for_handle(
            &client_process, client_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);

        let name = *b"accept01";
        let port_handle = owner_runtime.register_sm_service(
            &mut owner_process, owner_sm_index, name, 2, false,
        ).unwrap();
        let port_object_id = match owner_process.handle_object(port_handle).unwrap() {
            GuestHandleObject::ServicePort { object_id } => object_id,
            _ => panic!("RegisterService must return a service-port handle"),
        };

        // A service-port copy is a capability for accepting sessions while the
        // original SM registration remains live. A move is intentionally not
        // accepted because service-owner teardown is not transferable.
        let mut transfer_request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut transfer_request, 4, 1 << 31);
        write_u32(&mut transfer_request, 8, 1 << 1);
        write_u32(&mut transfer_request, 12, port_handle);
        let owner_sync_runtime = GuestSyncRuntime::new();
        let mut worker_sync_runtime = GuestSyncRuntime::new();
        let mut worker_ipc_runtime = GuestIpcRuntime::new();
        let transfers = capture_ipc_handle_values(
            &owner_runtime, &owner_process, &owner_sync_runtime, &[port_handle], &[],
        ).unwrap();
        assert!(capture_ipc_handle_values(
            &owner_runtime, &owner_process, &owner_sync_runtime, &[], &[port_handle],
        ).is_ok());
        let imported_handles = import_ipc_handle_transfers(
            &mut worker_ipc_runtime,
            &mut worker_process,
            Some(&mut worker_sync_runtime),
            &mut transfer_request,
            &transfers,
            true,
        ).unwrap();
        assert_eq!(imported_handles.len(), 1);
        let worker_port_handle = imported_handles[0];
        assert_eq!(
            read_u32(&transfer_request, 12),
            Some(worker_port_handle),
        );
        assert_eq!(
            worker_process.handle_object(worker_port_handle),
            Ok(GuestHandleObject::ServicePort { object_id: port_object_id }),
        );

        let (get_result, client_handle) = client_runtime.get_sm_service_handle(
            &mut client_process, client_sm_index, name,
        );
        assert_eq!(get_result, RESULT_SUCCESS);
        let client_handle = client_handle.unwrap();
        let client_index = client_runtime.session_index_for_handle(
            &client_process, client_handle,
        ).unwrap();
        let client_session = client_runtime.sessions[client_index].unwrap();
        assert_eq!(client_session.registered_service_port_object_id, Some(port_object_id));
        let connection_id = client_session.registered_service_connection_id.unwrap();
        assert!(!client_session.registered_server_side);

        worker_process.address_space_mut().unwrap().map(
            0x1000,
            PAGE_SIZE,
            crate::guest_memory::Permissions::READ_WRITE,
            None,
        ).unwrap();
        let context = GuestSvcContext {
            thread_id: 1,
            pc: 0,
            sp: 0,
            pstate: 0,
            x: [0x1000, u64::from(worker_port_handle), 0, 0, 0, 0, 0, 0],
        };
        assert_eq!(
            worker_runtime.accept_session(&mut worker_process, &context),
            GuestSyncSvcResult::Success as u32,
        );
        let mut output_bytes = [0u8; 4];
        worker_process.address_space().unwrap()
            .read(0x1000, &mut output_bytes).unwrap();
        let server_handle = u32::from_le_bytes(output_bytes);
        let server_index = worker_runtime.session_index_for_handle(
            &worker_process, server_handle,
        ).unwrap();
        let server_session = worker_runtime.sessions[server_index].unwrap();
        assert!(server_session.registered_server_side);
        assert_eq!(server_session.registered_service_port_object_id, None);
        assert_eq!(
            server_session.registered_service_connection_id,
            Some(connection_id),
        );
        let connection = sm_service_registry_lock().connections.iter()
            .flatten()
            .find(|entry| entry.connection_id == connection_id)
            .copied()
            .unwrap();
        assert_eq!(connection.client_session_object_id, client_session.object_id);
        assert_eq!(connection.server_session_object_id, Some(server_session.object_id));
        assert_eq!(connection.owner_process_id, owner_process.address_space_owner_process_id());
        assert_eq!(connection.owner_process_generation, owner_process.process_object_generation());
        assert_eq!(connection.server_process_id, worker_process.address_space_owner_process_id());
        assert_eq!(connection.server_process_generation, worker_process.process_object_generation());
        assert!(connection.client_open && connection.server_open);

        assert_eq!(
            worker_runtime.accept_registered_service_session(
                &mut worker_process, worker_port_handle,
            ),
            Err(HorizonIpcError::InvalidState),
            "the same pending client connection must never be accepted twice",
        );

        client_process.close_handle(client_handle).unwrap();
        client_runtime.prune_orphaned_sessions(&mut client_process);
        let half_closed = sm_service_registry_lock().connections.iter()
            .flatten()
            .find(|entry| entry.connection_id == connection_id)
            .copied()
            .unwrap();
        assert!(!half_closed.client_open && half_closed.server_open);

        worker_process.close_handle(server_handle).unwrap();
        worker_runtime.prune_orphaned_sessions(&mut worker_process);
        assert!(!sm_service_registry_lock().connections.iter()
            .flatten()
            .any(|entry| entry.connection_id == connection_id));

        assert_eq!(
            owner_runtime.unregister_sm_service(
                &mut owner_process, owner_sm_index, name,
            ),
            RESULT_SUCCESS,
        );
        assert_eq!(
            worker_runtime.accept_registered_service_session(
                &mut worker_process, worker_port_handle,
            ),
            Err(HorizonIpcError::InvalidHandle),
            "owner unregistration must revoke copied service-port aliases",
        );
        worker_process.close_handle(worker_port_handle).unwrap();

        owner_runtime.release_process_services(&mut owner_process);
        client_runtime.release_process_services(&mut client_process);
        worker_runtime.release_process_services(&mut worker_process);
    }

    #[test]
    fn cmif_sm_registry_registration_uses_same_owner_and_result_rules() {
        let mut owner_process = ready_process_for_control_tests();
        let mut foreign_process = ready_process_for_control_tests();
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut foreign_runtime = GuestIpcRuntime::new();
        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let (_, foreign_sm_handle) = foreign_runtime.insert_session(
            &mut foreign_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        let foreign_index = foreign_runtime.session_index_for_handle(
            &foreign_process, foreign_sm_handle,
        ).unwrap();

        register_cmif_sm_client(&mut owner_runtime, &mut owner_process, owner_index);
        register_cmif_sm_client(&mut foreign_runtime, &mut foreign_process, foreign_index);

        let name = *b"cmifsvc1";
        let payload = sm_register_cmif_payload(name, true, 2);
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let reply = owner_runtime.dispatch_cmif(
            &mut owner_process,
            owner_index,
            &sm_cmif_request(2, &payload),
            &mut sync_runtime,
            &mut gpu_memory_map,
            &mut maxwell,
        ).unwrap();
        assert_eq!(read_u32(&reply.raw, CMIF_HEADER_SIZE + 8), Some(RESULT_SUCCESS as u32));
        let (port_handle, is_copy) = reply.output_handle.unwrap();
        assert!(!is_copy);
        assert!(matches!(
            owner_process.handle_object(port_handle),
            Ok(GuestHandleObject::ServicePort { .. }),
        ));

        let mut foreign_sync = GuestSyncRuntime::new();
        let mut foreign_gpu_map = GuestGpuMemoryMap::new();
        let mut foreign_maxwell = MaxwellCommandProcessorState::new();
        let foreign_reply = foreign_runtime.dispatch_cmif(
            &mut foreign_process,
            foreign_index,
            &sm_cmif_request(3, &name),
            &mut foreign_sync,
            &mut foreign_gpu_map,
            &mut foreign_maxwell,
        ).unwrap();
        assert_eq!(
            read_u32(&foreign_reply.raw, 8),
            Some(RESULT_SM_NOT_ALLOWED as u32),
        );

        let mut owner_sync = GuestSyncRuntime::new();
        let mut owner_gpu_map = GuestGpuMemoryMap::new();
        let mut owner_maxwell = MaxwellCommandProcessorState::new();
        let owner_reply = owner_runtime.dispatch_cmif(
            &mut owner_process,
            owner_index,
            &sm_cmif_request(3, &name),
            &mut owner_sync,
            &mut owner_gpu_map,
            &mut owner_maxwell,
        ).unwrap();
        assert_eq!(
            read_u32(&owner_reply.raw, 8),
            Some(RESULT_SUCCESS as u32),
        );
        assert!(owner_process.handle_object(port_handle).is_err());
        owner_runtime.release_process_services(&mut owner_process);
        foreign_runtime.release_process_services(&mut foreign_process);
    }

    #[test]
    fn closing_sm_client_root_session_retires_its_owned_service_registration() {
        let mut process = ready_process_for_control_tests_with_id(0xA4B0);
        let mut worker = ready_process_for_control_tests_with_id(0xA4B1);
        let mut runtime = GuestIpcRuntime::new();
        let (_, sm_handle) =
            runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let sm_index = runtime.session_index_for_handle(&process, sm_handle).unwrap();
        runtime.register_sm_client(&process, sm_index).unwrap();
        let name = *b"closesm1";
        let port_handle = runtime.register_sm_service(
            &mut process, sm_index, name, 2, false,
        ).unwrap();
        let port_object_id = match process.handle_object(port_handle).unwrap() {
            GuestHandleObject::ServicePort { object_id } => object_id,
            _ => unreachable!(),
        };
        let copied = process.duplicate_handle(port_handle).unwrap();
        let transfer = capture_ipc_handle_values(
            &runtime, &process, &GuestSyncRuntime::new(), &[copied], &[],
        ).unwrap();
        let mut receiver_runtime = GuestIpcRuntime::new();
        let mut receiver_sync = GuestSyncRuntime::new();
        let mut descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut descriptor, 4, 1 << 31);
        write_u32(&mut descriptor, 8, 1 << 1);
        write_u32(&mut descriptor, 12, copied);
        let imported = import_ipc_handle_transfers(
            &mut receiver_runtime, &mut worker, Some(&mut receiver_sync),
            &mut descriptor, &transfer, true,
        ).unwrap();
        assert!(sm_service_port_is_live(port_object_id));

        let mut close_context = GuestSvcContext {
            x: [u64::from(sm_handle), 0, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        assert_eq!(
            runtime.close_guest_handle(
                &mut process, &close_context, &mut GuestSyncRuntime::new(),
                &mut GuestGpuMemoryMap::new(), &mut MaxwellCommandProcessorState::new(),
            ),
            GuestSyncSvcResult::Success as u32,
        );
        assert!(process.handle_object(sm_handle).is_err());
        assert!(process.handle_object(port_handle).is_err());
        assert!(!sm_service_port_is_live(port_object_id));
        assert_eq!(
            worker.handle_object(imported[0]),
            Ok(GuestHandleObject::ServicePort { object_id: port_object_id }),
        );
        // The copied receiver alias is now revoked even though its numeric handle remains.
        receiver_runtime.prune_orphaned_sessions(&mut worker);
        assert!(worker.handle_object(imported[0]).is_ok());
    }

    #[test]
    fn hipc_close_session_retires_nvdrv_state_after_final_session_alias() {
        let mut process = ready_process_for_control_tests_with_id(0xA4B3);
        process.address_space_mut().unwrap()
            .map(0x30_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        let mut runtime = GuestIpcRuntime::new();
        let (_, session_handle) =
            runtime.insert_session(&mut process, IpcServiceKind::NvDrv).unwrap();
        let final_alias = process.duplicate_handle(session_handle).unwrap();
        runtime.nvdrv_open(NvDrvDevice::NvMap).unwrap();
        assert_eq!(runtime.nvdrv_open_file_count(), 1);

        let mut close_request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut close_request, 0, u32::from(HIPC_CMIF_CLOSE_SESSION));
        process.address_space_mut().unwrap()
            .write(0x30_000, &close_request)
            .unwrap();
        let mut sync = GuestSyncRuntime::new();
        let mut gpu = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();

        assert_eq!(
            runtime.send_sync_request(
                &mut process,
                u64::from(session_handle),
                0x30_000,
                HIPC_MESSAGE_SIZE as u64,
                false,
                &mut sync,
                &mut gpu,
                &mut maxwell,
            ),
            GuestSyncSvcResult::Success as u32,
        );
        assert_eq!(runtime.nvdrv_open_file_count(), 1);
        assert!(runtime.session_index_for_handle(&process, final_alias).is_ok());

        assert_eq!(
            runtime.send_sync_request(
                &mut process,
                u64::from(final_alias),
                0x30_000,
                HIPC_MESSAGE_SIZE as u64,
                false,
                &mut sync,
                &mut gpu,
                &mut maxwell,
            ),
            GuestSyncSvcResult::Success as u32,
        );
        assert_eq!(runtime.nvdrv_open_file_count(), 0);
        assert!(process.handle_object(session_handle).is_err());
        assert!(process.handle_object(final_alias).is_err());
        assert!(runtime.sessions.iter().all(Option::is_none));
    }

    #[test]
    fn closing_last_nvdrv_session_retires_driver_files_and_transfer_alias() {
        let mut process = ready_process_for_control_tests_with_id(0xA4B2);
        process.address_space_mut().unwrap().map(
            0x1000, PAGE_SIZE, crate::guest_memory::Permissions::READ_WRITE, None,
        ).unwrap();
        let transfer_handle = process.create_transfer_memory(
            0x1000, PAGE_SIZE as u64, 3,
        ).unwrap();
        let retained_transfer_alias = process.duplicate_handle(transfer_handle).unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let (_, session_handle) =
            runtime.insert_session(&mut process, IpcServiceKind::NvDrv).unwrap();
        runtime.nvdrv_transfer_memory_handle = Some(retained_transfer_alias);
        let alias = process.duplicate_handle(session_handle).unwrap();
        let fd = runtime.nvdrv_open(NvDrvDevice::NvMap).unwrap();
        assert_ne!(fd, 0);
        assert_eq!(runtime.nvdrv_open_file_count(), 1);

        let mut context = GuestSvcContext {
            x: [u64::from(session_handle), 0, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        assert_eq!(
            runtime.close_guest_handle(
                &mut process, &context, &mut GuestSyncRuntime::new(),
                &mut GuestGpuMemoryMap::new(), &mut MaxwellCommandProcessorState::new(),
            ),
            GuestSyncSvcResult::Success as u32,
        );
        assert_eq!(runtime.nvdrv_open_file_count(), 1);
        assert!(runtime.session_index_for_handle(&process, alias).is_ok());

        context.x[0] = u64::from(alias);
        assert_eq!(
            runtime.close_guest_handle(
                &mut process, &context, &mut GuestSyncRuntime::new(),
                &mut GuestGpuMemoryMap::new(), &mut MaxwellCommandProcessorState::new(),
            ),
            GuestSyncSvcResult::Success as u32,
        );
        assert_eq!(runtime.nvdrv_open_file_count(), 0);
        assert!(process.handle_object(alias).is_err());
        assert!(runtime.sessions.iter().all(Option::is_none));
        assert_eq!(runtime.nvdrv_transfer_memory_handle, None);
        assert!(process.handle_object(retained_transfer_alias).is_err());
        assert!(process.handle_object(transfer_handle).is_ok(),
            "closing the NvDrv-owned alias must not close the guest's original handle");
    }

    #[test]
    fn sm_registry_process_teardown_removes_global_registration_and_port_handle() {
        let mut owner_process = ready_process_for_control_tests();
        let mut owner_runtime = GuestIpcRuntime::new();
        let (_, sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let sm_session_index = owner_runtime.session_index_for_handle(
            &owner_process, sm_handle,
        ).unwrap();
        owner_runtime.register_sm_client(&owner_process, sm_session_index).unwrap();
        let name = *b"teardwn1";
        let port_handle = owner_runtime.register_sm_service(
            &mut owner_process, sm_session_index, name, 3, false,
        ).unwrap();
        assert!(owner_process.handle_object(port_handle).is_ok());
        assert!(sm_service_registry_lock().entries.iter().flatten()
            .any(|entry| entry.name == name));

        owner_runtime.release_process_services(&mut owner_process);

        assert!(owner_process.handle_object(port_handle).is_err());
        assert!(!sm_service_registry_lock().entries.iter().flatten()
            .any(|entry| entry.name == name));
    }

    #[test]
    fn domain_input_objects_resolve_root_and_child_object_ids_in_wire_order() {
        let mut session = IpcSession::new(7, IpcServiceKind::Sm);
        session.domain = true;
        let hid_id = session.add_domain_object(IpcServiceKind::Hid).unwrap();
        let applet_id = session.add_domain_object(IpcServiceKind::AppletResource).unwrap();

        let mut raw = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut raw, 32, hid_id);
        write_u32(&mut raw, 36, 1); // Root domain object.
        write_u32(&mut raw, 40, applet_id);
        let parsed = parse_domain_input_objects(&session, &raw, 44, 32, 3).unwrap();

        assert_eq!(parsed.count, 3);
        assert_eq!(&parsed.object_ids[..3], &[hid_id, 1, applet_id]);
    }

    #[test]
    fn domain_input_objects_accept_root_plus_all_bounded_child_objects() {
        let mut session = IpcSession::new(10, IpcServiceKind::Sm);
        session.domain = true;
        let mut expected = [0u32; MAXIMUM_DOMAIN_INPUT_OBJECTS];
        expected[0] = 1; // The root object is separate from the eight child slots.
        for slot in expected.iter_mut().skip(1) {
            *slot = session.add_domain_object(IpcServiceKind::Hid).unwrap();
        }

        let mut raw = [0u8; HIPC_MESSAGE_SIZE];
        for (index, object_id) in expected.iter().enumerate() {
            write_u32(&mut raw, 32 + index * 4, *object_id);
        }
        let raw_len = 32 + MAXIMUM_DOMAIN_INPUT_OBJECTS * 4;
        let parsed = parse_domain_input_objects(
            &session,
            &raw,
            raw_len,
            32,
            MAXIMUM_DOMAIN_INPUT_OBJECTS,
        ).unwrap();

        assert_eq!(parsed.count, MAXIMUM_DOMAIN_INPUT_OBJECTS);
        assert_eq!(parsed.object_ids, expected);
    }

    #[test]
    fn domain_input_objects_reject_unknown_zero_and_truncated_references() {
        let mut session = IpcSession::new(8, IpcServiceKind::Sm);
        session.domain = true;
        let valid_id = session.add_domain_object(IpcServiceKind::Hid).unwrap();
        let mut raw = [0u8; HIPC_MESSAGE_SIZE];

        write_u32(&mut raw, 32, valid_id);
        assert!(matches!(
            parse_domain_input_objects(&session, &raw, 36, 32, 1),
            Ok(_),
        ));

        write_u32(&mut raw, 32, 0);
        assert!(matches!(
            parse_domain_input_objects(&session, &raw, 36, 32, 1),
            Err(HorizonIpcError::InvalidHandle),
        ));

        write_u32(&mut raw, 32, valid_id + 100);
        assert!(matches!(
            parse_domain_input_objects(&session, &raw, 36, 32, 1),
            Err(HorizonIpcError::InvalidHandle),
        ));

        write_u32(&mut raw, 32, valid_id);
        assert!(matches!(
            parse_domain_input_objects(&session, &raw, 35, 32, 1),
            Err(HorizonIpcError::InvalidMessage),
        ));
    }

    #[test]
    fn domain_input_objects_enforce_count_and_alignment_tail_bounds() {
        let mut session = IpcSession::new(9, IpcServiceKind::Sm);
        session.domain = true;
        let mut raw = [0u8; HIPC_MESSAGE_SIZE];

        assert!(matches!(
            parse_domain_input_objects(
                &session, &raw, 32, 32, MAXIMUM_DOMAIN_INPUT_OBJECTS + 1,
            ),
            Err(HorizonIpcError::LimitReached),
        ));
        assert!(matches!(
            parse_domain_input_objects(
                &session,
                &raw,
                33 + CMIF_MAXIMUM_DOMAIN_OBJECT_ALIGNMENT_TAIL,
                32,
                0,
            ),
            Err(HorizonIpcError::InvalidMessage),
        ));
        // The data-word count includes the 16-byte alignment reserve and
        // up to three bytes of word rounding after the aligned CMIF data.
        assert!(parse_domain_input_objects(
            &session, &raw, 32 + CMIF_MAXIMUM_DOMAIN_OBJECT_ALIGNMENT_TAIL, 32, 0,
        ).is_ok());
        assert!(matches!(
            parse_domain_input_objects(
                &session, &raw, 33 + CMIF_MAXIMUM_DOMAIN_OBJECT_ALIGNMENT_TAIL, 32, 0,
            ),
            Err(HorizonIpcError::InvalidMessage),
        ));
    }

    #[test]
    fn cmif_copy_from_domain_creates_a_non_domain_session_for_the_selected_object() {
        let mut process = ready_process_for_control_tests();
        let mut runtime = GuestIpcRuntime::new();
        let (_, sm_handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let session_index = runtime.session_index_for_handle(&process, sm_handle).unwrap();
        let domain_object_id = {
            let session = runtime.sessions[session_index].as_mut().unwrap();
            session.domain = true;
            session.add_domain_object(IpcServiceKind::Hid).unwrap()
        };

        let request = control_request(1, Some(domain_object_id));
        let reply = runtime.dispatch_control(
            &mut process, sm_handle, session_index, &request,
        ).unwrap();
        let (new_handle, is_copy) = reply.output_handle.expect("CopyFromCurrentDomain returns a handle");
        assert!(!is_copy);
        let GuestHandleObject::Session { object_id } = process.handle_object(new_handle).unwrap()
        else {
            panic!("CopyFromCurrentDomain must return a session handle");
        };
        let copied = runtime.sessions.iter().flatten()
            .find(|session| session.object_id == object_id).unwrap();
        assert_eq!(copied.service, IpcServiceKind::Hid);
        assert!(!copied.domain);
        assert!(runtime.sessions[session_index].as_ref().unwrap()
            .service_for_domain_object(domain_object_id).is_some());
    }

    #[test]
    fn cmif_clone_current_object_and_clone_ex_return_moved_aliases() {
        let mut process = ready_process_for_control_tests();
        let mut runtime = GuestIpcRuntime::new();
        let (_, original_handle) = runtime.insert_session(&mut process, IpcServiceKind::Hid).unwrap();
        let session_index = runtime.session_index_for_handle(&process, original_handle).unwrap();
        let original_object = process.handle_object(original_handle).unwrap();

        for (command_id, payload) in [(2, None), (4, Some(0xA11CE))] {
            let request = control_request(command_id, payload);
            let reply = runtime.dispatch_control(
                &mut process, original_handle, session_index, &request,
            ).unwrap();
            let (clone_handle, is_copy) = reply.output_handle
                .expect("clone control command returns a session handle");
            assert!(!is_copy);
            assert_eq!(process.handle_object(clone_handle).unwrap(), original_object);
        }
        assert_eq!(process.handle_object_reference_count(original_object), 3);
    }

    #[test]
    fn cmif_query_pointer_buffer_size_returns_u16() {
        let mut process = ready_process_for_control_tests();
        let mut runtime = GuestIpcRuntime::new();
        let (_, handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let session_index = runtime.session_index_for_handle(&process, handle).unwrap();

        let request = control_request(3, None);
        let reply = runtime.dispatch_control(&mut process, handle, session_index, &request).unwrap();
        assert_eq!(reply.raw_len, CMIF_HEADER_SIZE + 2);
        assert_eq!(read_u16(&reply.raw, CMIF_HEADER_SIZE), Some(POINTER_BUFFER_SIZE as u16));
    }

    #[test]
    fn cmif_control_commands_reject_nonzero_trailing_payload_bytes() {
        let mut process = ready_process_for_control_tests();
        let mut runtime = GuestIpcRuntime::new();
        let (_, handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let session_index = runtime.session_index_for_handle(&process, handle).unwrap();

        let mut request = control_request(2, None);
        request.raw[CMIF_HEADER_SIZE] = 1;
        assert!(matches!(
            runtime.dispatch_control(&mut process, handle, session_index, &request),
            Err(HorizonIpcError::InvalidMessage),
        ));
    }

    #[test]
    fn parser_reads_two_copy_handles_for_nvdrv_initialize() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut bytes, 4, 7 | (1 << 31)); // 28 data bytes including alignment.
        write_u32(&mut bytes, 8, 2 << 1); // Two copied handles, no PID.
        write_u32(&mut bytes, 12, CUR_PROCESS_HANDLE);
        write_u32(&mut bytes, 16, 0x1234);
        // Descriptor header ends at byte 20; TLS-relative CMIF data aligns to 32.
        write_u32(&mut bytes, 32, CMIF_SFCI);
        write_u32(&mut bytes, 40, 3);
        let parsed = parse_hipc_request(0x1000, &bytes).unwrap();
        assert_eq!(parsed.copy_count, 2);
        assert_eq!(parsed.copy_handles[0], CUR_PROCESS_HANDLE);
        assert_eq!(parsed.copy_handles[1], 0x1234);
        assert_eq!(parsed.move_count, 0);
        assert_eq!(read_u32(&parsed.raw, 0), Some(CMIF_SFCI));
        assert_eq!(read_u32(&parsed.raw, 8), Some(3));
    }

    #[test]
    fn parser_decodes_single_receive_static_entry_from_mode_two() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut bytes, 4, (2 << 10) | (8 << 20) | 4);
        // Four raw words end at byte 24; ReceiveListOffsetInWords selects byte 32.
        write_u32(&mut bytes, 32, 0x50_000);
        write_u32(&mut bytes, 36, 0x40 << 16);

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("ReceiveListCount=2 encodes one ReceiveListData entry");
        assert_eq!(parsed.receive_static_mode, 2);
        assert_eq!(parsed.receive_static_count, 1);
        assert_eq!(parsed.receive_static_buffers[0].address, 0x50_000);
        assert_eq!(parsed.receive_static_buffers[0].size, 0x40);

        assert_eq!(
            hipc_descriptor_address_offset(
                &bytes,
                GuestIpcBufferDescriptorKind::ReceiveStatic,
                0,
            ),
            Some(32),
        );
        assert_eq!(hipc_receive_list_offset(&bytes, 24), Some(32));
    }

    #[test]
    fn parser_decodes_single_inline_receive_list_without_a_descriptor_array() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, u32::from(HIPC_CMIF_REQUEST) | (1 << 16));
        // Four data words start at byte 16. Inline ReceiveListOffset is byte 32.
        write_u32(&mut bytes, 4, 4 | (1 << 10) | (8 << 20));
        write_u32(&mut bytes, 8, (8 << 16) | 7);
        write_u32(&mut bytes, 12, 0x50_000);
        write_u32(&mut bytes, 16, CMIF_SFCI);

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("ReceiveListCount=1 is inline and carries no descriptor array");
        assert_eq!(parsed.receive_static_mode, 1);
        assert_eq!(parsed.receive_static_count, 0);
        assert_eq!(parsed.pointer_count, 1);
        assert_eq!(hipc_receive_list_offset(&bytes, 32), Some(32));
        assert_eq!(
            hipc_descriptor_address_offset(
                &bytes,
                GuestIpcBufferDescriptorKind::ReceiveStatic,
                0,
            ),
            None,
        );
    }

    #[test]
    fn parser_decodes_one_explicit_receive_static_entry_from_mode_three() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut bytes, 4, (3 << 10) | 4); // One entry follows four raw data words.
        write_u32(&mut bytes, 24, 0x50_000);
        write_u32(&mut bytes, 28, 0x40 << 16);

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("mode 3 encodes one receive-static entry");
        assert_eq!(parsed.receive_static_mode, 3);
        assert_eq!(parsed.receive_static_count, 1);
        assert_eq!(parsed.receive_static_buffers[0].address, 0x50_000);
        assert_eq!(parsed.receive_static_buffers[0].size, 0x40);
    }

    #[test]
    fn parser_decodes_explicit_receive_static_count_from_mode() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut bytes, 4, 4 << 10); // Mode 4 encodes two entries.
        write_u32(&mut bytes, 8, 0x60_000);
        write_u32(&mut bytes, 12, 0x20 << 16);
        write_u32(&mut bytes, 16, 0x70_000);
        write_u32(&mut bytes, 20, 0x30 << 16);

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("mode 4 encodes two receive-static entries");
        assert_eq!(parsed.receive_static_mode, 4);
        assert_eq!(parsed.receive_static_count, 2);
        assert_eq!(parsed.receive_static_buffers[0].address, 0x60_000);
        assert_eq!(parsed.receive_static_buffers[0].size, 0x20);
        assert_eq!(parsed.receive_static_buffers[1].address, 0x70_000);
        assert_eq!(parsed.receive_static_buffers[1].size, 0x30);
    }

    #[test]
    fn parser_accepts_the_maximum_explicit_receive_static_list() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut bytes, 4, 15 << 10); // Mode 15 encodes 13 entries.
        for index in 0..MAXIMUM_RECEIVE_STATIC_BUFFERS {
            let offset = 8 + index * 8;
            write_u32(&mut bytes, offset, 0x80_000 + (index as u32 * 0x100));
            write_u32(&mut bytes, offset + 4, 0x80 << 16);
        }

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("mode 15 fits all 13 bounded receive-static entries");
        assert_eq!(parsed.receive_static_mode, 15);
        assert_eq!(parsed.receive_static_count, MAXIMUM_RECEIVE_STATIC_BUFFERS);
        assert_eq!(
            parsed.receive_static_buffers[MAXIMUM_RECEIVE_STATIC_BUFFERS - 1].address,
            0x80_000 + ((MAXIMUM_RECEIVE_STATIC_BUFFERS - 1) as u64 * 0x100),
        );
    }

    #[test]
    fn parser_preserves_inline_receive_static_mode_without_list_entries() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut bytes, 4, (1 << 10) | 4);
        write_u32(&mut bytes, 16, CMIF_SFCI);

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("inline receive-static mode has no descriptor array");
        assert_eq!(parsed.receive_static_mode, 1);
        assert_eq!(parsed.receive_static_count, 0);
        assert_eq!(parsed.raw_len, 8);
        assert_eq!(read_u32(&parsed.raw, 0), Some(CMIF_SFCI));
    }

    #[test]
    fn parser_rejects_receive_static_reserved_bits_and_truncated_entries() {
        let mut reserved = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut reserved, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut reserved, 4, 3 << 10); // One explicit entry.
        write_u32(&mut reserved, 8, 0x50_000);
        write_u32(&mut reserved, 12, 0x1_0000 | (1 << 7));
        assert!(parse_hipc_request(0x1000, &reserved).is_none());

        let mut truncated = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut truncated, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut truncated, 4, (3 << 10) | 0x3E);
        assert!(parse_hipc_request(0x1000, &truncated).is_none());
    }

    #[test]
    fn parser_reads_one_exchange_buffer_before_aligned_cmif_data() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32 | (1 << 28));
        write_u32(&mut bytes, 4, 4); // Four CMIF data words.
        write_u32(&mut bytes, 8, 0x20); // W descriptor size low.
        write_u32(&mut bytes, 12, 0x40_000); // W descriptor address low.
        write_u32(&mut bytes, 16, 0); // Normal transfer mode; no high address bits.
        write_u32(&mut bytes, 32, CMIF_SFCI);

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("one bounded exchange descriptor should parse");
        assert_eq!(parsed.exchange_count, 1);
        assert_eq!(parsed.exchange_buffers[0].address, 0x40_000);
        assert_eq!(parsed.exchange_buffers[0].size, 0x20);
        assert_eq!(read_u32(&parsed.raw, 0), Some(CMIF_SFCI));
    }

    #[test]
    fn parser_rejects_exchange_descriptors_over_the_bounded_capacity() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32 | (5 << 28));
        assert!(parse_hipc_request(0x1000, &bytes).is_none());
    }

    #[test]
    fn parser_rejects_handle_descriptors_over_the_bounded_capacity() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut bytes, 4, 1 << 31);
        write_u32(&mut bytes, 8, 5 << 1);
        assert!(parse_hipc_request(0x1000, &bytes).is_none());
    }

    #[test]
    fn parser_accepts_zero_handle_descriptors_as_empty_slots() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut bytes, 4, 4 | (1 << 31)); // 16 raw bytes including CMIF header.
        write_u32(&mut bytes, 8, (1 << 1) | (1 << 5)); // One copy and one move slot.
        write_u32(&mut bytes, 12, 0); // Horizon permits zero to mean no handle.
        write_u32(&mut bytes, 16, 0);
        write_u32(&mut bytes, 32, CMIF_SFCI);
        write_u32(&mut bytes, 40, 0);

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("zero-valued handle slots are valid HIPC descriptors");
        assert_eq!(parsed.copy_count, 1);
        assert_eq!(parsed.copy_handles[0], 0);
        assert_eq!(parsed.move_count, 1);
        assert_eq!(parsed.move_handles[0], 0);
    }

    #[test]
    fn tipc_sm_get_service_returns_a_moved_session_handle() {
        use crate::guest_memory::{GuestMemory, Permissions};

        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x61).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let (_, sm_handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let session_index = runtime.session_index_for_handle(&process, sm_handle).unwrap();
        register_tipc_sm_client(&mut runtime, &mut process, session_index);

        let mut request = ParsedHipcMessage {
            message_type: HIPC_TIPC_COMMAND_BASE + 1,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: 8,
            has_pid: false,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };
        request.raw[..8].copy_from_slice(b"hid\0\0\0\0\0");

        let reply = runtime.dispatch_tipc(&mut process, session_index, &request).unwrap();
        assert_eq!(reply.raw_len, 4);
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_SUCCESS as u32));
        let (handle, is_copy) = reply.output_handle.expect("TIPC GetService returns a handle");
        assert!(!is_copy);
        let object = process.handle_object(handle).unwrap();
        let GuestHandleObject::Session { object_id } = object else {
            panic!("TIPC output must be a session handle");
        };
        assert!(runtime.sessions.iter().flatten().any(|session| {
            session.object_id == object_id && session.service == IpcServiceKind::Hid
        }));
    }

    #[test]
    fn parser_keeps_tipc_data_words_unaligned_to_cmif_boundary() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, (HIPC_TIPC_COMMAND_BASE + 1) as u32);
        write_u32(&mut bytes, 4, 2); // Eight bytes of TIPC command data.
        bytes[8..16].copy_from_slice(b"hid\0\0\0\0\0");

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("TIPC command data is placed immediately after the HIPC header");
        assert_eq!(parsed.raw_len, 8);
        assert_eq!(&parsed.raw[..8], b"hid\0\0\0\0\0");
    }

    #[test]
    fn receive_static_buffers_require_a_writable_guest_range() {
        use crate::guest_memory::{GuestMemory, Permissions};

        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.map(0x50_000, PAGE_SIZE, Permissions::READ, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();

        let mut request = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: 0,
            has_pid: false,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 3,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 1,
        };
        request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: 0x40_000,
            size: 0x100,
        };
        assert!(validate_receive_static_buffers(&process, &request).is_ok());

        // HIPC send-static inputs and receive-static outputs may coexist.
        request.pointer_count = 1;
        assert!(validate_receive_static_buffers(&process, &request).is_ok());
        request.pointer_count = 0;
        request.receive_static_buffers[0].address = 0x50_000;
        assert!(matches!(
            validate_receive_static_buffers(&process, &request),
            Err(HorizonIpcError::InvalidPointer),
        ));
    }

    #[test]
    fn nvdrv_ioctl_exchange_buffer_is_read_and_written_in_place() {
        use crate::guest_memory::{GuestMemory, Permissions};

        let initial = [1u8, 2, 3, 4];
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(
            0x40_000,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            Some(&initial),
        ).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();

        let mut request = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE,
            has_pid: false,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 1,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };
        request.exchange_buffers[0] = GuestIpcMappedBuffer {
            address: 0x40_000,
            size: initial.len() as u64,
        };

        let input = read_nvdrv_ioctl_input(&process, &request, initial.len()).unwrap();
        assert_eq!(input, initial);

        let output = select_nvdrv_output_buffer(&request).unwrap();
        write_nvdrv_output(&mut process, output, &[9, 8, 7, 6]).unwrap();

        let mut actual = [0u8; 4];
        process.address_space().unwrap().read(0x40_000, &mut actual).unwrap();
        assert_eq!(actual, [9, 8, 7, 6]);
    }

    #[test]
    fn nvdrv_auto_input_and_output_support_static_and_mapped_forms() {
        use crate::guest_memory::{GuestMemory, Permissions};

        let initial = [1u8, 2, 3, 4];
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, Some(&initial)).unwrap();
        memory.map(0x50_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();

        let mut request = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE + 12,
            has_pid: false,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 1,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 1,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 1,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 3,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 1,
        };

        request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: 0x40_000, size: 4,
        };
        assert_eq!(
            read_nvdrv_auto_input(&process, &request, 0, Some(4), 64).unwrap(),
            initial,
        );

        request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: 0, size: 0,
        };
        request.send_buffers[0] = GuestIpcMappedBuffer {
            address: 0x40_000, size: 4,
        };
        assert_eq!(
            read_nvdrv_auto_input(&process, &request, 0, Some(4), 64).unwrap(),
            initial,
        );

        request.send_buffers[0] = GuestIpcMappedBuffer::default();
        request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: 0x50_000, size: 4,
        };
        let static_output = select_nvdrv_auto_output_buffer(&request, 4).unwrap().unwrap();
        write_nvdrv_output(&mut process, static_output, &[9, 8, 7, 6]).unwrap();

        request.receive_static_buffers[0] = GuestIpcReceiveStatic::default();
        request.receive_buffers[0] = GuestIpcMappedBuffer {
            address: 0x50_100, size: 4,
        };
        let mapped_output = select_nvdrv_auto_output_buffer(&request, 4).unwrap().unwrap();
        write_nvdrv_output(&mut process, mapped_output, &[5, 4, 3, 2]).unwrap();

        let mut actual_static = [0u8; 4];
        let mut actual_mapped = [0u8; 4];
        process.address_space().unwrap().read(0x50_000, &mut actual_static).unwrap();
        process.address_space().unwrap().read(0x50_100, &mut actual_mapped).unwrap();
        assert_eq!(actual_static, [9, 8, 7, 6]);
        assert_eq!(actual_mapped, [5, 4, 3, 2]);
    }

    #[test]
    fn nvdrv_auto_buffer_payload_validates_output_size_table() {
        assert!(validate_nvdrv_auto_buffer_payload(
            &[1, 2, 3, 4, 5, 6, 7, 8, 4, 0, 0, 0], 8, 4,
        ).is_ok());
        assert!(matches!(
            validate_nvdrv_auto_buffer_payload(
                &[1, 2, 3, 4, 5, 6, 7, 8, 3, 0, 0, 0], 8, 4,
            ),
            Err(HorizonIpcError::InvalidMessage),
        ));
        assert!(matches!(
            validate_nvdrv_auto_buffer_payload(
                &[1, 2, 3, 4, 5, 6, 7, 8, 4, 0, 1, 0], 8, 4,
            ),
            Err(HorizonIpcError::InvalidMessage),
        ));
    }

    #[test]
    fn tipc_response_places_result_at_protocol_data_start() {
        use crate::guest_memory::{GuestMemory, Permissions};

        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();

        let mut reply = CmifReply::empty();
        reply.raw_len = 4;
        write_u32(&mut reply.raw, 0, RESULT_SUCCESS as u32);
        reply.tipc = true;

        write_hipc_response(&mut process, 0x40_000, &reply).unwrap();
        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        process.address_space().unwrap().read(0x40_000, &mut response).unwrap();
        assert_eq!(read_u32(&response, 0), Some(HIPC_CMIF_RESPONSE as u32));
        assert_eq!(read_u32(&response, 4), Some(1));
        assert_eq!(read_u32(&response, 8), Some(RESULT_SUCCESS as u32));
    }

    #[test]
    fn tipc_response_places_move_handle_before_result_data() {
        use crate::guest_memory::{GuestMemory, Permissions};

        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();

        let mut reply = CmifReply::empty();
        reply.raw_len = 4;
        reply.output_handle = Some((0x1234, false));
        reply.tipc = true;
        write_u32(&mut reply.raw, 0, RESULT_SUCCESS as u32);

        write_hipc_response(&mut process, 0x40_000, &reply).unwrap();
        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        process.address_space().unwrap().read(0x40_000, &mut response).unwrap();
        assert_eq!(read_u32(&response, 4), Some((1 << 31) | 1));
        assert_eq!(read_u32(&response, 8), Some(1 << 5));
        assert_eq!(read_u32(&response, 12), Some(0x1234));
        assert_eq!(read_u32(&response, 16), Some(RESULT_SUCCESS as u32));
    }

    #[test]
    fn tipc_register_client_requires_pid_and_returns_result_first() {
        use crate::guest_memory::GuestMemory;

        let memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x62).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let (_, sm_handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let session_index = runtime.session_index_for_handle(&process, sm_handle).unwrap();

        let mut request = ParsedHipcMessage {
            message_type: HIPC_TIPC_COMMAND_BASE,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: 0,
            has_pid: true,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };

        let reply = runtime.dispatch_tipc(&mut process, session_index, &request).unwrap();
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_SUCCESS as u32));
        assert_eq!(reply.raw_len, 4);

        request.has_pid = false;
        assert!(matches!(
            runtime.dispatch_tipc(&mut process, session_index, &request),
            Err(HorizonIpcError::InvalidMessage),
        ));
    }

    #[test]
    fn parser_accepts_tipc_command_and_pid_special_header() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_TIPC_COMMAND_BASE as u32);
        write_u32(&mut bytes, 4, 1 << 31);
        write_u32(&mut bytes, 8, 1); // PID present, no copied/moved handles.
        write_u64(&mut bytes, 12, 0x1234_5678);

        let parsed = parse_hipc_request(0x1000, &bytes)
            .expect("TIPC request with a PID descriptor should parse");
        assert_eq!(parsed.message_type, HIPC_TIPC_COMMAND_BASE);
        assert!(parsed.has_pid);
        assert_eq!(parsed.process_id, Some(0x1234_5678));
        assert_eq!(parsed.raw_len, 0);
    }

    #[test]
    fn nvdrv_initialize_owns_a_copy_alias_until_ordered_teardown() {
        use crate::guest_memory::{GuestMemory, Permissions};
        use crate::process_nvdrv_memory::ProcessNvDrvMemoryApi;

        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let original_handle = process
            .create_transfer_memory(0x40_000, PAGE_SIZE as u64, 3)
            .unwrap();

        let request = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE + 4,
            has_pid: false,
            process_id: None,
            copy_handles: [CUR_PROCESS_HANDLE, original_handle, 0, 0],
            copy_count: 2,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };
        let mut runtime = GuestIpcRuntime::new();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut output_handle = None;
        let mut body_len = 0usize;
        runtime.dispatch_nvdrv_cmif(
            &mut process,
            &request,
            3,
            &(PAGE_SIZE as u32).to_le_bytes(),
            &mut sync_runtime,
            &mut gpu_memory_map,
            &mut maxwell,
            &mut body,
            &mut body_len,
            &mut output_handle,
        ).unwrap();

        assert_eq!(body_len, 4);
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        let retained_handle = runtime.nvdrv_retained_transfer_memory_handle().unwrap();
        assert_ne!(retained_handle, original_handle);
        let identity = process.transfer_memory_info(retained_handle).unwrap();
        process.close_handle(original_handle).unwrap();
        assert_eq!(process.transfer_memory_info(retained_handle), Ok(identity));

        {
            let mut memory_api = ProcessNvDrvMemoryApi::new(
                &mut process,
                &mut gpu_memory_map,
                &mut maxwell,
            );
            runtime.nvdrv_close_all(&mut memory_api).unwrap();
        }
        assert_eq!(runtime.nvdrv_retained_transfer_memory_handle(), Some(retained_handle));
        process.close_handle(retained_handle).unwrap();
        runtime.clear_nvdrv_retained_transfer_memory_handle();
        assert_eq!(process.transfer_memory_reference_count(identity.object_id), 0);
    }

    #[test]
    fn opens_nvhost_ctrl_over_cmif_and_rejects_unknown_device() {
        use crate::guest_memory::{GuestMemory, Permissions};

        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        let ctrl_path = b"/dev/nvhost-ctrl\0";
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, Some(ctrl_path)).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x55).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut request = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE,
            has_pid: false,
            process_id: None,
            copy_handles: [0; 4],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 1,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };
        request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0,
            address: 0x40_000,
            size: ctrl_path.len() as u64,
        };

        let mut runtime = GuestIpcRuntime::new();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut output_handle = None;
        let mut body_len = 0usize;
        runtime.dispatch_nvdrv_cmif(
            &mut process,
            &request,
            0,
            &[],
            &mut sync_runtime,
            &mut gpu_memory_map,
            &mut maxwell,
            &mut body,
            &mut body_len,
            &mut output_handle,
        ).unwrap();

        assert_eq!(body_len, 8);
        assert_eq!(read_u32(&body, 4), Some(NvResultCode::Success as u32));
        assert!(read_u32(&body, 0).unwrap() > 0);
        assert_eq!(runtime.nvdrv_syncpoint_read(0), Ok(0));
        assert_eq!(runtime.nvdrv_syncpoint_read_max(0), Ok(0));

        let bad_path = b"/dev/nvhost-nope\0";
        memory_write_bad_path(&mut process, 0x40_100, bad_path);
        request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0,
            address: 0x40_100,
            size: bad_path.len() as u64,
        };
        body = [0u8; 24];
        body_len = 0;
        runtime.dispatch_nvdrv_cmif(
            &mut process,
            &request,
            0,
            &[],
            &mut sync_runtime,
            &mut gpu_memory_map,
            &mut maxwell,
            &mut body,
            &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(body_len, 8);
        assert_eq!(read_u32(&body, 0), Some(0));
        assert_eq!(read_u32(&body, 4), Some(NvDrvError::Unsupported.result() as u32));
    }

    fn memory_write_bad_path(process: &mut GuestProcessSession, address: u64, bytes: &[u8]) {
        process.address_space_mut().unwrap().write(address, bytes).unwrap();
    }
}

fn parse_hipc_mapped_buffer(
    bytes: &[u8; HIPC_MESSAGE_SIZE],
    offset: usize,
) -> Option<GuestIpcMappedBuffer> {
    let size_low = u64::from(read_u32(bytes, offset)?);
    let address_low = u64::from(read_u32(bytes, offset.checked_add(4)?)?);
    let descriptor = read_u32(bytes, offset.checked_add(8)?)?;
    // Map2: attribute[0:1], address[36:38] in bits[2:4],
    // size[32:35] in bits[24:27], address[32:35] in bits[28:31].
    // Only the Normal transfer attribute is supported in this phase.
    if descriptor & 0x00FF_FFE3 != 0 {
        return None;
    }
    let size_high = u64::from((descriptor >> 24) & 0xF);
    let address_high = u64::from((descriptor >> 28) & 0xF)
        | (u64::from(descriptor & 0x1C) << 2);
    let size = size_low | (size_high << 32);
    let address = address_low | (address_high << 32);
    if size != 0 && (address == 0 || address.checked_add(size).is_none()) {
        return None;
    }
    Some(GuestIpcMappedBuffer { address, size })
}

fn parse_hipc_receive_static(
    bytes: &[u8; HIPC_MESSAGE_SIZE],
    offset: usize,
) -> Option<GuestIpcReceiveStatic> {
    let address_low = u64::from(read_u32(bytes, offset)?);
    let descriptor = read_u32(bytes, offset.checked_add(4)?)?;
    // ReceiveListData: address[32:38] in bits[0:6], bits[7:15]
    // reserved, and a 16-bit size in bits[16:31].
    if descriptor & 0x0000_FF80 != 0 {
        return None;
    }
    let address = address_low | (u64::from(descriptor & 0x7F) << 32);
    let size = u64::from(descriptor >> 16);
    if (address == 0) != (size == 0) || address.checked_add(size).is_none() {
        return None;
    }
    Some(GuestIpcReceiveStatic { address, size })
}

fn decode_server_pointer_buffer(
    tls_address: u64,
    bytes: &[u8; HIPC_MESSAGE_SIZE],
) -> Result<Option<(u64, usize)>, GuestSyncSvcResult> {
    let parsed = parse_hipc_request(tls_address, bytes)
        .ok_or(GuestSyncSvcResult::InvalidState)?;
    // The server's ReceiveListData buffer is for the next incoming request.
    // Its presence is independent of PointerData descriptors in this response.
    match parsed.receive_static_mode {
        0 if parsed.receive_static_count == 0 => Ok(None),
        2 if parsed.receive_static_count == 1 => {
            let descriptor = parsed.receive_static_buffers[0];
            let size = usize::try_from(descriptor.size)
                .map_err(|_| GuestSyncSvcResult::InvalidPointer)?;
            let end = descriptor.address.checked_add(descriptor.size)
                .ok_or(GuestSyncSvcResult::InvalidPointer)?;
            if descriptor.address == 0 && descriptor.size == 0 {
                return Ok(None);
            }
            if descriptor.address == 0 || descriptor.size == 0
                || descriptor.address & 0xF != 0
                || size > POINTER_BUFFER_SIZE as usize
                || end <= descriptor.address
            {
                return Err(GuestSyncSvcResult::InvalidPointer);
            }
            Ok(Some((descriptor.address, size)))
        }
        _ => Err(GuestSyncSvcResult::InvalidState),
    }
}

fn read_server_pointer_buffer(
    process: &GuestProcessSession,
    tls_address: u64,
) -> Result<Option<GuestIpcPointerBufferRegion>, GuestSyncSvcResult> {
    let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
    process.address_space().ok_or(GuestSyncSvcResult::InvalidState)?
        .read(tls_address, &mut bytes)
        .map_err(|_| GuestSyncSvcResult::InvalidPointer)?;
    let Some((address, size)) = decode_server_pointer_buffer(tls_address, &bytes)? else {
        return Ok(None);
    };
    let memory = process.address_space().ok_or(GuestSyncSvcResult::InvalidState)?;
    let identity = (memory.validate_read(address, size) && memory.validate_write(address, size))
        .then(|| memory.mapped_region_identity(address, size).ok())
        .flatten();
    Ok(Some(GuestIpcPointerBufferRegion { address, size, identity }))
}

fn validate_no_reply_buffer(
    process: &GuestProcessSession,
    tls_address: u64,
) -> Result<(), GuestSyncSvcResult> {
    let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
    process.address_space().ok_or(GuestSyncSvcResult::InvalidState)?
        .read(tls_address, &mut bytes)
        .map_err(|_| GuestSyncSvcResult::InvalidPointer)?;
    let parsed = parse_hipc_request(tls_address, &bytes)
        .ok_or(GuestSyncSvcResult::InvalidState)?;
    if parsed.message_type != HIPC_CMIF_RESPONSE
        || parsed.pointer_count != 0 || parsed.send_count != 0
        || parsed.receive_count != 0 || parsed.exchange_count != 0
        || parsed.raw_len != 0 || parsed.has_pid
        || parsed.copy_count != 0 || parsed.move_count != 0
    {
        return Err(GuestSyncSvcResult::InvalidState);
    }
    Ok(())
}

fn validate_receive_static_buffers(
    process: &GuestProcessSession,
    request: &ParsedHipcMessage,
) -> Result<(), HorizonIpcError> {
    if request.receive_static_count == 0 {
        return Ok(());
    }
    let memory = process.address_space().ok_or(HorizonIpcError::InvalidState)?;
    for buffer in request.receive_static_buffers.iter().take(request.receive_static_count) {
        if buffer.size == 0 {
            continue;
        }
        let length = usize::try_from(buffer.size).map_err(|_| HorizonIpcError::InvalidPointer)?;
        if buffer.address == 0 || !memory.validate_write(buffer.address, length) {
            return Err(HorizonIpcError::InvalidPointer);
        }
    }
    Ok(())
}

fn read_guest_mapped_buffer(
    process: &GuestProcessSession,
    buffer: GuestIpcMappedBuffer,
    maximum_size: usize,
) -> Result<Vec<u8>, HorizonIpcError> {
    let length = usize::try_from(buffer.size).map_err(|_| HorizonIpcError::InvalidMessage)?;
    if length == 0 || length > maximum_size || buffer.address == 0 {
        return Err(HorizonIpcError::InvalidPointer);
    }
    let mut output = Vec::new();
    output.try_reserve_exact(length).map_err(|_| HorizonIpcError::OutOfResource)?;
    output.resize(length, 0);
    process.address_space().ok_or(HorizonIpcError::InvalidState)?
        .read(buffer.address, &mut output)?;
    Ok(output)
}

fn read_nvdrv_open_path(
    process: &GuestProcessSession,
    request: &ParsedHipcMessage,
) -> Result<Vec<u8>, HorizonIpcError> {
    if request.receive_static_mode != 0 || request.receive_static_count != 0 {
        return Err(HorizonIpcError::UnsupportedMessage);
    }
    if request.send_count == 0 && request.pointer_count == 1
        && request.receive_count == 0 && request.exchange_count == 0 {
        let pointer = request.pointer_buffers[0];
        let length = usize::try_from(pointer.size).map_err(|_| HorizonIpcError::InvalidMessage)?;
        if length == 0 || length > 64 || pointer.address == 0 {
            return Err(HorizonIpcError::InvalidPointer);
        }
        let mut output = Vec::new();
        output.try_reserve_exact(length).map_err(|_| HorizonIpcError::OutOfResource)?;
        output.resize(length, 0);
        process.address_space().ok_or(HorizonIpcError::InvalidState)?
            .read(pointer.address, &mut output)?;
        return normalize_nvdrv_path(output);
    }
    if request.pointer_count == 0 && request.send_count == 1
        && request.receive_count == 0 && request.exchange_count == 0 {
        let path = read_guest_mapped_buffer(process, request.send_buffers[0], 64)?;
        return normalize_nvdrv_path(path);
    }
    Err(HorizonIpcError::UnsupportedMessage)
}

fn normalize_nvdrv_path(mut path: Vec<u8>) -> Result<Vec<u8>, HorizonIpcError> {
    let end = path.iter().position(|byte| *byte == 0).unwrap_or(path.len());
    if end == 0 || path[end..].iter().any(|byte| *byte != 0) {
        return Err(HorizonIpcError::InvalidMessage);
    }
    path.truncate(end);
    Ok(path)
}

fn parse_domain_input_objects(
    session: &IpcSession,
    raw: &[u8; HIPC_MESSAGE_SIZE],
    raw_len: usize,
    object_list_offset: usize,
    object_count: usize,
) -> Result<DomainInputObjects, HorizonIpcError> {
    if object_count > MAXIMUM_DOMAIN_INPUT_OBJECTS || raw_len > HIPC_MESSAGE_SIZE {
        return Err(HorizonIpcError::LimitReached);
    }
    let object_bytes = object_count.checked_mul(4)
        .ok_or(HorizonIpcError::InvalidMessage)?;
    let object_list_end = object_list_offset.checked_add(object_bytes)
        .ok_or(HorizonIpcError::InvalidMessage)?;
    if object_list_end > raw_len {
        return Err(HorizonIpcError::InvalidMessage);
    }
    // libnx reserves 16 bytes before its aligned CMIF data start, then rounds
    // data_words to four-byte HIPC words. Once the data area is aligned, up to
    // 16 bytes of that reserve plus 3 bytes of word rounding can remain after
    // the object IDs. Pointer-size tables are excluded by the service guards.
    if raw_len - object_list_end > CMIF_MAXIMUM_DOMAIN_OBJECT_ALIGNMENT_TAIL {
        return Err(HorizonIpcError::InvalidMessage);
    }

    let mut parsed = DomainInputObjects::empty();
    for index in 0..object_count {
        let offset = object_list_offset.checked_add(index.checked_mul(4)
            .ok_or(HorizonIpcError::InvalidMessage)?)
            .ok_or(HorizonIpcError::InvalidMessage)?;
        let object_id = read_u32(raw, offset).ok_or(HorizonIpcError::InvalidMessage)?;
        if session.service_for_domain_object(object_id).is_none() {
            return Err(HorizonIpcError::InvalidHandle);
        }
        parsed.object_ids[index] = object_id;
    }
    parsed.count = object_count;
    Ok(parsed)
}

fn validate_cmif_control_payload(
    request: &ParsedHipcMessage,
    payload_size: usize,
) -> Result<(), HorizonIpcError> {
    let end = CMIF_HEADER_SIZE.checked_add(payload_size)
        .ok_or(HorizonIpcError::InvalidMessage)?;
    if end > request.raw_len
        || request.raw[end..request.raw_len].iter().any(|byte| *byte != 0)
    {
        return Err(HorizonIpcError::InvalidMessage);
    }
    Ok(())
}

fn validate_nvdrv_auto_buffer_payload(
    payload: &[u8],
    fixed_payload_size: usize,
    expected_output_size: usize,
) -> Result<(), HorizonIpcError> {
    let size_offset = fixed_payload_size;
    let padding_offset = size_offset.checked_add(2).ok_or(HorizonIpcError::InvalidMessage)?;
    let actual_output_size = usize::from(read_u16(payload, size_offset)
        .ok_or(HorizonIpcError::InvalidMessage)?);
    if actual_output_size != expected_output_size
        || payload.get(padding_offset..).is_none_or(|padding| padding.iter().any(|byte| *byte != 0))
    {
        return Err(HorizonIpcError::InvalidMessage);
    }
    Ok(())
}

fn nvdrv_request_has_no_buffers(request: &ParsedHipcMessage) -> bool {
    request.pointer_count == 0
        && request.send_count == 0
        && request.receive_count == 0
        && request.exchange_count == 0
        && request.receive_static_mode == 0
        && request.receive_static_count == 0
}

fn decode_nvhost_ctrl_user_event_id(event_id: u32) -> Option<u32> {
    if event_id < crate::nvhost_syncpoint::MAX_NVHOST_USER_EVENTS as u32 {
        Some(event_id)
    } else if event_id & !0x3F == 0x1000_0000 {
        Some(event_id & 0x3F)
    } else {
        None
    }
}

fn decode_nvhost_ctrl_event_syncpoint(event_id: u32) -> Option<u32> {
    if (event_id >> 28) == 1 {
        Some((event_id >> 16) & 0x0FFF)
    } else if (event_id >> 28) == 0 {
        Some(event_id >> 4)
    } else {
        None
    }
}

fn validate_nvdrv_payload(payload: &[u8], expected_size: usize)
    -> Result<(), HorizonIpcError> {
    if payload.len() < expected_size || payload[expected_size..].iter().any(|byte| *byte != 0) {
        return Err(HorizonIpcError::InvalidMessage);
    }
    Ok(())
}

fn read_nvdrv_ioctl_input(
    process: &GuestProcessSession,
    request: &ParsedHipcMessage,
    expected_size: usize,
) -> Result<Vec<u8>, HorizonIpcError> {
    if expected_size == 0 || expected_size > MAXIMUM_NVDRV_IOCTL_BYTES {
        return Err(HorizonIpcError::UnsupportedMessage);
    }
    if request.pointer_count == 0 && request.send_count == 1 {
        let buffer = request.send_buffers[0];
        if buffer.size != expected_size as u64 {
            return Err(HorizonIpcError::InvalidMessage);
        }
        return read_guest_mapped_buffer(process, buffer, MAXIMUM_NVDRV_IOCTL_BYTES);
    }
    if request.send_count == 0 && request.pointer_count == 1 {
        let pointer = request.pointer_buffers[0];
        if pointer.size != expected_size as u64 || pointer.address == 0 {
            return Err(HorizonIpcError::InvalidPointer);
        }
        let mut output = Vec::new();
        output.try_reserve_exact(expected_size).map_err(|_| HorizonIpcError::OutOfResource)?;
        output.resize(expected_size, 0);
        process.address_space().ok_or(HorizonIpcError::InvalidState)?
            .read(pointer.address, &mut output)?;
        return Ok(output);
    }
    if request.send_count == 0 && request.pointer_count == 0
        && request.exchange_count == 1
    {
        return read_guest_mapped_buffer(
            process, request.exchange_buffers[0], MAXIMUM_NVDRV_IOCTL_BYTES,
        );
    }
    Err(HorizonIpcError::UnsupportedMessage)
}

fn read_nvdrv_auto_input(
    process: &GuestProcessSession,
    request: &ParsedHipcMessage,
    index: usize,
    expected_size: Option<usize>,
    maximum_size: usize,
) -> Result<Vec<u8>, HorizonIpcError> {
    if index >= request.pointer_count || index >= request.send_count
        || maximum_size == 0
    {
        return Err(HorizonIpcError::UnsupportedMessage);
    }
    let pointer = request.pointer_buffers[index];
    let mapped = request.send_buffers[index];
    if pointer.index != index as u32 {
        return Err(HorizonIpcError::InvalidMessage);
    }

    let pointer_length = usize::try_from(pointer.size)
        .map_err(|_| HorizonIpcError::InvalidPointer)?;
    let mapped_length = usize::try_from(mapped.size)
        .map_err(|_| HorizonIpcError::InvalidPointer)?;
    let selected = if pointer_length != 0 {
        if pointer.address == 0 || mapped.address != 0 || mapped_length != 0 {
            return Err(HorizonIpcError::InvalidMessage);
        }
        GuestIpcMappedBuffer { address: pointer.address, size: pointer.size }
    } else if mapped_length != 0 {
        if pointer.address != 0 || mapped.address == 0 {
            return Err(HorizonIpcError::InvalidMessage);
        }
        mapped
    } else {
        if pointer.address != 0 || mapped.address != 0 {
            return Err(HorizonIpcError::InvalidMessage);
        }
        if expected_size.is_some_and(|size| size != 0) {
            return Err(HorizonIpcError::InvalidPointer);
        }
        return Ok(Vec::new());
    };

    let length = usize::try_from(selected.size).map_err(|_| HorizonIpcError::InvalidPointer)?;
    if length == 0 || length > maximum_size
        || expected_size.is_some_and(|size| size != length)
    {
        return Err(HorizonIpcError::InvalidMessage);
    }
    read_guest_mapped_buffer(process, selected, maximum_size)
}

fn select_nvdrv_auto_output_buffer_at(
    request: &ParsedHipcMessage,
    index: usize,
    expected_size: Option<usize>,
) -> Result<Option<GuestIpcMappedBuffer>, HorizonIpcError> {
    if index >= request.receive_count || index >= request.receive_static_count
        || request.exchange_count != 0
    {
        return Err(HorizonIpcError::UnsupportedMessage);
    }
    let static_buffer = request.receive_static_buffers[index];
    let mapped_buffer = request.receive_buffers[index];
    let static_empty = static_buffer.address == 0 && static_buffer.size == 0;
    let mapped_empty = mapped_buffer.address == 0 && mapped_buffer.size == 0;
    if !static_empty && !mapped_empty {
        return Err(HorizonIpcError::InvalidMessage);
    }
    let selected = if static_empty {
        (!mapped_empty).then_some(mapped_buffer)
    } else {
        Some(GuestIpcMappedBuffer { address: static_buffer.address, size: static_buffer.size })
    };
    if let Some(expected_size) = expected_size {
        if expected_size == 0 {
            if selected.is_some() { return Err(HorizonIpcError::InvalidMessage); }
            return Ok(None);
        }
        let buffer = selected.ok_or(HorizonIpcError::InvalidPointer)?;
        if buffer.address == 0 || buffer.size != expected_size as u64 {
            return Err(HorizonIpcError::InvalidPointer);
        }
        return Ok(Some(buffer));
    }
    if let Some(buffer) = selected {
        if buffer.address == 0 || buffer.size == 0
            || buffer.size > MAXIMUM_NVDRV_IOCTL_BYTES as u64
        {
            return Err(HorizonIpcError::InvalidPointer);
        }
        Ok(Some(buffer))
    } else {
        Ok(None)
    }
}

fn select_nvdrv_auto_output_buffer(
    request: &ParsedHipcMessage,
    expected_size: usize,
) -> Result<Option<GuestIpcMappedBuffer>, HorizonIpcError> {
    if request.receive_count != 1 || request.receive_static_count != 1
        || request.exchange_count != 0
    {
        return Err(HorizonIpcError::UnsupportedMessage);
    }
    let static_buffer = request.receive_static_buffers[0];
    let mapped_buffer = request.receive_buffers[0];
    let static_empty = static_buffer.address == 0 && static_buffer.size == 0;
    let mapped_empty = mapped_buffer.address == 0 && mapped_buffer.size == 0;

    if expected_size == 0 {
        if !static_empty || !mapped_empty {
            return Err(HorizonIpcError::InvalidMessage);
        }
        return Ok(None);
    }
    if static_buffer.size != 0 {
        if mapped_empty && static_buffer.address != 0
            && static_buffer.size == expected_size as u64
        {
            return Ok(Some(GuestIpcMappedBuffer {
                address: static_buffer.address,
                size: static_buffer.size,
            }));
        }
        return Err(HorizonIpcError::InvalidMessage);
    }
    if static_empty && mapped_buffer.address != 0
        && mapped_buffer.size == expected_size as u64
    {
        return Ok(Some(mapped_buffer));
    }
    Err(HorizonIpcError::InvalidMessage)
}

fn select_nvdrv_output_buffer(
    request: &ParsedHipcMessage,
) -> Result<GuestIpcMappedBuffer, HorizonIpcError> {
    if request.send_count > 2 || request.pointer_count > 1
        || request.receive_count > 1 || request.exchange_count > 1
        || (request.receive_count == 0 && request.exchange_count == 0)
        || (request.receive_count != 0 && request.exchange_count != 0)
    {
        return Err(HorizonIpcError::UnsupportedMessage);
    }
    let output = if request.receive_count == 1 {
        request.receive_buffers[0]
    } else {
        request.exchange_buffers[0]
    };
    if output.address == 0 || output.size == 0
        || output.size > MAXIMUM_NVDRV_IOCTL_BYTES as u64
    {
        return Err(HorizonIpcError::InvalidPointer);
    }
    Ok(output)
}

fn validate_nvdrv_output_buffer(
    process: &GuestProcessSession,
    buffer: GuestIpcMappedBuffer,
    minimum_size: usize,
) -> Result<(), HorizonIpcError> {
    let length = usize::try_from(buffer.size).map_err(|_| HorizonIpcError::InvalidPointer)?;
    if buffer.address == 0 || minimum_size == 0
        || length < minimum_size || length > MAXIMUM_NVDRV_IOCTL_BYTES
    {
        return Err(HorizonIpcError::InvalidPointer);
    }
    let memory = process.address_space().ok_or(HorizonIpcError::InvalidState)?;
    if !memory.validate_write(buffer.address, length) {
        return Err(HorizonIpcError::InvalidPointer);
    }
    Ok(())
}

fn write_nvdrv_output(
    process: &mut GuestProcessSession,
    buffer: GuestIpcMappedBuffer,
    bytes: &[u8],
) -> Result<(), HorizonIpcError> {
    if bytes.is_empty() {
        return Err(HorizonIpcError::InvalidPointer);
    }
    validate_nvdrv_output_buffer(process, buffer, bytes.len())?;
    process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?
        .write(buffer.address, bytes)?;
    Ok(())
}

fn build_cmif_response(
    domain: bool,
    result: u64,
    body: &[u8],
    output_domain_ids: &[u32],
    output: &mut [u8; HIPC_MESSAGE_SIZE],
) -> Result<usize, HorizonIpcError> {
    // CmifOutHeader is four u32 fields: SFCO, version, Result, token.
    // Domain responses prepend the 16-byte CmifDomainOutHeader.
    let prefix = if domain { DOMAIN_HEADER_SIZE } else { 0usize };
    let start = prefix.checked_add(CMIF_HEADER_SIZE).ok_or(HorizonIpcError::InvalidMessage)?;
    let body_end = start.checked_add(body.len()).ok_or(HorizonIpcError::InvalidMessage)?;
    let end = body_end.checked_add(output_domain_ids.len().checked_mul(4)
        .ok_or(HorizonIpcError::InvalidMessage)?)
        .ok_or(HorizonIpcError::InvalidMessage)?;
    if end > output.len() {
        return Err(HorizonIpcError::InvalidMessage);
    }
    output.fill(0);
    if domain {
        write_u32(output, 0, output_domain_ids.len() as u32);
    }
    write_u32(output, prefix, CMIF_SFCO);
    write_u32(output, prefix + 4, 0); // version
    write_u32(output, prefix + 8, result as u32);
    write_u32(output, prefix + 12, 0); // token
    output[start..body_end].copy_from_slice(body);
    for (index, object_id) in output_domain_ids.iter().enumerate() {
        write_u32(output, body_end + index * 4, *object_id);
    }
    Ok(end)
}

fn write_hipc_response(
    process: &mut GuestProcessSession,
    tls_address: u64,
    reply: &CmifReply,
) -> Result<(), HorizonIpcError> {
    if reply.raw_len > HIPC_MESSAGE_SIZE - 16 {
        return Err(HorizonIpcError::InvalidMessage);
    }
    let mut response = [0u8; HIPC_MESSAGE_SIZE];
    let raw_padded = reply.raw_len.checked_add(3)
        .ok_or(HorizonIpcError::InvalidMessage)? & !3usize;
    write_u32(&mut response, 0, HIPC_CMIF_RESPONSE as u32);

    if reply.tipc {
        // TIPC data starts immediately after the HIPC header and any special
        // handle descriptor; unlike CMIF it has no 16-byte data alignment.
        let data_start = if let Some((handle, is_copy)) = reply.output_handle {
            write_u32(&mut response, 8, if is_copy { 1 << 1 } else { 1 << 5 });
            write_u32(&mut response, 12, handle);
            16usize
        } else {
            8usize
        };
        let data_words = raw_padded / 4;
        if data_words > 0x3FF || data_start + reply.raw_len > response.len() {
            return Err(HorizonIpcError::InvalidMessage);
        }
        let mut word1 = data_words as u32;
        if reply.output_handle.is_some() {
            word1 |= 1 << 31;
        }
        write_u32(&mut response, 4, word1);
        response[data_start..data_start + reply.raw_len]
            .copy_from_slice(&reply.raw[..reply.raw_len]);
    } else {
        let data_words = (raw_padded + 16) / 4;
        if data_words > 0x3FF {
            return Err(HorizonIpcError::InvalidMessage);
        }
        let mut word1 = data_words as u32 | (2 << 10);
        if let Some((handle, is_copy)) = reply.output_handle {
            word1 |= 1 << 31;
            write_u32(&mut response, 8, if is_copy { 1 << 1 } else { 1 << 5 });
            write_u32(&mut response, 12, handle);
        }
        write_u32(&mut response, 4, word1);
        response[16..16 + reply.raw_len].copy_from_slice(&reply.raw[..reply.raw_len]);
    }

    let memory = process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?;
    memory.write(tls_address, &response)?;
    Ok(())
}

fn npad_index_from_id(npad_id: u32) -> Option<usize> {
    match npad_id {
        0..=7 => Some(npad_id as usize), // Player1..Player8
        16 => Some(9),                   // Unknown
        32 => Some(8),                   // Handheld
        _ => None,
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    Some(u16::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    Some(u64::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}



fn capture_ipc_handle_transfers(
    ipc_runtime: &GuestIpcRuntime,
    process: &GuestProcessSession,
    sync_runtime: &GuestSyncRuntime,
    request: &ParsedHipcMessage,
) -> Result<Vec<SmServiceHandleTransfer>, GuestSyncSvcResult> {
    capture_ipc_handle_values(
        ipc_runtime,
        process,
        sync_runtime,
        &request.copy_handles[..request.copy_count],
        &request.move_handles[..request.move_count],
    )
}

fn capture_ipc_handle_values(
    ipc_runtime: &GuestIpcRuntime,
    process: &GuestProcessSession,
    sync_runtime: &GuestSyncRuntime,
    copy_handles: &[u32],
    move_handles: &[u32],
) -> Result<Vec<SmServiceHandleTransfer>, GuestSyncSvcResult> {
    let transfer_count = copy_handles.len().checked_add(move_handles.len())
        .ok_or(GuestSyncSvcResult::OutOfResource)?;
    let mut transfers = Vec::new();
    transfers.try_reserve_exact(transfer_count)
        .map_err(|_| GuestSyncSvcResult::OutOfResource)?;

    let mut capture = |handle_index: usize,
                       move_handle: bool,
                       source_handle: u32|
     -> Result<(), GuestSyncSvcResult> {
        let object = match process.handle_object(source_handle)
            .map_err(|_| GuestSyncSvcResult::InvalidHandle)?
        {
            GuestHandleObject::Event { .. } => {
                SmServiceHandleTransferObject::Event(
                    sync_runtime.export_event_handle(process, source_handle)?,
                )
            }
            GuestHandleObject::Process { .. } => {
                SmServiceHandleTransferObject::Process(
                    sync_runtime.export_process_wait_handle(process, source_handle)?,
                )
            }
            GuestHandleObject::Thread { .. } | GuestHandleObject::ThreadWait { .. } => {
                SmServiceHandleTransferObject::Thread(
                    sync_runtime.export_thread_wait_handle(process, source_handle)?,
                )
            }
            GuestHandleObject::SharedMemory { .. } => {
                ipc_runtime.export_shared_memory_handle(process, source_handle)?
            }
            GuestHandleObject::TransferMemory { .. } => {
                let transfer = process.export_transfer_memory_handle(source_handle)
                    .map_err(|_| GuestSyncSvcResult::InvalidHandle)?;
                SmServiceHandleTransferObject::TransferMemory(transfer)
            }
            GuestHandleObject::Session { .. } => {
                ipc_runtime.export_session_handle(process, source_handle, move_handle)?
            }
            GuestHandleObject::ServicePort { object_id } => {
                if !sm_service_port_is_live(object_id) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
                // Moving this capability does not move registration authority:
                // UnregisterService remains bound to the original SM client.
                SmServiceHandleTransferObject::ServicePort {
                    port_object_id: object_id,
                }
            }
        };
        transfers.push(SmServiceHandleTransfer {
            handle_index,
            move_handle,
            source_handle,
            object,
        });
        Ok(())
    };

    for (index, source_handle) in copy_handles.iter().copied().enumerate() {
        // Copy descriptors may intentionally duplicate the same source handle;
        // each descriptor produces a distinct receiver-local alias.
        capture(index, false, source_handle)?;
    }
    for (index, source_handle) in move_handles.iter().copied().enumerate() {
        if move_handles[..index].contains(&source_handle) {
            return Err(GuestSyncSvcResult::InvalidHandle);
        }
        capture(index, true, source_handle)?;
    }
    Ok(transfers)
}

fn rollback_imported_ipc_handles(
    ipc_runtime: &mut GuestIpcRuntime,
    process: &mut GuestProcessSession,
    sync_runtime: Option<&mut GuestSyncRuntime>,
    handles: &[u32],
) {
    let mut sync_runtime = sync_runtime;
    for handle in handles.iter().copied() {
        match process.handle_object(handle) {
            Ok(GuestHandleObject::Event { .. }
                | GuestHandleObject::Process { .. }
                | GuestHandleObject::Thread { .. }
                | GuestHandleObject::ThreadWait { .. }) => {
                if let Some(runtime) = sync_runtime.as_deref_mut() {
                    let _ = runtime.close_handle(process, handle);
                } else {
                    let _ = process.close_handle(handle);
                }
            }
            Ok(_) | Err(_) => {
                let _ = process.close_handle(handle);
            }
        }
    }
    ipc_runtime.prune_orphaned_shared_memories(process);
    ipc_runtime.prune_orphaned_sessions(process);
}

fn import_ipc_handle_transfers(
    ipc_runtime: &mut GuestIpcRuntime,
    process: &mut GuestProcessSession,
    sync_runtime: Option<&mut GuestSyncRuntime>,
    request: &mut [u8; HIPC_MESSAGE_SIZE],
    transfers: &[SmServiceHandleTransfer],
    service_ports_live: bool,
) -> Result<Vec<u32>, GuestSyncSvcResult> {
    if transfers.is_empty() {
        return Ok(Vec::new());
    }
    let mut sync_runtime = sync_runtime;
    let mut imported = Vec::new();
    imported.try_reserve_exact(transfers.len())
        .map_err(|_| GuestSyncSvcResult::OutOfResource)?;

    for transfer in transfers {
        let result = match &transfer.object {
            SmServiceHandleTransferObject::Event(event) => sync_runtime.as_deref_mut()
                .ok_or(GuestSyncSvcResult::InvalidState)
                .and_then(|runtime| runtime.import_event_handles(
                    process, std::slice::from_ref(event),
                ))
                .and_then(|mut handles| handles.pop().ok_or(GuestSyncSvcResult::InvalidState)),
            SmServiceHandleTransferObject::Process(process_wait) => sync_runtime.as_deref_mut()
                .ok_or(GuestSyncSvcResult::InvalidState)
                .and_then(|runtime| runtime.import_process_wait_handles(
                    process, std::slice::from_ref(process_wait),
                ))
                .and_then(|mut handles| handles.pop().ok_or(GuestSyncSvcResult::InvalidState)),
            SmServiceHandleTransferObject::Thread(thread_wait) => sync_runtime.as_deref_mut()
                .ok_or(GuestSyncSvcResult::InvalidState)
                .and_then(|runtime| runtime.import_thread_wait_handles(
                    process, std::slice::from_ref(thread_wait),
                ))
                .and_then(|mut handles| handles.pop().ok_or(GuestSyncSvcResult::InvalidState)),
            SmServiceHandleTransferObject::SharedMemory { object_id, backing } => {
                ipc_runtime.import_shared_memory_handle(process, *object_id, backing)
            }
            SmServiceHandleTransferObject::KernelSharedMemory(transfer) => {
                ipc_runtime.import_kernel_shared_memory_handle(process, transfer)
            }
            SmServiceHandleTransferObject::TransferMemory(transfer) => {
                process.import_transfer_memory_handle(transfer)
                    .map_err(|_| GuestSyncSvcResult::OutOfResource)
            }
            SmServiceHandleTransferObject::Session { session, lease } => {
                ipc_runtime.import_session_handle(process, *session, lease)
            }
            SmServiceHandleTransferObject::AppletResourceSession { session, backing } => {
                ipc_runtime.import_applet_resource_session_handle(process, *session, backing)
            }
            SmServiceHandleTransferObject::BuiltinHidSession { session, backing } => {
                ipc_runtime.import_builtin_hid_session_handle(process, *session, backing.clone())
            }
            SmServiceHandleTransferObject::BuiltinNvDrvSession(session) => {
                ipc_runtime.import_builtin_nvdrv_session_handle(process, *session)
            }
            SmServiceHandleTransferObject::BuiltinSmSession(session) => {
                ipc_runtime.import_builtin_sm_session_handle(process, *session)
            }
            SmServiceHandleTransferObject::ServicePort { port_object_id } => {
                if !service_ports_live {
                    Err(GuestSyncSvcResult::InvalidHandle)
                } else {
                    process.insert_service_port_handle(*port_object_id)
                        .map_err(|_| GuestSyncSvcResult::OutOfResource)
                }
            }
        };
        let handle = match result {
            Ok(handle) => handle,
            Err(error) => {
                rollback_imported_ipc_handles(
                    ipc_runtime, process, sync_runtime.as_deref_mut(), &imported,
                );
                return Err(error);
            }
        };
        imported.push(handle);
        if let Err(error) = rewrite_hipc_handle_descriptor(
            request, transfer.move_handle, transfer.handle_index, handle,
        ) {
            rollback_imported_ipc_handles(
                ipc_runtime, process, sync_runtime.as_deref_mut(), &imported,
            );
            return Err(error);
        }
    }
    Ok(imported)
}

fn hipc_handle_descriptor_offset(
    request: &[u8; HIPC_MESSAGE_SIZE],
    move_descriptor: bool,
    index: usize,
) -> Option<usize> {
    let word1 = read_u32(request, 4)?;
    if word1 & (1 << 31) == 0 {
        return None;
    }
    let header = read_u32(request, 8)?;
    let has_pid = header & 1 != 0;
    let copy_count = ((header >> 1) & 0xF) as usize;
    let move_count = ((header >> 5) & 0xF) as usize;
    if copy_count > MAXIMUM_COPY_HANDLES || move_count > MAXIMUM_MOVE_HANDLES
        || (header & 0xFFFF_FE00) != 0
    {
        return None;
    }
    let count = if move_descriptor { move_count } else { copy_count };
    if index >= count {
        return None;
    }
    let mut offset = 12usize.checked_add(if has_pid { 8 } else { 0 })?;
    if move_descriptor {
        offset = offset.checked_add(copy_count.checked_mul(4)?)?;
    }
    offset.checked_add(index.checked_mul(4)?)
}

fn rewrite_hipc_handle_descriptor(
    request: &mut [u8; HIPC_MESSAGE_SIZE],
    move_descriptor: bool,
    index: usize,
    handle: u32,
) -> Result<(), GuestSyncSvcResult> {
    let offset = hipc_handle_descriptor_offset(request, move_descriptor, index)
        .ok_or(GuestSyncSvcResult::InvalidState)?;
    write_u32(request, offset, handle);
    Ok(())
}

fn capture_ipc_buffer_transfers(
    process: &GuestProcessSession,
    request: &ParsedHipcMessage,
) -> Result<Vec<SmServiceBufferTransfer>, GuestSyncSvcResult> {
    let descriptor_count = request.pointer_count
        .checked_add(request.send_count)
        .and_then(|count| count.checked_add(request.receive_count))
        .and_then(|count| count.checked_add(request.exchange_count))
        .and_then(|count| count.checked_add(request.receive_static_count))
        .ok_or(GuestSyncSvcResult::OutOfResource)?;
    if descriptor_count == 0 {
        return Ok(Vec::new());
    }
    let mut transfers = Vec::new();
    transfers.try_reserve_exact(descriptor_count)
        .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
    let memory = process.address_space().ok_or(GuestSyncSvcResult::InvalidState)?;
    let mut total_bytes = 0usize;

    let mut capture = |kind: GuestIpcBufferDescriptorKind,
                       index: usize,
                       address: u64,
                       size_raw: u64|
     -> Result<(), GuestSyncSvcResult> {
        let size = usize::try_from(size_raw).map_err(|_| GuestSyncSvcResult::OutOfRange)?;
        if address == 0 || size == 0
            || address.checked_add(size_raw).is_none()
            || (kind.requires_page_alignment()
                && (address % PAGE_SIZE as u64 != 0 || size % PAGE_SIZE != 0))
        {
            return Err(GuestSyncSvcResult::InvalidPointer);
        }
        total_bytes = total_bytes.checked_add(size)
            .ok_or(GuestSyncSvcResult::OutOfResource)?;
        if total_bytes > MAXIMUM_IPC_TRANSFER_BYTES {
            return Err(GuestSyncSvcResult::LimitReached);
        }
        if (kind.reads_client() && !memory.validate_read(address, size))
            || (kind.writes_client() && !memory.validate_write(address, size))
        {
            return Err(GuestSyncSvcResult::InvalidPointer);
        }
        let identity = memory.mapped_region_identity(address, size)
            .map_err(|_| GuestSyncSvcResult::InvalidPointer)?;
        let mut initial_data = Vec::new();
        if kind.reads_client() {
            initial_data.try_reserve_exact(size)
                .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
            initial_data.resize(size, 0);
            memory.read(address, &mut initial_data)
                .map_err(|_| GuestSyncSvcResult::InvalidPointer)?;
        }
        transfers.push(SmServiceBufferTransfer {
            kind,
            index,
            client_address: address,
            size,
            client_mapping_identity: identity,
            initial_data,
            output_data: Vec::new(),
            server_address: None,
            server_mapping_identity: None,
            server_mapping_size: None,
        });
        Ok(())
    };

    for (index, descriptor) in request.pointer_buffers[..request.pointer_count]
        .iter().copied().enumerate()
    {
        capture(
            GuestIpcBufferDescriptorKind::Pointer,
            index,
            descriptor.address,
            descriptor.size,
        )?;
    }
    for (index, descriptor) in request.send_buffers[..request.send_count]
        .iter().copied().enumerate()
    {
        capture(
            GuestIpcBufferDescriptorKind::Send,
            index,
            descriptor.address,
            descriptor.size,
        )?;
    }
    for (index, descriptor) in request.receive_buffers[..request.receive_count]
        .iter().copied().enumerate()
    {
        capture(
            GuestIpcBufferDescriptorKind::Receive,
            index,
            descriptor.address,
            descriptor.size,
        )?;
    }
    for (index, descriptor) in request.exchange_buffers[..request.exchange_count]
        .iter().copied().enumerate()
    {
        capture(
            GuestIpcBufferDescriptorKind::Exchange,
            index,
            descriptor.address,
            descriptor.size,
        )?;
    }
    for (index, descriptor) in request.receive_static_buffers[..request.receive_static_count]
        .iter().copied().enumerate()
    {
        capture(
            GuestIpcBufferDescriptorKind::ReceiveStatic,
            index,
            descriptor.address,
            descriptor.size,
        )?;
    }

    // Overlapping copy-back destinations can make descriptor order observable
    // and are not supported by this bounded snapshot transport.
    for (index, left) in transfers.iter().enumerate() {
        if !left.kind.writes_client() { continue; }
        let left_end = left.client_address.checked_add(left.size as u64)
            .ok_or(GuestSyncSvcResult::InvalidPointer)?;
        for right in transfers.iter().skip(index + 1) {
            if !right.kind.writes_client() { continue; }
            let right_end = right.client_address.checked_add(right.size as u64)
                .ok_or(GuestSyncSvcResult::InvalidPointer)?;
            if left.client_address < right_end && right.client_address < left_end {
                return Err(GuestSyncSvcResult::InvalidPointer);
            }
        }
    }
    Ok(transfers)
}

fn hipc_descriptor_address_offset(
    request: &[u8; HIPC_MESSAGE_SIZE],
    kind: GuestIpcBufferDescriptorKind,
    index: usize,
) -> Option<usize> {
    let word0 = read_u32(request, 0)?;
    let word1 = read_u32(request, 4)?;
    let pointer_count = ((word0 >> 16) & 0xF) as usize;
    let send_count = ((word0 >> 20) & 0xF) as usize;
    let receive_count = ((word0 >> 24) & 0xF) as usize;
    let exchange_count = ((word0 >> 28) & 0xF) as usize;
    let raw_total = ((word1 & 0x3FF) as usize).checked_mul(4)?;
    let receive_static_mode = ((word1 >> 10) & 0xF) as usize;
    let has_handle_desc = (word1 & (1 << 31)) != 0;
    let mut cursor = 8usize;
    if has_handle_desc {
        let header = read_u32(request, cursor)?;
        cursor = cursor.checked_add(4)?;
        if header & 1 != 0 {
            cursor = cursor.checked_add(8)?;
        }
        let copy_count = ((header >> 1) & 0xF) as usize;
        let move_count = ((header >> 5) & 0xF) as usize;
        cursor = cursor.checked_add(copy_count.checked_add(move_count)?.checked_mul(4)?)?;
    }
    let selected = match kind {
        GuestIpcBufferDescriptorKind::Pointer => {
            if index >= pointer_count { return None; }
            cursor.checked_add(index.checked_mul(8)?)?
        }
        GuestIpcBufferDescriptorKind::Send => {
            if index >= send_count { return None; }
            cursor.checked_add(pointer_count.checked_mul(8)?)?
                .checked_add(index.checked_mul(12)?)?
        }
        GuestIpcBufferDescriptorKind::Receive => {
            if index >= receive_count { return None; }
            cursor.checked_add(pointer_count.checked_mul(8)?)?
                .checked_add(send_count.checked_mul(12)?)?
                .checked_add(index.checked_mul(12)?)?
        }
        GuestIpcBufferDescriptorKind::Exchange => {
            if index >= exchange_count { return None; }
            cursor.checked_add(pointer_count.checked_mul(8)?)?
                .checked_add(send_count.checked_mul(12)?)?
                .checked_add(receive_count.checked_mul(12)?)?
                .checked_add(index.checked_mul(12)?)?
        }
        GuestIpcBufferDescriptorKind::ReceiveStatic => {
            let count = match receive_static_mode {
                0 | 1 => 0,
                2 => 1,
                mode => mode.checked_sub(2)?,
            };
            if index >= count { return None; }
            let descriptors_end = cursor
                .checked_add(pointer_count.checked_mul(8)?)?
                .checked_add(send_count.checked_mul(12)?)?
                .checked_add(receive_count.checked_mul(12)?)?
                .checked_add(exchange_count.checked_mul(12)?)?;
            let minimum = descriptors_end.checked_add(raw_total)?;
            hipc_receive_list_offset(request, minimum)?
                .checked_add(index.checked_mul(8)?)?
        }
    };
    selected.checked_add(match kind {
        GuestIpcBufferDescriptorKind::Pointer
        | GuestIpcBufferDescriptorKind::ReceiveStatic => 8,
        _ => 12,
    })?;
    Some(selected)
}

fn rewrite_hipc_pointer_address(
    request: &mut [u8; HIPC_MESSAGE_SIZE],
    index: usize,
    address: u64,
) -> Result<(), GuestSyncSvcResult> {
    let offset = hipc_descriptor_address_offset(
        request,
        GuestIpcBufferDescriptorKind::Pointer,
        index,
    ).ok_or(GuestSyncSvcResult::InvalidState)?;
    let old_word0 = read_u32(request, offset).ok_or(GuestSyncSvcResult::InvalidState)?;
    let _old_word1 = read_u32(request, offset + 4)
        .ok_or(GuestSyncSvcResult::InvalidState)?;
    let high_mask = (0xFu32 << 12) | (0x7u32 << 6);
    let new_word0 = (old_word0 & !high_mask)
        | ((((address >> 32) as u32) & 0xF) << 12)
        | ((((address >> 36) as u32) & 0x7) << 6);
    write_u32(request, offset, new_word0);
    write_u32(request, offset + 4, address as u32);
    Ok(())
}

fn rewrite_hipc_descriptor_address(
    request: &mut [u8; HIPC_MESSAGE_SIZE],
    transfer: &SmServiceBufferTransfer,
    address: u64,
) -> Result<(), GuestSyncSvcResult> {
    let offset = hipc_descriptor_address_offset(request, transfer.kind, transfer.index)
        .ok_or(GuestSyncSvcResult::InvalidState)?;
    match transfer.kind {
        GuestIpcBufferDescriptorKind::Pointer => {
            let old_word0 = read_u32(request, offset).ok_or(GuestSyncSvcResult::InvalidState)?;
            let _old_word1 = read_u32(request, offset + 4)
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            let high_mask = (0xFu32 << 12) | (0x7u32 << 6);
            let new_word0 = (old_word0 & !high_mask)
                | ((((address >> 32) as u32) & 0xF) << 12)
                | ((((address >> 36) as u32) & 0x7) << 6);
            write_u32(request, offset, new_word0);
            write_u32(request, offset + 4, address as u32);
        }
        GuestIpcBufferDescriptorKind::Send
        | GuestIpcBufferDescriptorKind::Receive
        | GuestIpcBufferDescriptorKind::Exchange => {
            let descriptor = read_u32(request, offset + 8)
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            let address_mask = (0xFu32 << 28) | (0x7u32 << 2);
            let new_descriptor = (descriptor & !address_mask)
                | ((((address >> 32) as u32) & 0xF) << 28)
                | ((((address >> 36) as u32) & 0x7) << 2);
            write_u32(request, offset + 4, address as u32);
            write_u32(request, offset + 8, new_descriptor);
        }
        GuestIpcBufferDescriptorKind::ReceiveStatic => {
            let descriptor = read_u32(request, offset + 4)
                .ok_or(GuestSyncSvcResult::InvalidState)?;
            write_u32(request, offset, address as u32);
            write_u32(
                request,
                offset + 4,
                (descriptor & !0x7F) | (((address >> 32) as u32) & 0x7F),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod registered_service_request_reply_tests {
    use super::*;
    use crate::a64_cpu::A64State;
    use crate::guest_memory::{GuestMemory, Permissions};
    use crate::guest_process::GuestThreadState;

    const TEST_TLS_BASE: u64 = 0x1000;
    const TEST_IPC_BUFFER: u64 = TEST_TLS_BASE + TLS_IPC_BUFFER_OFFSET;
    const TEST_ACCEPT_OUTPUT: u64 = 0x2000;
    const TEST_HANDLES_ARRAY: u64 = 0x3000;

    fn sm_tipc_request(command_id: u16, payload: &[u8]) -> ParsedHipcMessage {
        let mut request = ParsedHipcMessage {
            message_type: HIPC_TIPC_COMMAND_BASE + command_id,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: payload.len(),
            has_pid: false,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };
        request.raw[..payload.len()].copy_from_slice(payload);
        request
    }

    fn cmif_request(command_id: u32, payload: &[u8]) -> ParsedHipcMessage {
        let mut request = sm_tipc_request(0, &[]);
        request.message_type = HIPC_CMIF_REQUEST;
        request.raw_len = CMIF_HEADER_SIZE + payload.len();
        write_u32(&mut request.raw, 0, CMIF_SFCI);
        write_u32(&mut request.raw, 8, command_id);
        request.raw[CMIF_HEADER_SIZE..request.raw_len].copy_from_slice(payload);
        request
    }

    fn sm_register_tipc_payload(name: [u8; 8], max_sessions: u32, is_light: bool)
        -> [u8; 16] {
        let mut payload = [0u8; 16];
        payload[..8].copy_from_slice(&name);
        write_u32(&mut payload, 8, max_sessions);
        payload[12] = u8::from(is_light);
        payload
    }

    fn process_with_ipc_thread(process_id: u64) -> GuestProcessSession {
        // The test fixtures reserve room for TLS pages plus several IPC staging mappings.
        let memory = GuestMemory::new((PAGE_SIZE * 16) as u64).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(process_id).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process.address_space_mut().unwrap().map(
            TEST_TLS_BASE,
            PAGE_SIZE * 4,
            Permissions::READ_WRITE,
            None,
        ).unwrap();
        process.add_thread(
            1,
            A64State::default(),
            GuestThreadState::Ready,
            32,
            0,
        ).unwrap();
        process.set_thread_resource_lease(1, None, Some(TEST_TLS_BASE)).unwrap();
        process
    }

    // Keep the control-test fixture local to this module; Rust test modules do
    // not share private helpers with sibling modules.
    fn ready_process_for_control_tests_with_id(process_id: u64) -> GuestProcessSession {
        process_with_ipc_thread(process_id)
    }

    fn ready_process_for_shared_memory_transfer_tests(process_id: u64) -> GuestProcessSession {
        let memory = GuestMemory::new((PAGE_SIZE * 128) as u64).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(process_id).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process
    }

    fn register_tipc_sm_client(
        runtime: &mut GuestIpcRuntime,
        process: &mut GuestProcessSession,
        session_index: usize,
    ) {
        let request = ParsedHipcMessage {
            message_type: HIPC_TIPC_COMMAND_BASE,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: 0,
            has_pid: true,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };
        let reply = runtime.dispatch_tipc(process, session_index, &request).unwrap();
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_SUCCESS as u32));
    }

    fn block_thread(process: &mut GuestProcessSession) {
        process.start_thread(1).unwrap();
        process.block_thread(1).unwrap();
    }

    fn resume_thread(
        process: &mut GuestProcessSession,
        result: u32,
        index: Option<u32>,
    ) {
        let mut context = process.thread(1).unwrap().context.clone();
        context.x[0] = u64::from(result);
        if let Some(index) = index {
            context.x[1] = u64::from(index);
        }
        process.resume_thread_with_context(1, context).unwrap();
    }

    fn svc_context(thread_id: u64, registers: [u64; 8]) -> GuestSvcContext {
        GuestSvcContext {
            thread_id,
            pc: 0x1000,
            sp: 0x5000,
            pstate: 0x3C5,
            x: registers,
        }
    }

    fn write_descriptor_free_request_at(
        process: &mut GuestProcessSession,
        address: u64,
    ) {
        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut request, 0, u32::from(HIPC_CMIF_REQUEST));
        write_u32(&mut request, 4, 4);
        write_u32(&mut request, 16, CMIF_SFCI);
        write_u32(&mut request, 20, 0);
        write_u32(&mut request, 24, 0x1234);
        process.address_space_mut().unwrap()
            .write(address, &request).unwrap();
    }

    fn write_descriptor_free_request(process: &mut GuestProcessSession) {
        write_descriptor_free_request_at(process, TEST_IPC_BUFFER);
    }

    fn write_handle_transfer_request(
        process: &mut GuestProcessSession,
        handle: u32,
        move_handle: bool,
    ) {
        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut request, 0, u32::from(HIPC_CMIF_REQUEST));
        // A copy/move handle descriptor with one typed object handle.
        write_u32(&mut request, 4, 4 | (1 << 31));
        write_u32(&mut request, 8, if move_handle { 1 << 5 } else { 1 << 1 });
        write_u32(&mut request, 12, handle);
        write_u32(&mut request, 16, CMIF_SFCI);
        write_u32(&mut request, 20, 0);
        write_u32(&mut request, 24, 0x1234);
        write_u32(&mut request, 28, 0);
        process.address_space_mut().unwrap()
            .write(TEST_IPC_BUFFER, &request).unwrap();
    }

    fn write_server_pointer_buffer_descriptor(
        process: &mut GuestProcessSession,
        message_buffer_address: u64,
        pointer_buffer_address: u64,
        pointer_buffer_size: u32,
    ) {
        let mut command = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut command, 0, u32::from(HIPC_CMIF_RESPONSE));
        write_u32(&mut command, 4, 2 << 10);
        write_u32(&mut command, 8, pointer_buffer_address as u32);
        write_u32(
            &mut command,
            12,
            (pointer_buffer_size << 16) | (((pointer_buffer_address >> 32) as u32) & 0x7F),
        );
        process.address_space_mut().unwrap()
            .write(message_buffer_address, &command).unwrap();
    }

    fn write_pointer_send_receive_exchange_static_request(
        process: &mut GuestProcessSession,
        pointer_address: u64,
        send_address: u64,
        receive_address: u64,
        exchange_address: u64,
        receive_static_address: u64,
    ) {
        const POINTER_SIZE: usize = 19;
        let memory = process.address_space_mut().unwrap();
        memory.map(send_address, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.map(receive_address, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.map(exchange_address, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.map(pointer_address & !(PAGE_SIZE as u64 - 1), PAGE_SIZE,
            Permissions::READ_WRITE, None).unwrap();
        memory.map(receive_static_address, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.write(send_address, b"client-input-buffer").unwrap();
        memory.write(exchange_address, b"exchange-input").unwrap();
        memory.write(pointer_address, b"client-pointer-data").unwrap();

        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        // Pointer + Send + Receive + Exchange, with one single-entry ReceiveList.
        write_u32(
            &mut request,
            0,
            u32::from(HIPC_CMIF_REQUEST)
                | (1 << 16)
                | (1 << 20)
                | (1 << 24)
                | (1 << 28),
        );
        // Seven data words and ReceiveListCount=2 (one ReceiveListData entry).
        write_u32(&mut request, 4, 7 | (2 << 10));
        // Pointer0 descriptor: index=3, size=19, address split across words.
        write_u32(&mut request, 8, ((POINTER_SIZE as u32) << 16) | 3);
        write_u32(&mut request, 12, pointer_address as u32);
        // Map2 Send descriptor.
        write_u32(&mut request, 16, PAGE_SIZE as u32);
        write_u32(&mut request, 20, send_address as u32);
        write_u32(&mut request, 24, 0);
        // Map2 Receive descriptor.
        write_u32(&mut request, 28, PAGE_SIZE as u32);
        write_u32(&mut request, 32, receive_address as u32);
        write_u32(&mut request, 36, 0);
        // Map2 Exchange descriptor.
        write_u32(&mut request, 40, PAGE_SIZE as u32);
        write_u32(&mut request, 44, exchange_address as u32);
        write_u32(&mut request, 48, 0);
        // CMIF serialized data starts at byte 64; four words occupy 16 bytes.
        write_u32(&mut request, 64, CMIF_SFCI);
        write_u32(&mut request, 68, 0);
        write_u32(&mut request, 72, 0x1234);
        write_u32(&mut request, 76, 0);
        // ReceiveListData follows raw_end = descriptor_end(52) + raw_total(28).
        write_u32(&mut request, 80, receive_static_address as u32);
        write_u32(&mut request, 84, (PAGE_SIZE as u32) << 16);
        memory.write(TEST_IPC_BUFFER, &request).unwrap();
    }

    fn dispatch(
        runtime: &mut GuestIpcRuntime,
        process: &mut GuestProcessSession,
        svc: u32,
        context: &mut GuestSvcContext,
        sync: &mut GuestSyncRuntime,
    ) -> GuestSvcResult {
        runtime.dispatch_svc(
            process,
            context.thread_id,
            svc,
            context,
            sync,
            &mut GuestGpuMemoryMap::new(),
            &mut MaxwellCommandProcessorState::new(),
        ).unwrap()
    }

    struct CompletionNvDrvMemoryApi;

    impl NvDrvMemoryApi for CompletionNvDrvMemoryApi {
        fn is_uncached_guest_range(&self, _address: u64, _length: usize)
            -> Result<bool, NvDrvError> { Ok(true) }

        fn register_gpu_memory(
            &mut self, _memory_handle: u32, _address: u64, _length: u64,
            _access: crate::parallel_runtime_contracts::ResourceAccess,
        ) -> Result<crate::guest_gpu_memory_map::GuestGpuMemoryObjectIdentity, NvDrvError> {
            Err(NvDrvError::NotSupported)
        }

        fn unregister_gpu_memory(
            &mut self, _identity: crate::guest_gpu_memory_map::GuestGpuMemoryObjectIdentity,
        ) -> Result<(), NvDrvError> { Err(NvDrvError::NotSupported) }

        fn add_gpu_va_regions(&mut self, _regions: &[(u64, u32, u64)])
            -> Result<(), NvDrvError> { Ok(()) }

        fn reserve_gpu_va(&self, _pages: u64, _page_size: u32, _alignment: u64)
            -> Result<u64, NvDrvError> { Err(NvDrvError::NotSupported) }

        fn reserve_gpu_va_at(&self, _address: u64, _pages: u64, _page_size: u32)
            -> Result<u64, NvDrvError> { Err(NvDrvError::NotSupported) }

        fn gpu_va_reservation_contains(&self, _address: u64, _byte_len: u64, _page_size: u32)
            -> Result<bool, NvDrvError> { Err(NvDrvError::NotSupported) }

        fn free_gpu_va(&self, _address: u64, _pages: u64, _page_size: u32)
            -> Result<(), NvDrvError> { Err(NvDrvError::NotSupported) }

        fn free_gpu_va_batch(&mut self, _spaces: &[(u64, u64, u32)])
            -> Result<(), NvDrvError> { Err(NvDrvError::NotSupported) }

        fn remove_gpu_va_regions(&mut self, _regions: &[(u64, u32, u64)])
            -> Result<(), NvDrvError> { Err(NvDrvError::NotSupported) }

        fn map_gpu_buffer(
            &mut self, _identity: crate::guest_gpu_memory_map::GuestGpuMemoryObjectIdentity,
            _buffer_offset: u64, _mapping_size: u64, _gpu_va: u64,
        ) -> Result<(), NvDrvError> { Err(NvDrvError::NotSupported) }

        fn unmap_gpu_buffer(&mut self, _gpu_va: u64)
            -> Result<(), NvDrvError> { Err(NvDrvError::NotSupported) }

        fn read_guest_gpu_memory(&self, _gpu_va: u64, output: &mut [u8])
            -> Result<(), NvDrvError> {
            output.fill(0);
            Ok(())
        }

        fn process_maxwell_pushbuffer_segments(
            &mut self, _segments: &[&[u32]],
        ) -> Result<crate::maxwell_command_processor::MaxwellCommandProcessorReport, NvDrvError> {
            Ok(crate::maxwell_command_processor::MaxwellCommandProcessorReport::default())
        }
    }

    #[test]
    fn nvhost_ctrl_event_wait_timeout_copies_event_id_and_query_event_signals() {
        const PROCESS_ID: u64 = 0xA4F3;
        const INPUT_ADDRESS: u64 = 0x90_000;
        const OUTPUT_ADDRESS: u64 = 0x91_000;
        const SYNCPOINT_ID: u32 = 3;

        let mut process = process_with_ipc_thread(PROCESS_ID);
        process.address_space_mut().unwrap()
            .map(INPUT_ADDRESS, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        process.address_space_mut().unwrap()
            .map(OUTPUT_ADDRESS, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let ctrl_fd = runtime.nvdrv.open(NvDrvDevice::NvHostCtrl).unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut output_handle = None;

        let mut wait_input = [0u8; 16];
        write_u32(&mut wait_input, 0, SYNCPOINT_ID);
        write_u32(&mut wait_input, 4, 1);
        write_u32(&mut wait_input, 8, 50_000);
        write_u32(&mut wait_input, 12, 0);
        process.address_space_mut().unwrap().write(INPUT_ADDRESS, &wait_input).unwrap();

        let wait_command = crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_WAIT;
        let mut wait_payload = [0u8; 12];
        write_u32(&mut wait_payload, 0, ctrl_fd);
        write_u32(&mut wait_payload, 4, wait_command);
        write_u16(&mut wait_payload, 8, 16);
        let mut wait_request = cmif_request(1, &wait_payload);
        wait_request.pointer_count = 1;
        wait_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: INPUT_ADDRESS, size: 16,
        };
        wait_request.send_count = 1;
        wait_request.receive_count = 1;
        wait_request.receive_static_count = 1;
        wait_request.receive_static_mode = 3;
        wait_request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: OUTPUT_ADDRESS, size: 16,
        };

        runtime.dispatch_nvdrv_cmif(
            &mut process, &wait_request, 1, &wait_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(body_len, 4);
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Timeout as u32));

        let mut wait_reply = [0u8; 16];
        process.address_space().unwrap().read(OUTPUT_ADDRESS, &mut wait_reply).unwrap();
        let event_id = read_u32(&wait_reply, 12).unwrap();
        assert!(event_id < crate::nvhost_syncpoint::MAX_NVHOST_USER_EVENTS as u32);
        assert_eq!(runtime.nvdrv.ctrl_user_event_state(ctrl_fd, event_id), Some(false));

        // QueryEvent uses the exact event id returned in the timeout payload.
        let mut query_payload = [0u8; 8];
        write_u32(&mut query_payload, 0, ctrl_fd);
        write_u32(&mut query_payload, 4, event_id);
        let query_request = cmif_request(4, &query_payload);
        runtime.dispatch_nvdrv_cmif(
            &mut process, &query_request, 4, &query_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        let returned = output_handle.take().unwrap();
        assert!(returned.1);
        let event_handle = returned.0;
        assert!(!sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));

        // A non-zero EventWait ID must already belong to this control
        // descriptor. It cannot claim or overwrite another slot.
        write_u32(&mut wait_input, 12, event_id + 1);
        process.address_space_mut().unwrap().write(INPUT_ADDRESS, &wait_input).unwrap();
        runtime.dispatch_nvdrv_cmif(
            &mut process, &wait_request, 1, &wait_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::BadValue as u32));
        assert_eq!(runtime.nvdrv.ctrl_user_event_state(ctrl_fd, event_id), Some(false));
        assert_eq!(runtime.nvdrv.ctrl_user_event_state(ctrl_fd, event_id + 1), None);

        // The guest's syncpoint increment refreshes the same event endpoint
        // returned by QueryEvent, completing the timeout hand-off.
        process.address_space_mut().unwrap()
            .write(INPUT_ADDRESS, &SYNCPOINT_ID.to_le_bytes()).unwrap();
        let mut incr_payload = [0u8; 12];
        write_u32(&mut incr_payload, 0, ctrl_fd);
        write_u32(
            &mut incr_payload, 4,
            crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_SYNCPT_INCR,
        );
        write_u16(&mut incr_payload, 8, 0);
        let mut incr_request = cmif_request(1, &incr_payload);
        incr_request.pointer_count = 1;
        incr_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: INPUT_ADDRESS, size: 4,
        };
        incr_request.send_count = 1;
        incr_request.receive_count = 1;
        incr_request.receive_static_count = 1;
        incr_request.receive_static_mode = 3;
        runtime.dispatch_nvdrv_cmif(
            &mut process, &incr_request, 1, &incr_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        assert_eq!(runtime.nvdrv.syncpoint_read(SYNCPOINT_ID), Ok(1));
        assert!(sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));
    }

    #[test]
    fn nvdrv_service_commands_query_events_status_aruid_and_ioctl3() {
        const PROCESS_ID: u64 = 0xA4F1;
        const TEST_MEMORY: u64 = 0x90_000;
        let mut process = process_with_ipc_thread(PROCESS_ID);
        process.address_space_mut().unwrap()
            .map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        process.address_space_mut().unwrap()
            .map(TEST_MEMORY, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let transfer_handle = process.create_transfer_memory(
            0x40_000, PAGE_SIZE as u64, 3,
        ).unwrap();
        let transfer = process.transfer_memory_info(transfer_handle).unwrap();

        let mut runtime = GuestIpcRuntime::new();
        runtime.nvdrv.initialize(PROCESS_ID, transfer, PAGE_SIZE as u32).unwrap();
        let ctrl_fd = runtime.nvdrv.open(NvDrvDevice::NvHostCtrl).unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut output_handle = None;

        let mut query_payload = [0u8; 8];
        write_u32(&mut query_payload, 0, ctrl_fd);
        write_u32(&mut query_payload, 4, 1 << 28);
        let query = cmif_request(4, &query_payload);
        runtime.dispatch_nvdrv_cmif(
            &mut process, &query, 4, &query_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(body_len, 4);
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        let event_handle = output_handle.take().unwrap();
        assert!(event_handle.1);
        let event_handle = event_handle.0;
        assert!(matches!(
            process.handle_object(event_handle),
            Ok(GuestHandleObject::Event { .. }),
        ));
        assert!(!sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));

        let mut status_body = [0xA5u8; 24];
        let status_request = cmif_request(6, &[]);
        runtime.dispatch_nvdrv_cmif(
            &mut process, &status_request, 6, &[], &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut status_body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(body_len, 20);
        assert!(status_body[..16].iter().all(|byte| *byte == 0));
        assert_eq!(read_u32(&status_body, 16), Some(NvResultCode::Success as u32));

        let aruid_payload = PROCESS_ID.to_le_bytes();
        let aruid_request = cmif_request(7, &aruid_payload);
        runtime.dispatch_nvdrv_cmif(
            &mut process, &aruid_request, 7, &aruid_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        assert_eq!(runtime.nvdrv.aruid(), Some(PROCESS_ID));

        let mut pid_request = cmif_request(8, &aruid_payload);
        pid_request.has_pid = true;
        pid_request.process_id = Some(PROCESS_ID);
        runtime.dispatch_nvdrv_cmif(
            &mut process, &pid_request, 8, &aruid_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        pid_request.process_id = Some(PROCESS_ID + 1);
        runtime.dispatch_nvdrv_cmif(
            &mut process, &pid_request, 8, &aruid_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::InvalidState as u32));

        let finish_payload = 1u64.to_le_bytes();
        let finish_request = cmif_request(13, &finish_payload);
        runtime.dispatch_nvdrv_cmif(
            &mut process, &finish_request, 13, &finish_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert!(runtime.nvdrv.graphics_firmware_memory_margin_enabled());
        assert_eq!(body_len, 0);

        // Ioctl3 uses one input buffer and two output descriptors. This
        // syncpoint-increment ioctl has input only, so both outputs are empty.
        process.address_space_mut().unwrap()
            .write(TEST_MEMORY, &0u32.to_le_bytes()).unwrap();
        let ioctl3_command = crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_SYNCPT_INCR;
        let mut ioctl3_payload = [0u8; 8];
        write_u32(&mut ioctl3_payload, 0, ctrl_fd);
        write_u32(&mut ioctl3_payload, 4, ioctl3_command);
        let mut ioctl3_request = cmif_request(12, &ioctl3_payload);
        ioctl3_request.pointer_count = 1;
        ioctl3_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0,
            address: TEST_MEMORY,
            size: 4,
        };
        ioctl3_request.send_count = 1;
        ioctl3_request.receive_count = 2;
        ioctl3_request.receive_static_mode = 4;
        ioctl3_request.receive_static_count = 2;
        runtime.dispatch_nvdrv_cmif(
            &mut process, &ioctl3_request, 12, &ioctl3_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(body_len, 4);
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        assert!(sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));

        // Clearing the event after the CPU-side increment lets this regression
        // distinguish the later GPU-fence completion signal.
        assert_eq!(
            sync_runtime.clear_event(&process, event_handle),
            GuestSyncSvcResult::Success,
        );

        // Queue one bounded GPFIFO2 submission without executing a live GPU.
        // The completion callback below is the same one used after Vulkan's
        // vkWaitForFences success path.
        let nvmap_fd = runtime.nvdrv.open(NvDrvDevice::NvMap).unwrap();
        let as_fd = runtime.nvdrv.open(NvDrvDevice::NvHostAsGpu).unwrap();
        let gpu_fd = runtime.nvdrv.open(NvDrvDevice::NvHostGpu).unwrap();
        let mut completion_memory = CompletionNvDrvMemoryApi;

        let mut as_ex = [0u8; 40];
        write_u32(&mut as_ex, 0, crate::nvdrv::DEFAULT_BIG_PAGE_SIZE);
        write_u64(&mut as_ex, 16, 0x1000_0000);
        write_u64(&mut as_ex, 24, 0x3000_0000);
        write_u64(&mut as_ex, 32, 0x2000_0000);
        assert_eq!(
            runtime.nvdrv.ioctl(
                as_fd, crate::nvdrv::NVGPU_AS_IOCTL_ALLOC_AS_EX, &as_ex,
                &mut completion_memory,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(
            runtime.nvdrv.ioctl(
                gpu_fd, crate::nvdrv::NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD,
                &nvmap_fd.to_le_bytes(), &mut completion_memory,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(
            runtime.nvdrv.ioctl(
                as_fd, crate::nvdrv::NVGPU_AS_IOCTL_BIND_CHANNEL,
                &gpu_fd.to_le_bytes(), &mut completion_memory,
            ).result,
            NvResultCode::Success,
        );
        let mut allocate_gpfifo = [0u8; 8];
        write_u32(&mut allocate_gpfifo, 0, 1);
        assert_eq!(
            runtime.nvdrv.ioctl(
                gpu_fd, crate::nvdrv::NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO,
                &allocate_gpfifo, &mut completion_memory,
            ).result,
            NvResultCode::Success,
        );

        let mut submit_header = [0u8; 24];
        write_u32(&mut submit_header, 8, 1);
        write_u32(
            &mut submit_header, 12,
            crate::nvhost_syncpoint::NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET,
        );
        write_u32(&mut submit_header, 16, 0);
        let mut inline_entry = [0u8; 8];
        write_u32(&mut inline_entry, 0, 0x4000);
        write_u32(
            &mut inline_entry, 4,
            crate::nvdrv::NVGPU_GPFIFO_ENTRY_PUSHBUFFER
                | (1 << crate::nvdrv::NVGPU_GPFIFO_ENTRY_SIZE_SHIFT),
        );
        assert_eq!(
            runtime.nvdrv.ioctl2(
                gpu_fd, crate::nvdrv::NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2,
                &submit_header, &inline_entry, &mut completion_memory,
            ).result,
            NvResultCode::Success,
        );
        let submissions = runtime.nvdrv.take_pending_gpu_submission_ids();
        assert_eq!(submissions.len(), 1);

        let completed = runtime.nvdrv_complete_gpu_submission(
            &mut process, &mut sync_runtime, submissions[0],
        ).unwrap();
        assert_eq!(completed.len(), 1);
        assert_eq!(runtime.nvdrv.syncpoint_read(0), Ok(2));
        assert!(sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));
    }

    #[test]
    fn nvhost_ctrl_gpu_out_only_active_slot_ioctl_stages_empty_input_through_hipc() {
        const PROCESS_ID: u64 = 0xA4F5;
        const OUTPUT_ADDRESS: u64 = 0x97_000;

        let mut process = process_with_ipc_thread(PROCESS_ID);
        process.address_space_mut().unwrap()
            .map(OUTPUT_ADDRESS, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let fd = runtime.nvdrv.open(NvDrvDevice::NvHostCtrlGpu).unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut output_handle = None;

        // GET_ACTIVE_SLOT_MASK is _IOR: the in/out argp input is empty, while
        // its fixed 8-byte result is returned through the output descriptor.
        let command = crate::nvdrv::NVHOST_CTRL_GPU_GET_ACTIVE_SLOT_MASK;
        let mut payload = [0u8; 12];
        write_u32(&mut payload, 0, fd);
        write_u32(&mut payload, 4, command);
        write_u16(&mut payload, 8, 8);

        let mut request = cmif_request(1, &payload);
        request.pointer_count = 1;
        request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: 0, size: 0,
        };
        request.send_count = 1;
        request.send_buffers[0] = GuestIpcMappedBuffer { address: 0, size: 0 };
        request.receive_count = 1;
        request.receive_static_count = 1;
        request.receive_static_mode = 3;
        request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: OUTPUT_ADDRESS, size: 8,
        };

        runtime.dispatch_nvdrv_cmif(
            &mut process, &request, 1, &payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        let mut output = [0u8; 8];
        process.address_space().unwrap().read(OUTPUT_ADDRESS, &mut output).unwrap();
        assert_eq!(read_u32(&output, 0), Some(7));
        assert_eq!(read_u32(&output, 4), Some(1));

        // The channel GET_ERROR_INFO request is another out-only ioctl. Its
        // 128-byte zeroed NvError record must be staged without a guest input.
        let gpu_fd = runtime.nvdrv.open(NvDrvDevice::NvHostGpu).unwrap();
        let error_command = crate::nvdrv::NVGPU_IOCTL_CHANNEL_GET_ERROR_INFO;
        let mut error_payload = [0u8; 12];
        write_u32(&mut error_payload, 0, gpu_fd);
        write_u32(&mut error_payload, 4, error_command);
        write_u16(
            &mut error_payload, 8,
            crate::nvdrv::NVGPU_CHANNEL_ERROR_INFO_SIZE as u16,
        );
        let mut error_request = cmif_request(1, &error_payload);
        error_request.pointer_count = 1;
        error_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: 0, size: 0,
        };
        error_request.send_count = 1;
        error_request.send_buffers[0] = GuestIpcMappedBuffer { address: 0, size: 0 };
        error_request.receive_count = 1;
        error_request.receive_static_count = 1;
        error_request.receive_static_mode = 3;
        error_request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: OUTPUT_ADDRESS,
            size: crate::nvdrv::NVGPU_CHANNEL_ERROR_INFO_SIZE as u64,
        };
        runtime.dispatch_nvdrv_cmif(
            &mut process, &error_request, 1, &error_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        let mut error_output = [0xA5u8; crate::nvdrv::NVGPU_CHANNEL_ERROR_INFO_SIZE];
        process.address_space().unwrap()
            .read(OUTPUT_ADDRESS, &mut error_output).unwrap();
        assert!(error_output.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn nvhost_gpu_zero_argument_enable_disable_ioctls_cross_cmif() {
        const PROCESS_ID: u64 = 0xA4F7;
        let mut process = process_with_ipc_thread(PROCESS_ID);
        let mut runtime = GuestIpcRuntime::new();
        let gpu_fd = runtime.nvdrv.open(NvDrvDevice::NvHostGpu).unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut output_handle = None;

        for (command, expected_enabled) in [
            (crate::nvdrv::NVGPU_IOCTL_CHANNEL_DISABLE, false),
            (crate::nvdrv::NVGPU_IOCTL_CHANNEL_ENABLE, true),
        ] {
            let mut payload = [0u8; 12];
            write_u32(&mut payload, 0, gpu_fd);
            write_u32(&mut payload, 4, command);
            write_u16(&mut payload, 8, 0);

            let mut request = cmif_request(1, &payload);
            request.pointer_count = 1;
            request.pointer_buffers[0] = GuestIpcPointerBuffer::default();
            request.send_count = 1;
            request.send_buffers[0] = GuestIpcMappedBuffer::default();
            request.receive_count = 1;
            request.receive_static_count = 1;
            request.receive_static_mode = 3;
            request.receive_static_buffers[0] = GuestIpcReceiveStatic::default();

            runtime.dispatch_nvdrv_cmif(
                &mut process, &request, 1, &payload, &mut sync_runtime,
                &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
                &mut output_handle,
            ).unwrap();
            assert_eq!(body_len, 4);
            assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
            assert_eq!(
                runtime.nvdrv.nvhost_gpu_diagnostics(gpu_fd).unwrap().channel_enabled,
                expected_enabled,
            );
        }
    }

    #[test]
    fn nvhost_ctrl_gpu_query_event_exposes_error_and_secondary_events() {
        const PROCESS_ID: u64 = 0xA4F6;
        const INPUT_ADDRESS: u64 = 0x98_000;
        const OUTPUT_ADDRESS: u64 = 0x99_000;
        let mut process = process_with_ipc_thread(PROCESS_ID);
        process.address_space_mut().unwrap()
            .map(INPUT_ADDRESS, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        process.address_space_mut().unwrap()
            .map(OUTPUT_ADDRESS, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut runtime = GuestIpcRuntime::new();
        let ctrl_gpu_fd = runtime.nvdrv.open(NvDrvDevice::NvHostCtrlGpu).unwrap();
        let gpu_fd = runtime.nvdrv.open(NvDrvDevice::NvHostGpu).unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut output_handle = None;

        let mut event_handles = Vec::new();
        for event_id in [1u32, 2u32] {
            let mut payload = [0u8; 8];
            write_u32(&mut payload, 0, ctrl_gpu_fd);
            write_u32(&mut payload, 4, event_id);
            let request = cmif_request(4, &payload);
            runtime.dispatch_nvdrv_cmif(
                &mut process, &request, 4, &payload, &mut sync_runtime,
                &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
                &mut output_handle,
            ).unwrap();
            let returned = output_handle.take().unwrap();
            assert!(returned.1);
            let handle = returned.0;
            assert!(matches!(
                process.handle_object(handle),
                Ok(GuestHandleObject::Event { .. }),
            ));
            assert!(!sync_runtime.export_event_handle(&process, handle)
                .unwrap().signaled.load(Ordering::Acquire));
            event_handles.push(handle);
        }

        let mut memory_api = CompletionNvDrvMemoryApi;
        let mut notifier = [0u8; 24];
        write_u32(&mut notifier, 16, 1);
        assert_eq!(
            runtime.nvdrv.ioctl(
                gpu_fd,
                crate::nvdrv::NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER,
                &notifier,
                &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        // Event ID 3 is disabled first; a GPU error must not wake either
        // QueryEvent representation while notification delivery is disabled.
        let mut event_control = [0u8; 8];
        write_u32(&mut event_control, 0, 0);
        write_u32(&mut event_control, 4, 3);
        assert_eq!(
            runtime.nvdrv.ioctl(
                gpu_fd,
                crate::nvdrv::NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL,
                &event_control,
                &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        runtime.signal_nvdrv_gpu_error_events(
            &mut process, &mut sync_runtime, gpu_fd,
        );
        assert!(!sync_runtime.export_event_handle(&process, event_handles[0])
            .unwrap().signaled.load(Ordering::Acquire));
        assert!(!sync_runtime.export_event_handle(&process, event_handles[1])
            .unwrap().signaled.load(Ordering::Acquire));

        // Re-enabling event ID 3 allows the error notifier event to be
        // signaled, but does not wake the unrelated secondary event.
        write_u32(&mut event_control, 0, 1);
        assert_eq!(
            runtime.nvdrv.ioctl(
                gpu_fd,
                crate::nvdrv::NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL,
                &event_control,
                &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        runtime.signal_nvdrv_gpu_error_events(
            &mut process, &mut sync_runtime, gpu_fd,
        );
        assert!(sync_runtime.export_event_handle(&process, event_handles[0])
            .unwrap().signaled.load(Ordering::Acquire));
        assert!(!sync_runtime.export_event_handle(&process, event_handles[1])
            .unwrap().signaled.load(Ordering::Acquire));

        // EVENT_ID_CONTROL cmd=2 clears the signaled event through the
        // actual INvDrvServices::Ioctl CMIF/HIPC path.
        write_u32(&mut event_control, 0, 2);
        write_u32(&mut event_control, 4, 3);
        process.address_space_mut().unwrap()
            .write(INPUT_ADDRESS, &event_control).unwrap();
        let mut ioctl_payload = [0u8; 12];
        write_u32(&mut ioctl_payload, 0, gpu_fd);
        write_u32(
            &mut ioctl_payload, 4,
            crate::nvdrv::NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL,
        );
        write_u16(&mut ioctl_payload, 8, 0);
        let mut ioctl_request = cmif_request(1, &ioctl_payload);
        ioctl_request.pointer_count = 1;
        ioctl_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: INPUT_ADDRESS, size: 8,
        };
        ioctl_request.send_count = 1;
        ioctl_request.receive_count = 1;
        ioctl_request.receive_static_count = 1;
        ioctl_request.receive_static_mode = 3;
        // A write-only ioctl has no output transfer descriptor.
        ioctl_request.receive_static_buffers[0] = GuestIpcReceiveStatic::default();
        runtime.dispatch_nvdrv_cmif(
            &mut process, &ioctl_request, 1, &ioctl_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        assert!(!sync_runtime.export_event_handle(&process, event_handles[0])
            .unwrap().signaled.load(Ordering::Acquire));
    }

    #[test]
    fn nvhost_ctrl_gpu_characteristics_ioctl_stages_176_bytes_through_hipc() {
        const PROCESS_ID: u64 = 0xA4F3;
        const INPUT_ADDRESS: u64 = 0x92_000;
        const OUTPUT_ADDRESS: u64 = 0x93_000;
        const CHARACTERISTICS_SIZE: usize = 0xA0;
        const IOCTL_SIZE: usize = 16 + CHARACTERISTICS_SIZE;

        let mut process = process_with_ipc_thread(PROCESS_ID);
        process.address_space_mut().unwrap()
            .map(INPUT_ADDRESS, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        process.address_space_mut().unwrap()
            .map(OUTPUT_ADDRESS, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let fd = runtime.nvdrv.open(NvDrvDevice::NvHostCtrlGpu).unwrap();
        let mut input = vec![0u8; IOCTL_SIZE];
        write_u64(&mut input, 0, CHARACTERISTICS_SIZE as u64);
        write_u64(&mut input, 8, 1);
        process.address_space_mut().unwrap().write(INPUT_ADDRESS, &input).unwrap();

        let mut payload = [0u8; 12];
        write_u32(&mut payload, 0, fd);
        write_u32(
            &mut payload, 4,
            crate::nvdrv::NVHOST_CTRL_GPU_GET_CHARACTERISTICS,
        );
        write_u16(&mut payload, 8, IOCTL_SIZE as u16);
        let request = cmif_request(1, &payload);
        let mut request = request;
        request.pointer_count = 1;
        request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: INPUT_ADDRESS, size: IOCTL_SIZE as u64,
        };
        request.send_count = 1;
        request.receive_count = 1;
        request.receive_static_count = 1;
        request.receive_static_mode = 3;
        request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: OUTPUT_ADDRESS, size: IOCTL_SIZE as u64,
        };

        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut output_handle = None;
        runtime.dispatch_nvdrv_cmif(
            &mut process, &request, 1, &payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        let mut output = vec![0u8; IOCTL_SIZE];
        process.address_space().unwrap().read(OUTPUT_ADDRESS, &mut output).unwrap();
        assert_eq!(read_u64(&output, 0), Some(CHARACTERISTICS_SIZE as u64));
        assert_eq!(read_u32(&output, 16), Some(0x120));
        assert_eq!(read_u32(&output, 20), Some(0x0B));
        assert_eq!(read_u64(&output, 160), Some(0x6230326D67));
    }

    #[test]
    fn nvhost_ctrl_gpu_ioctl3_routes_characteristics_and_tpc_masks_inline_output() {
        const PROCESS_ID: u64 = 0xA4F4;
        const INPUT_ADDRESS: u64 = 0x94_000;
        const OUTPUT_ADDRESS: u64 = 0x95_000;
        const INLINE_ADDRESS: u64 = 0x96_000;
        const CHARACTERISTICS_SIZE: usize = 0xA0;
        const CHARACTERISTICS_ARGS_SIZE: usize = 16 + CHARACTERISTICS_SIZE;

        let mut process = process_with_ipc_thread(PROCESS_ID);
        for address in [INPUT_ADDRESS, OUTPUT_ADDRESS, INLINE_ADDRESS] {
            process.address_space_mut().unwrap()
                .map(address, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        }

        let mut runtime = GuestIpcRuntime::new();
        let fd = runtime.nvdrv.open(NvDrvDevice::NvHostCtrlGpu).unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut output_handle = None;

        // Ioctl3 GET_CHARACTERISTICS: 16-byte argument output plus 160-byte
        // inline characteristics output.
        let mut characteristics_args = [0u8; CHARACTERISTICS_ARGS_SIZE];
        write_u64(&mut characteristics_args, 0, CHARACTERISTICS_SIZE as u64);
        write_u64(&mut characteristics_args, 8, 1);
        process.address_space_mut().unwrap()
            .write(INPUT_ADDRESS, &characteristics_args).unwrap();

        let mut characteristics_payload = [0u8; 8];
        write_u32(&mut characteristics_payload, 0, fd);
        write_u32(
            &mut characteristics_payload, 4,
            crate::nvdrv::NVHOST_CTRL_GPU_GET_CHARACTERISTICS,
        );
        let mut characteristics_request = cmif_request(12, &characteristics_payload);
        characteristics_request.pointer_count = 1;
        characteristics_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: INPUT_ADDRESS, size: CHARACTERISTICS_ARGS_SIZE as u64,
        };
        characteristics_request.send_count = 1;
        characteristics_request.receive_count = 2;
        characteristics_request.receive_static_count = 2;
        characteristics_request.receive_static_mode = 4;
        characteristics_request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: OUTPUT_ADDRESS, size: CHARACTERISTICS_ARGS_SIZE as u64,
        };
        characteristics_request.receive_static_buffers[1] = GuestIpcReceiveStatic {
            address: INLINE_ADDRESS, size: CHARACTERISTICS_SIZE as u64,
        };
        runtime.dispatch_nvdrv_cmif(
            &mut process, &characteristics_request, 12, &characteristics_payload,
            &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            &mut body, &mut body_len, &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));

        let mut characteristics_output = [0u8; CHARACTERISTICS_ARGS_SIZE];
        process.address_space().unwrap()
            .read(OUTPUT_ADDRESS, &mut characteristics_output).unwrap();
        assert_eq!(read_u64(&characteristics_output, 0), Some(160));
        assert_eq!(read_u64(&characteristics_output, 8), Some(1));
        assert_eq!(read_u32(&characteristics_output, 16), Some(0x120));
        assert_eq!(read_u32(&characteristics_output, 20), Some(0x0B));
        let mut characteristics_inline = [0u8; CHARACTERISTICS_SIZE];
        process.address_space().unwrap()
            .read(INLINE_ADDRESS, &mut characteristics_inline).unwrap();
        assert_eq!(read_u32(&characteristics_inline, 0), Some(0x120));
        assert_eq!(read_u32(&characteristics_inline, 4), Some(0x0B));
        assert_eq!(read_u64(&characteristics_inline, 144), Some(0x6230326D67));

        // Ioctl3 GET_TPC_MASKS: the argument struct receives tcp_mask and
        // the second output buffer receives the first GPC's mask.
        let mut tpc_args = [0u8; 24];
        write_u32(&mut tpc_args, 0, 4);
        write_u64(&mut tpc_args, 8, 1);
        process.address_space_mut().unwrap().write(INPUT_ADDRESS, &tpc_args).unwrap();
        let mut tpc_payload = [0u8; 8];
        write_u32(&mut tpc_payload, 0, fd);
        write_u32(
            &mut tpc_payload, 4,
            crate::nvdrv::NVHOST_CTRL_GPU_GET_TPC_MASKS,
        );
        let mut tpc_request = cmif_request(12, &tpc_payload);
        tpc_request.pointer_count = 1;
        tpc_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: INPUT_ADDRESS, size: 24,
        };
        tpc_request.send_count = 1;
        tpc_request.receive_count = 2;
        tpc_request.receive_static_count = 2;
        tpc_request.receive_static_mode = 4;
        tpc_request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: OUTPUT_ADDRESS, size: 24,
        };
        tpc_request.receive_static_buffers[1] = GuestIpcReceiveStatic {
            address: INLINE_ADDRESS, size: 4,
        };
        runtime.dispatch_nvdrv_cmif(
            &mut process, &tpc_request, 12, &tpc_payload,
            &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            &mut body, &mut body_len, &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        let mut tpc_output = [0u8; 24];
        process.address_space().unwrap().read(OUTPUT_ADDRESS, &mut tpc_output).unwrap();
        assert_eq!(read_u32(&tpc_output, 16), Some(3));
        let mut tpc_inline = [0u8; 4];
        process.address_space().unwrap().read(INLINE_ADDRESS, &mut tpc_inline).unwrap();
        assert_eq!(read_u32(&tpc_inline, 0), Some(3));

        // The two outputs must not alias; reject the request before either
        // destination is written.
        tpc_request.receive_static_buffers[1].address = OUTPUT_ADDRESS + 8;
        assert_eq!(
            runtime.dispatch_nvdrv_cmif(
                &mut process, &tpc_request, 12, &tpc_payload,
                &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
                &mut body, &mut body_len, &mut output_handle,
            ),
            Err(HorizonIpcError::InvalidPointer),
        );
    }


    #[test]
    fn nvhost_ctrl_user_event_query_handle_tracks_signal_and_kill_ioctls() {
        const PROCESS_ID: u64 = 0xA4F2;
        const INPUT_ADDRESS: u64 = 0x90_000;
        const OUTPUT_ADDRESS: u64 = 0x91_000;
        const EVENT_ID: u32 = 9;

        let mut process = process_with_ipc_thread(PROCESS_ID);
        process.address_space_mut().unwrap()
            .map(INPUT_ADDRESS, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        process.address_space_mut().unwrap()
            .map(OUTPUT_ADDRESS, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let ctrl_fd = runtime.nvdrv.open(NvDrvDevice::NvHostCtrl).unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut output_handle = None;

        // Register the user event through the real CMIF Ioctl path.
        process.address_space_mut().unwrap()
            .write(INPUT_ADDRESS, &EVENT_ID.to_le_bytes()).unwrap();
        let mut register_payload = [0u8; 12];
        write_u32(&mut register_payload, 0, ctrl_fd);
        write_u32(
            &mut register_payload, 4,
            crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_REGISTER,
        );
        write_u16(&mut register_payload, 8, 4);
        let mut register_request = cmif_request(1, &register_payload);
        register_request.pointer_count = 1;
        register_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: INPUT_ADDRESS, size: 4,
        };
        register_request.send_count = 1;
        register_request.receive_count = 1;
        register_request.receive_static_count = 1;
        register_request.receive_static_mode = 3;
        register_request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: OUTPUT_ADDRESS, size: 4,
        };
        runtime.dispatch_nvdrv_cmif(
            &mut process, &register_request, 1, &register_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        assert_eq!(runtime.nvdrv.ctrl_user_event_state(ctrl_fd, EVENT_ID), Some(false));

        // QueryEvent returns a receiver-local kernel event representing that
        // exact registered user-event slot.
        let mut query_payload = [0u8; 8];
        write_u32(&mut query_payload, 0, ctrl_fd);
        write_u32(&mut query_payload, 4, 0x1000_0000 | EVENT_ID);
        let query_request = cmif_request(4, &query_payload);
        runtime.dispatch_nvdrv_cmif(
            &mut process, &query_request, 4, &query_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        let returned = output_handle.take().unwrap();
        assert!(returned.1);
        let event_handle = returned.0;
        assert!(!sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));

        // EVENT_SIGNAL must update both the NvDrv slot and the QueryEvent
        // kernel handle, through the same CMIF Ioctl path used by guest code.
        let mut signal_payload = register_payload;
        write_u32(
            &mut signal_payload, 4,
            crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_SIGNAL,
        );
        let signal_request = register_request;
        runtime.dispatch_nvdrv_cmif(
            &mut process, &signal_request, 1, &signal_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        assert!(sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));

        // EVENT_WAIT_ASYNC re-arms this registered slot for a specific
        // syncpoint threshold. It must clear the old signal and only signal
        // the QueryEvent kernel handle when the threshold really completes.
        assert_eq!(
            sync_runtime.clear_event(&process, event_handle),
            GuestSyncSvcResult::Success,
        );
        let mut wait_bytes = [0u8; 16];
        write_u32(&mut wait_bytes, 0, 2);
        write_u32(&mut wait_bytes, 4, 1);
        write_u32(&mut wait_bytes, 8, u32::MAX);
        write_u32(&mut wait_bytes, 12, EVENT_ID);
        process.address_space_mut().unwrap().write(INPUT_ADDRESS, &wait_bytes).unwrap();

        let mut wait_payload = [0u8; 12];
        write_u32(&mut wait_payload, 0, ctrl_fd);
        write_u32(
            &mut wait_payload, 4,
            crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC,
        );
        write_u16(&mut wait_payload, 8, 16);
        let mut wait_request = cmif_request(1, &wait_payload);
        wait_request.pointer_count = 1;
        wait_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: INPUT_ADDRESS, size: 16,
        };
        wait_request.send_count = 1;
        wait_request.receive_count = 1;
        wait_request.receive_static_count = 1;
        wait_request.receive_static_mode = 3;
        wait_request.receive_static_buffers[0] = GuestIpcReceiveStatic {
            address: OUTPUT_ADDRESS, size: 16,
        };
        runtime.dispatch_nvdrv_cmif(
            &mut process, &wait_request, 1, &wait_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        assert_eq!(runtime.nvdrv.ctrl_user_event_state(ctrl_fd, EVENT_ID), Some(false));
        assert!(!sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));

        runtime.nvdrv.reserve_syncpoint_increment_for_test(2, 0xABCD).unwrap();
        let retired = runtime.nvdrv_complete_gpu_submission(
            &mut process, &mut sync_runtime, 0xABCD,
        ).unwrap();
        assert_eq!(retired, vec![crate::nvhost_syncpoint::NvHostFence {
            id: 2, value: 1,
        }]);
        assert_eq!(runtime.nvdrv.ctrl_user_event_state(ctrl_fd, EVENT_ID), Some(true));
        assert!(sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));

        // EVENT_KILL removes the slot and resets any QueryEvent alias that
        // was created for it.
        let mut kill_payload = [0u8; 12];
        write_u32(&mut kill_payload, 0, ctrl_fd);
        write_u32(
            &mut kill_payload, 4,
            crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_EVENT_KILL,
        );
        write_u16(&mut kill_payload, 8, 0);
        process.address_space_mut().unwrap()
            .write(INPUT_ADDRESS, &(1u64 << EVENT_ID).to_le_bytes()).unwrap();
        let mut kill_request = cmif_request(1, &kill_payload);
        kill_request.pointer_count = 1;
        kill_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0, address: INPUT_ADDRESS, size: 8,
        };
        kill_request.send_count = 1;
        kill_request.receive_count = 1;
        kill_request.receive_static_count = 1;
        kill_request.receive_static_mode = 3;
        runtime.dispatch_nvdrv_cmif(
            &mut process, &kill_request, 1, &kill_payload, &mut sync_runtime,
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
            &mut output_handle,
        ).unwrap();
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        assert_eq!(runtime.nvdrv.ctrl_user_event_state(ctrl_fd, EVENT_ID), None);
        assert!(!sync_runtime.export_event_handle(&process, event_handle)
            .unwrap().signaled.load(Ordering::Acquire));
    }

    #[test]
    fn server_c_descriptor_pointer_buffer_is_decoded_and_bounded() {
        const ADDRESS: u64 = 0x90_000;
        const SIZE: usize = 0x80;
        let mut command = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut command, 0, u32::from(HIPC_CMIF_RESPONSE));
        write_u32(&mut command, 4, 2 << 10);
        write_u32(&mut command, 8, ADDRESS as u32);
        write_u32(
            &mut command,
            12,
            ((SIZE as u32) << 16) | (((ADDRESS >> 32) as u32) & 0x7F),
        );
        assert_eq!(
            decode_server_pointer_buffer(TEST_IPC_BUFFER, &command),
            Ok(Some((ADDRESS, SIZE))),
        );

        let mut misaligned = command;
        write_u32(&mut misaligned, 8, ADDRESS as u32 + 1);
        assert_eq!(
            decode_server_pointer_buffer(TEST_IPC_BUFFER, &misaligned),
            Err(GuestSyncSvcResult::InvalidPointer),
        );

        let oversized = POINTER_BUFFER_SIZE as usize + 1;
        let mut too_large = command;
        write_u32(&mut too_large, 12,
            ((oversized as u32) << 16) | (((ADDRESS >> 32) as u32) & 0x7F));
        assert_eq!(
            decode_server_pointer_buffer(TEST_IPC_BUFFER, &too_large),
            Err(GuestSyncSvcResult::InvalidPointer),
        );

        let mut absent = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut absent, 0, u32::from(HIPC_CMIF_RESPONSE));
        assert_eq!(decode_server_pointer_buffer(TEST_IPC_BUFFER, &absent), Ok(None));
    }

    #[test]
    fn no_reply_buffer_validation_preserves_server_receive_list_without_pointer_data() {
        let mut process = process_with_ipc_thread(0xA4F0);
        process.address_space_mut().unwrap()
            .map(0x90_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut command = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut command, 0, u32::from(HIPC_CMIF_RESPONSE));
        write_u32(&mut command, 4, 2 << 10);
        write_u32(&mut command, 8, 0x90_000);
        write_u32(&mut command, 12, (0x100 << 16));
        process.address_space_mut().unwrap().write(TEST_IPC_BUFFER, &command).unwrap();
        assert_eq!(validate_no_reply_buffer(&process, TEST_IPC_BUFFER), Ok(()));
        assert_eq!(
            read_server_pointer_buffer(&process, TEST_IPC_BUFFER)
                .unwrap()
                .map(|region| (region.address, region.size)),
            Some((0x90_000, 0x100)),
        );

        write_u32(&mut command, 0, u32::from(HIPC_CMIF_REQUEST));
        process.address_space_mut().unwrap().write(TEST_IPC_BUFFER, &command).unwrap();
        assert_eq!(
            validate_no_reply_buffer(&process, TEST_IPC_BUFFER),
            Err(GuestSyncSvcResult::InvalidState),
        );
    }

    #[test]
    fn send_sync_request_with_user_buffer_blocks_and_returns_reply_in_custom_buffer() {
        const CLIENT_USER_BUFFER: u64 = 0xA000;
        let mut owner_process = process_with_ipc_thread(0xA401);
        let mut client_process = process_with_ipc_thread(0xA402);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let mut owner_sync = GuestSyncRuntime::new();
        let mut client_sync = GuestSyncRuntime::new();

        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_sm_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        let service_name = *b"sendbuf2";
        let port_handle = owner_runtime.register_sm_service(
            &mut owner_process,
            owner_sm_index,
            service_name,
            1,
            false,
        ).unwrap();

        let (_, client_sm_handle) = client_runtime.insert_session(
            &mut client_process, IpcServiceKind::Sm,
        ).unwrap();
        let client_sm_index = client_runtime.session_index_for_handle(
            &client_process, client_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);
        let (get_result, client_handle) = client_runtime.get_sm_service_handle(
            &mut client_process, client_sm_index, service_name,
        );
        assert_eq!(get_result, RESULT_SUCCESS);
        let client_handle = client_handle.unwrap();

        // A numerically valid Event handle that is not owned by this sync
        // runtime has no transferable endpoint metadata and must be rejected.
        let copy_handle = client_process.insert_event_handle(0xA4_0101).unwrap();
        let move_handle = client_process.insert_event_handle(0xA4_0102).unwrap();
        let client_session_index = client_runtime.session_index_for_handle(
            &client_process,
            client_handle,
        ).unwrap();
        let connection_id = client_runtime.sessions[client_session_index].unwrap()
            .registered_service_connection_id.unwrap();
        for (handle, move_descriptor) in [(copy_handle, false), (move_handle, true)] {
            write_handle_transfer_request(&mut client_process, handle, move_descriptor);
            let mut unsupported_send = svc_context(
                1,
                [u64::from(client_handle), 0, 0, 0, 0, 0, 0, 0],
            );
            let rejected = dispatch(
                &mut client_runtime,
                &mut client_process,
                SVC_SEND_SYNC_REQUEST,
                &mut unsupported_send,
                &mut client_sync,
            );
            assert_eq!(rejected.disposition, GuestSvcDisposition::Handled);
            assert_eq!(unsupported_send.x[0], GuestSyncSvcResult::InvalidState as u32 as u64);
            assert_eq!(
                client_process.handle_object(handle),
                Ok(GuestHandleObject::Event {
                    object_id: if move_descriptor { 0xA4_0102 } else { 0xA4_0101 },
                }),
                "unregistered event endpoints must not be consumed or aliased",
            );
            let registry = sm_service_registry_lock();
            assert!(!registry.messages.iter().flatten()
                .any(|message| message.connection_id == connection_id));
            assert!(registry.connections.iter().flatten()
                .find(|connection| connection.connection_id == connection_id)
                .is_some_and(|connection| connection.pending_request_sequence.is_none()));
        }

        let mut accept = svc_context(
            1,
            [TEST_ACCEPT_OUTPUT, u64::from(port_handle), 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_ACCEPT_SESSION,
                &mut accept,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Handled,
        );
        let mut server_handle_bytes = [0u8; 4];
        owner_process.address_space().unwrap()
            .read(TEST_ACCEPT_OUTPUT, &mut server_handle_bytes).unwrap();
        let server_handle = u32::from_le_bytes(server_handle_bytes);
        owner_process.address_space_mut().unwrap().write(
            TEST_HANDLES_ARRAY,
            &server_handle.to_le_bytes(),
        ).unwrap();

        // The server waits on its accepted session using the ordinary TLS buffer.
        let mut server_wait = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, 0, u64::MAX, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_REPLY_AND_RECEIVE,
                &mut server_wait,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Blocked,
        );
        block_thread(&mut owner_process);

        client_process.address_space_mut().unwrap().map(
            CLIENT_USER_BUFFER,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            None,
        ).unwrap();
        write_descriptor_free_request_at(&mut client_process, CLIENT_USER_BUFFER);
        // SVC 0x22: X0=user buffer, X1=size, W2=session handle.
        let mut send = svc_context(
            1,
            [CLIENT_USER_BUFFER, PAGE_SIZE as u64, u64::from(client_handle), 0, 0, 0, 0, 0],
        );
        let send_result = dispatch(
            &mut client_runtime,
            &mut client_process,
            SVC_SEND_SYNC_REQUEST_WITH_USER_BUFFER,
            &mut send,
            &mut client_sync,
        );
        assert_eq!(
            send_result.disposition,
            GuestSvcDisposition::Blocked,
            "SendSyncRequestWithUserBuffer returned {:#x}",
            send.x[0],
        );
        block_thread(&mut client_process);

        let request_wakeup = owner_runtime.peek_ipc_completion(&mut owner_process).unwrap();
        assert_eq!(request_wakeup.result, GuestSyncSvcResult::Success as u32);
        assert_eq!(request_wakeup.handle_index, Some(0));
        assert!(owner_runtime.acknowledge_ipc_completion(request_wakeup.sequence));
        resume_thread(
            &mut owner_process,
            request_wakeup.result,
            request_wakeup.handle_index,
        );

        let mut received_request = [0u8; HIPC_MESSAGE_SIZE];
        owner_process.address_space().unwrap()
            .read(TEST_IPC_BUFFER, &mut received_request).unwrap();
        let parsed = parse_hipc_request(TEST_IPC_BUFFER, &received_request).unwrap();
        assert_eq!(parsed.message_type, HIPC_CMIF_REQUEST);
        assert_eq!(read_u32(&parsed.raw, 0), Some(CMIF_SFCI));

        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut response, 0, u32::from(HIPC_CMIF_RESPONSE));
        write_u32(&mut response, 4, 2 << 10);
        owner_process.address_space_mut().unwrap()
            .write(TEST_IPC_BUFFER, &response).unwrap();

        let mut reply_and_wait = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, u64::from(server_handle), u64::MAX, 0, 0, 0],
        );
        let reply_result = dispatch(
            &mut owner_runtime,
            &mut owner_process,
            SVC_REPLY_AND_RECEIVE,
            &mut reply_and_wait,
            &mut owner_sync,
        );
        assert_eq!(
            reply_result.disposition,
            GuestSvcDisposition::Blocked,
            "server ReplyAndReceive returned {:#x}",
            reply_and_wait.x[0],
        );
        block_thread(&mut owner_process);

        let client_wakeup = client_runtime.peek_ipc_completion(&mut client_process).unwrap();
        assert_eq!(client_wakeup.result, GuestSyncSvcResult::Success as u32);
        let mut response_from_custom_buffer = [0u8; HIPC_MESSAGE_SIZE];
        client_process.address_space().unwrap().read(
            CLIENT_USER_BUFFER,
            &mut response_from_custom_buffer,
        ).unwrap();
        assert_eq!(
            read_u32(&response_from_custom_buffer, 0).unwrap() & 0xFFFF,
            u32::from(HIPC_CMIF_RESPONSE),
        );
        assert!(client_runtime.acknowledge_ipc_completion(client_wakeup.sequence));
        {
            let registry = sm_service_registry_lock();
            assert!(
                !registry.messages.iter().flatten()
                    .any(|message| message.connection_id == connection_id),
                "this test's completed IPC connection must release its message",
            );
        }

        owner_runtime.release_process_services(&mut owner_process);
        client_runtime.release_process_services(&mut client_process);
    }

    #[test]
    fn rollback_imported_ipc_handles_reclaims_service_port_and_sync_aliases() {
        let mut process = process_with_ipc_thread(0xA410);
        let mut sync_runtime = GuestSyncRuntime::new();
        let (write_handle, read_handle) = sync_runtime
            .create_event_pair(&mut process, false)
            .unwrap();
        let service_port_handle = process
            .insert_service_port_handle(0xA41001)
            .unwrap();

        let imported = [service_port_handle, write_handle, read_handle];
        let mut ipc_runtime = GuestIpcRuntime::new();
        rollback_imported_ipc_handles(
            &mut ipc_runtime, &mut process, Some(&mut sync_runtime), &imported,
        );

        for handle in imported {
            assert!(
                process.handle_object(handle).is_err(),
                "rollback must remove receiver-local handle {handle:#x}",
            );
        }
        assert_eq!(
            sync_runtime.is_signaled(&process, read_handle),
            Err(GuestSyncSvcResult::InvalidHandle),
        );
    }

    #[test]
    fn registered_ipc_copies_and_moves_event_handles_across_processes() {
        let mut owner_process = process_with_ipc_thread(0xA411);
        let mut client_process = process_with_ipc_thread(0xA412);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let mut owner_sync = GuestSyncRuntime::new();
        let mut client_sync = GuestSyncRuntime::new();
        let mut wait_target = process_with_ipc_thread(0xA413);
        let mut wait_target_sync = GuestSyncRuntime::new();

        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_sm_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        let service_name = *b"evtxfer1";
        let port_handle = owner_runtime.register_sm_service(
            &mut owner_process,
            owner_sm_index,
            service_name,
            1,
            false,
        ).unwrap();

        let (_, client_sm_handle) = client_runtime.insert_session(
            &mut client_process, IpcServiceKind::Sm,
        ).unwrap();
        let client_sm_index = client_runtime.session_index_for_handle(
            &client_process, client_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);
        let (get_result, client_handle) = client_runtime.get_sm_service_handle(
            &mut client_process, client_sm_index, service_name,
        );
        assert_eq!(get_result, RESULT_SUCCESS);
        let client_handle = client_handle.unwrap();
        let client_session_index = client_runtime.session_index_for_handle(
            &client_process, client_handle,
        ).unwrap();
        let connection_id = client_runtime.sessions[client_session_index].unwrap()
            .registered_service_connection_id.unwrap();

        let mut accept = svc_context(
            1,
            [TEST_ACCEPT_OUTPUT, u64::from(port_handle), 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_ACCEPT_SESSION,
                &mut accept,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Handled,
        );
        let mut server_handle_bytes = [0u8; 4];
        owner_process.address_space().unwrap()
            .read(TEST_ACCEPT_OUTPUT, &mut server_handle_bytes).unwrap();
        let server_handle = u32::from_le_bytes(server_handle_bytes);
        owner_process.address_space_mut().unwrap().write(
            TEST_HANDLES_ARRAY,
            &server_handle.to_le_bytes(),
        ).unwrap();

        // Copy the readable endpoint and move the writable endpoint in one
        // HIPC message. Both receiver-local handles must share the original
        // event signal while retaining their distinct access rights.
        let (client_write_handle, client_read_handle) =
            client_sync.create_event_pair(&mut client_process, false).unwrap();
        let client_write_object = client_process.handle_object(client_write_handle).unwrap();
        let client_read_object = client_process.handle_object(client_read_handle).unwrap();
        let client_process_wait_handle = client_sync
            .register_process_wait_handle(&mut client_process, &wait_target)
            .unwrap();
        let client_process_wait_object = client_process
            .handle_object(client_process_wait_handle).unwrap();
        let (target_write_handle, target_read_handle) =
            wait_target_sync.create_event_pair(&mut wait_target, false).unwrap();
        let target_thread_handle = wait_target.register_thread_handle(1).unwrap();
        let thread_wait_transfer = wait_target_sync.export_thread_wait_handle(
            &wait_target, target_thread_handle,
        ).unwrap();
        let thread_wait_identity = (
            thread_wait_transfer.process_id,
            thread_wait_transfer.process_generation,
            thread_wait_transfer.thread_id,
            thread_wait_transfer.thread_incarnation,
        );
        let client_thread_wait_handle = client_sync.import_thread_wait_handles(
            &mut client_process,
            std::slice::from_ref(&thread_wait_transfer),
        ).unwrap()[0];
        let client_thread_wait_object = client_process
            .handle_object(client_thread_wait_handle).unwrap();
        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut request, 0, u32::from(HIPC_CMIF_REQUEST));
        // Six raw words include the CMIF alignment gap and 16-byte payload.
        // Copy an event endpoint, process wait object and remote thread wait
        // object; move the writable event endpoint.
        write_u32(&mut request, 4, 6 | (1 << 31));
        write_u32(&mut request, 8, (3 << 1) | (1 << 5));
        write_u32(&mut request, 12, client_read_handle);
        write_u32(&mut request, 16, client_process_wait_handle);
        write_u32(&mut request, 20, client_thread_wait_handle);
        write_u32(&mut request, 24, client_write_handle);
        write_u32(&mut request, 32, CMIF_SFCI);
        write_u32(&mut request, 36, 0);
        write_u32(&mut request, 40, 0x1234);
        write_u32(&mut request, 44, 0);
        client_process.address_space_mut().unwrap()
            .write(TEST_IPC_BUFFER, &request).unwrap();

        let mut send = svc_context(
            1,
            [u64::from(client_handle), 0, 0, 0, 0, 0, 0, 0],
        );
        let send_result = dispatch(
            &mut client_runtime,
            &mut client_process,
            SVC_SEND_SYNC_REQUEST,
            &mut send,
            &mut client_sync,
        );
        assert_eq!(send_result.disposition, GuestSvcDisposition::Blocked);
        block_thread(&mut client_process);
        assert!(
            client_process.handle_object(client_write_handle).is_err(),
            "a move descriptor consumes the sender's writable handle",
        );
        assert_eq!(
            client_process.handle_object(client_read_handle),
            Ok(client_read_object),
            "a copy descriptor retains the sender's readable handle",
        );

        // ReplyAndReceive observes the already-queued request and imports both
        // endpoints into the server's independent handle table.
        let mut receive = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, 0, u64::MAX, 0, 0, 0],
        );
        let receive_result = dispatch(
            &mut owner_runtime,
            &mut owner_process,
            SVC_REPLY_AND_RECEIVE,
            &mut receive,
            &mut owner_sync,
        );
        assert_eq!(receive_result.disposition, GuestSvcDisposition::Handled);
        assert_eq!(receive.x[0], GuestSyncSvcResult::Success as u32 as u64);
        assert_eq!(receive.x[1], 0);

        let mut received_request = [0u8; HIPC_MESSAGE_SIZE];
        owner_process.address_space().unwrap()
            .read(TEST_IPC_BUFFER, &mut received_request).unwrap();
        let parsed = parse_hipc_request(TEST_IPC_BUFFER, &received_request).unwrap();
        assert_eq!(parsed.copy_count, 3);
        assert_eq!(parsed.move_count, 1);
        let server_read_handle = parsed.copy_handles[0];
        let server_process_wait_handle = parsed.copy_handles[1];
        let server_thread_wait_handle = parsed.copy_handles[2];
        let server_write_handle = parsed.move_handles[0];
        assert_eq!(
            owner_process.handle_object(server_read_handle),
            Ok(client_read_object),
        );
        assert_eq!(
            owner_process.handle_object(server_write_handle),
            Ok(client_write_object),
        );
        assert_eq!(
            owner_process.handle_object(server_process_wait_handle),
            Ok(client_process_wait_object),
        );
        assert_eq!(
            owner_process.handle_object(server_thread_wait_handle),
            Ok(client_thread_wait_object),
        );
        assert_eq!(owner_sync.is_signaled(&owner_process, server_process_wait_handle), Ok(false));
        assert_eq!(client_sync.is_signaled(&client_process, client_process_wait_handle), Ok(false));
        assert_eq!(owner_sync.is_signaled(&owner_process, server_thread_wait_handle), Ok(false));
        assert_eq!(client_sync.is_signaled(&client_process, client_thread_wait_handle), Ok(false));

        // The source and imported process handles share the same waitable
        // kernel-object state even though each process has an independent
        // GuestSyncRuntime and handle table.
        wait_target.start_thread(1).unwrap();
        assert!(owner_sync.notify_process_started(&owner_process, &wait_target));
        assert!(client_sync.notify_process_started(&client_process, &wait_target));
        assert_eq!(owner_sync.is_signaled(&owner_process, server_process_wait_handle), Ok(true));
        assert_eq!(client_sync.is_signaled(&client_process, client_process_wait_handle), Ok(true));
        assert_eq!(
            owner_sync.reset_signal(&owner_process, server_process_wait_handle),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(client_sync.is_signaled(&client_process, client_process_wait_handle), Ok(false));

        // The host termination API accepts only quiescent threads.
        wait_target.block_thread(1).unwrap();
        wait_target.terminate_thread(1).unwrap();
        wait_target_sync.notify_thread_terminal(&wait_target, 1);
        assert!(owner_sync.notify_thread_wait_terminal_identity(
            &owner_process, thread_wait_identity,
        ));
        assert!(client_sync.notify_thread_wait_terminal_identity(
            &client_process, thread_wait_identity,
        ));
        assert_eq!(owner_sync.is_signaled(&owner_process, server_thread_wait_handle), Ok(true));
        assert_eq!(client_sync.is_signaled(&client_process, client_thread_wait_handle), Ok(true));

        assert_eq!(
            owner_sync.signal_event(&owner_process, server_write_handle),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(
            client_sync.is_signaled(&client_process, client_read_handle),
            Ok(true),
            "signals must be shared across process-local synchronization runtimes",
        );

        // Complete the client request without transferring any reply handles.
        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut response, 0, u32::from(HIPC_CMIF_RESPONSE));
        write_u32(&mut response, 4, 2 << 10);
        owner_process.address_space_mut().unwrap()
            .write(TEST_IPC_BUFFER, &response).unwrap();
        let mut reply_and_wait = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, u64::from(server_handle), u64::MAX, 0, 0, 0],
        );
        let reply_result = dispatch(
            &mut owner_runtime,
            &mut owner_process,
            SVC_REPLY_AND_RECEIVE,
            &mut reply_and_wait,
            &mut owner_sync,
        );
        assert_eq!(
            reply_result.disposition,
            GuestSvcDisposition::Blocked,
            "ReplyAndReceive returned disposition {:?}, result {:#x}",
            reply_result.disposition,
            reply_and_wait.x[0],
        );
        block_thread(&mut owner_process);

        let client_wakeup = client_runtime.peek_ipc_completion(&mut client_process).unwrap();
        assert_eq!(client_wakeup.result, GuestSyncSvcResult::Success as u32);
        assert!(client_runtime.acknowledge_ipc_completion(client_wakeup.sequence));
        {
            let registry = sm_service_registry_lock();
            assert!(
                !registry.messages.iter().flatten()
                    .any(|message| message.connection_id == connection_id),
                "the transferred-handle request must be reclaimed with its reply",
            );
        }

        assert_eq!(
            owner_sync.close_handle(&mut owner_process, server_thread_wait_handle),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(
            client_sync.close_handle(&mut client_process, client_thread_wait_handle),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(
            wait_target_sync.close_handle(&mut wait_target, target_thread_handle),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(
            wait_target_sync.close_handle(&mut wait_target, target_read_handle),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(
            wait_target_sync.close_handle(&mut wait_target, target_write_handle),
            GuestSyncSvcResult::Success,
        );
        owner_runtime.release_process_services(&mut owner_process);
        client_runtime.release_process_services(&mut client_process);
    }

    #[test]
    fn registered_ipc_copies_and_moves_event_handles_in_replies() {
        let mut owner_process = process_with_ipc_thread(0xA421);
        let mut client_process = process_with_ipc_thread(0xA422);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let mut owner_sync = GuestSyncRuntime::new();
        let mut client_sync = GuestSyncRuntime::new();

        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_sm_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        let service_name = *b"evtreply";
        let port_handle = owner_runtime.register_sm_service(
            &mut owner_process,
            owner_sm_index,
            service_name,
            1,
            false,
        ).unwrap();

        let (_, client_sm_handle) = client_runtime.insert_session(
            &mut client_process, IpcServiceKind::Sm,
        ).unwrap();
        let client_sm_index = client_runtime.session_index_for_handle(
            &client_process, client_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);
        let (get_result, client_handle) = client_runtime.get_sm_service_handle(
            &mut client_process, client_sm_index, service_name,
        );
        assert_eq!(get_result, RESULT_SUCCESS);
        let client_handle = client_handle.unwrap();
        let client_session_index = client_runtime.session_index_for_handle(
            &client_process, client_handle,
        ).unwrap();
        let connection_id = client_runtime.sessions[client_session_index].unwrap()
            .registered_service_connection_id.unwrap();

        let mut accept = svc_context(
            1,
            [TEST_ACCEPT_OUTPUT, u64::from(port_handle), 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_ACCEPT_SESSION,
                &mut accept,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Handled,
        );
        let mut server_handle_bytes = [0u8; 4];
        owner_process.address_space().unwrap()
            .read(TEST_ACCEPT_OUTPUT, &mut server_handle_bytes).unwrap();
        let server_handle = u32::from_le_bytes(server_handle_bytes);
        owner_process.address_space_mut().unwrap().write(
            TEST_HANDLES_ARRAY,
            &server_handle.to_le_bytes(),
        ).unwrap();

        write_descriptor_free_request(&mut client_process);
        let mut send = svc_context(
            1,
            [u64::from(client_handle), 0, 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut client_runtime,
                &mut client_process,
                SVC_SEND_SYNC_REQUEST,
                &mut send,
                &mut client_sync,
            ).disposition,
            GuestSvcDisposition::Blocked,
        );
        block_thread(&mut client_process);

        let mut receive = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, 0, u64::MAX, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_REPLY_AND_RECEIVE,
                &mut receive,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Handled,
        );
        assert_eq!(receive.x[0], GuestSyncSvcResult::Success as u32 as u64);

        let (server_write_handle, server_read_handle) =
            owner_sync.create_event_pair(&mut owner_process, false).unwrap();
        let server_write_object = owner_process.handle_object(server_write_handle).unwrap();
        let server_read_object = owner_process.handle_object(server_read_handle).unwrap();
        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut response, 0, u32::from(HIPC_CMIF_RESPONSE));
        // Copy the readable endpoint and move the writable endpoint.
        // The 12-byte CMIF alignment gap follows the 20-byte handle block.
        write_u32(&mut response, 4, 7 | (2 << 10) | (1 << 31));
        write_u32(&mut response, 8, (1 << 1) | (1 << 5));
        write_u32(&mut response, 12, server_read_handle);
        write_u32(&mut response, 16, server_write_handle);
        write_u32(&mut response, 32, CMIF_SFCO);
        write_u32(&mut response, 36, 0);
        write_u32(&mut response, 40, 0);
        write_u32(&mut response, 44, 0);
        owner_process.address_space_mut().unwrap()
            .write(TEST_IPC_BUFFER, &response).unwrap();

        let mut reply_and_wait = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, u64::from(server_handle), u64::MAX, 0, 0, 0],
        );
        let reply_result = dispatch(
            &mut owner_runtime,
            &mut owner_process,
            SVC_REPLY_AND_RECEIVE,
            &mut reply_and_wait,
            &mut owner_sync,
        );
        assert_eq!(
            reply_result.disposition,
            GuestSvcDisposition::Blocked,
            "ReplyAndReceive returned disposition {:?}, result {:#x}",
            reply_result.disposition,
            reply_and_wait.x[0],
        );
        block_thread(&mut owner_process);
        assert!(
            owner_process.handle_object(server_write_handle).is_err(),
            "a moved reply handle is consumed by the server",
        );

        let client_wakeup = client_runtime.peek_ipc_completion_with_sync(
            &mut client_process,
            &mut client_sync,
        ).unwrap();
        assert_eq!(client_wakeup.result, GuestSyncSvcResult::Success as u32);
        assert!(client_runtime.acknowledge_ipc_completion(client_wakeup.sequence));

        let mut received_reply = [0u8; HIPC_MESSAGE_SIZE];
        client_process.address_space().unwrap()
            .read(TEST_IPC_BUFFER, &mut received_reply).unwrap();
        assert_eq!(
            read_u32(&received_reply, 0).unwrap() & 0xFFFF,
            u32::from(HIPC_CMIF_RESPONSE),
        );
        let client_read_handle = read_u32(&received_reply, 12).unwrap();
        let client_write_handle = read_u32(&received_reply, 16).unwrap();
        assert_eq!(
            client_process.handle_object(client_read_handle),
            Ok(server_read_object),
        );
        assert_eq!(
            client_process.handle_object(client_write_handle),
            Ok(server_write_object),
        );

        assert_eq!(
            client_sync.signal_event(&client_process, client_write_handle),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(
            owner_sync.is_signaled(&owner_process, server_read_handle),
            Ok(true),
            "reply handles must preserve shared event signal identity",
        );

        {
            let registry = sm_service_registry_lock();
            assert!(
                !registry.messages.iter().flatten()
                    .any(|message| message.connection_id == connection_id),
                "the reply transfer must be reclaimed when the client acknowledges it",
            );
        }
        owner_runtime.release_process_services(&mut owner_process);
        client_runtime.release_process_services(&mut client_process);
    }

    #[test]
    fn reply_pointer_data_uses_inline_receive_list_and_packs_outputs() {
        const CLIENT_USER_BUFFER: u64 = 0xA000;
        const CLIENT_POINTER_BUFFER: u64 = 0xB000;
        const SERVER_POINTER_BUFFER: u64 = 0xC0000;
        const INLINE_OUTPUT: &[u8] = b"reply-inline-output";
        let mut owner_process = process_with_ipc_thread(0xA601);
        owner_process.address_space_mut().unwrap().map(
            SERVER_POINTER_BUFFER, PAGE_SIZE, Permissions::READ_WRITE, None,
        ).unwrap();
        let mut client_process = process_with_ipc_thread(0xA602);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let mut owner_sync = GuestSyncRuntime::new();
        let mut client_sync = GuestSyncRuntime::new();

        let (_, owner_sm_handle) =
            owner_runtime.insert_session(&mut owner_process, IpcServiceKind::Sm).unwrap();
        let owner_sm_index =
            owner_runtime.session_index_for_handle(&owner_process, owner_sm_handle).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        let service_name = *b"inline01";
        let port_handle = owner_runtime.register_sm_service(
            &mut owner_process, owner_sm_index, service_name, 1, false,
        ).unwrap();

        let (_, client_sm_handle) =
            client_runtime.insert_session(&mut client_process, IpcServiceKind::Sm).unwrap();
        let client_sm_index =
            client_runtime.session_index_for_handle(&client_process, client_sm_handle).unwrap();
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);
        let (get_result, client_session_handle) =
            client_runtime.get_sm_service_handle(
                &mut client_process, client_sm_index, service_name,
            );
        assert_eq!(get_result, RESULT_SUCCESS);
        let client_session_handle = client_session_handle.unwrap();

        // Accept the client endpoint and block the service thread on it.
        let mut accept = svc_context(
            1,
            [TEST_ACCEPT_OUTPUT, u64::from(port_handle), 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime, &mut owner_process, SVC_ACCEPT_SESSION,
                &mut accept, &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Handled,
        );
        let mut server_handle_bytes = [0u8; 4];
        owner_process.address_space().unwrap()
            .read(TEST_ACCEPT_OUTPUT, &mut server_handle_bytes).unwrap();
        let server_handle = u32::from_le_bytes(server_handle_bytes);
        owner_process.address_space_mut().unwrap()
            .write(TEST_HANDLES_ARRAY, &server_handle.to_le_bytes()).unwrap();
        // The server C descriptor receives incoming PointerData. The client-side
        // inline ReceiveList below is a separate buffer used for the reply.
        write_server_pointer_buffer_descriptor(
            &mut owner_process, TEST_IPC_BUFFER, SERVER_POINTER_BUFFER, PAGE_SIZE as u32,
        );
        let mut server_wait = svc_context(
            1, [0, TEST_HANDLES_ARRAY, 1, 0, u64::MAX, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime, &mut owner_process, SVC_REPLY_AND_RECEIVE,
                &mut server_wait, &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Blocked,
        );
        block_thread(&mut owner_process);

        // Client command buffer + pointer source. ReceiveListCount=1 uses
        // the inline region following the eventual reply message, not a list entry.
        {
            let memory = client_process.address_space_mut().unwrap();
            memory.map(CLIENT_USER_BUFFER, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
            memory.map(CLIENT_POINTER_BUFFER, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
            memory.write(CLIENT_POINTER_BUFFER, b"client-inline-input").unwrap();
        }
        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut request, 0, u32::from(HIPC_CMIF_REQUEST) | (1 << 16));
        // Seven raw words; ReceiveListCount=1, with inline destination offset 44.
        write_u32(&mut request, 4, 7 | (1 << 10) | (11 << 20));
        write_u32(&mut request, 8, (19 << 16) | 0);
        rewrite_hipc_pointer_address(&mut request, 0, CLIENT_POINTER_BUFFER).unwrap();
        write_u32(&mut request, 16, CMIF_SFCI);
        write_u32(&mut request, 20, 0);
        write_u32(&mut request, 24, 0x1234);
        client_process.address_space_mut().unwrap()
            .write(CLIENT_USER_BUFFER, &request).unwrap();

        // SVC 0x22 uses X0=buffer, X1=size and W2=session.
        let mut send = svc_context(
            1,
            [CLIENT_USER_BUFFER, PAGE_SIZE as u64, u64::from(client_session_handle),
                0, 0, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut client_runtime, &mut client_process,
                SVC_SEND_SYNC_REQUEST_WITH_USER_BUFFER, &mut send, &mut client_sync,
            ).disposition,
            GuestSvcDisposition::Blocked,
        );
        block_thread(&mut client_process);

        let server_wakeup = owner_runtime.peek_ipc_completion_with_sync(
            &mut owner_process, &mut owner_sync,
        ).expect("inline receive request wakes the server");
        assert_eq!(server_wakeup.result, GuestSyncSvcResult::Success as u32);
        assert!(owner_runtime.acknowledge_ipc_completion(server_wakeup.sequence));
        resume_thread(
            &mut owner_process, server_wakeup.result, server_wakeup.handle_index,
        );

        let mut server_request = [0u8; HIPC_MESSAGE_SIZE];
        owner_process.address_space().unwrap()
            .read(TEST_IPC_BUFFER, &mut server_request).unwrap();
        let parsed = parse_hipc_request(TEST_IPC_BUFFER, &server_request).unwrap();
        assert_eq!(parsed.receive_static_mode, 1);
        assert_eq!(parsed.receive_static_count, 0);
        assert_eq!(parsed.pointer_count, 1);
        let mut source = [0u8; 19];
        owner_process.address_space().unwrap()
            .read(parsed.pointer_buffers[0].address, &mut source).unwrap();
        assert_eq!(&source, b"client-inline-input");
        owner_process.address_space_mut().unwrap().write(
            parsed.pointer_buffers[0].address,
            INLINE_OUTPUT,
        ).unwrap();

        // The reply message is 32 bytes: pointer descriptor plus four raw words.
        // Its PointerData destination must therefore begin at USER_BUFFER + 32.
        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut response, 0, u32::from(HIPC_CMIF_RESPONSE) | (1 << 16));
        write_u32(&mut response, 4, 4);
        write_u32(&mut response, 8, ((INLINE_OUTPUT.len() as u32) << 16) | 7);
        rewrite_hipc_pointer_address(
            &mut response, 0, parsed.pointer_buffers[0].address,
        ).unwrap();
        write_u32(&mut response, 16, CMIF_SFCO);
        write_u32(&mut response, 20, 0);
        owner_process.address_space_mut().unwrap()
            .write(TEST_IPC_BUFFER, &response).unwrap();

        let mut reply_and_wait = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, u64::from(server_handle), u64::MAX, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime, &mut owner_process, SVC_REPLY_AND_RECEIVE,
                &mut reply_and_wait, &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Blocked,
        );
        block_thread(&mut owner_process);

        let client_wakeup = client_runtime.peek_ipc_completion(&mut client_process)
            .expect("reply with inline PointerData must wake the client");
        assert_eq!(client_wakeup.result, GuestSyncSvcResult::Success as u32);
        assert!(client_runtime.acknowledge_ipc_completion(client_wakeup.sequence));
        resume_thread(
            &mut client_process, client_wakeup.result, client_wakeup.handle_index,
        );

        let mut copied_inline = vec![0u8; INLINE_OUTPUT.len()];
        client_process.address_space().unwrap().read(
            CLIENT_USER_BUFFER + 32,
            &mut copied_inline,
        ).unwrap();
        assert_eq!(copied_inline.as_slice(), INLINE_OUTPUT);

        let mut client_reply = [0u8; HIPC_MESSAGE_SIZE];
        client_process.address_space().unwrap()
            .read(CLIENT_USER_BUFFER, &mut client_reply).unwrap();
        let parsed_reply = parse_hipc_request(CLIENT_USER_BUFFER, &client_reply)
            .expect("client receives a valid PointerData response");
        assert_eq!(parsed_reply.pointer_count, 1);
        assert_eq!(parsed_reply.pointer_buffers[0].index, 7);
        assert_eq!(parsed_reply.pointer_buffers[0].address, CLIENT_USER_BUFFER + 32);
        assert_eq!(parsed_reply.pointer_buffers[0].size, INLINE_OUTPUT.len() as u64);

        owner_runtime.release_process_services(&mut owner_process);
        client_runtime.release_process_services(&mut client_process);
    }

    #[test]
    fn reply_and_receive_with_user_buffer_uses_custom_buffer_and_register_abi() {
        const USER_IPC_BUFFER: u64 = 0x4000;
        const SERVER_POINTER_BUFFER: u64 = 0xC0000;
        const CLIENT_SEND_BUFFER: u64 = 0x8000;
        const CLIENT_RECEIVE_BUFFER: u64 = 0x9000;
        const CLIENT_EXCHANGE_BUFFER: u64 = 0xA000;
        let mut owner_process = process_with_ipc_thread(0xA301);
        owner_process.address_space_mut().unwrap().map(
            SERVER_POINTER_BUFFER, PAGE_SIZE, Permissions::READ_WRITE, None,
        ).unwrap();
        let mut client_process = process_with_ipc_thread(0xA302);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let mut owner_sync = GuestSyncRuntime::new();
        let mut client_sync = GuestSyncRuntime::new();

        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_sm_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        let service_name = *b"ipcbuf44";
        let port_handle = owner_runtime.register_sm_service(
            &mut owner_process,
            owner_sm_index,
            service_name,
            1,
            false,
        ).unwrap();

        let (_, client_sm_handle) = client_runtime.insert_session(
            &mut client_process, IpcServiceKind::Sm,
        ).unwrap();
        let client_sm_index = client_runtime.session_index_for_handle(
            &client_process, client_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);
        let (get_result, client_handle) = client_runtime.get_sm_service_handle(
            &mut client_process, client_sm_index, service_name,
        );
        assert_eq!(get_result, RESULT_SUCCESS);
        let client_handle = client_handle.unwrap();
        let client_session_index = client_runtime.session_index_for_handle(
            &client_process,
            client_handle,
        ).unwrap();
        let connection_id = client_runtime.sessions[client_session_index].unwrap()
            .registered_service_connection_id.unwrap();

        let mut accept = svc_context(
            1,
            [TEST_ACCEPT_OUTPUT, u64::from(port_handle), 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_ACCEPT_SESSION,
                &mut accept,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Handled,
        );
        let mut server_handle_bytes = [0u8; 4];
        owner_process.address_space().unwrap()
            .read(TEST_ACCEPT_OUTPUT, &mut server_handle_bytes).unwrap();
        let server_handle = u32::from_le_bytes(server_handle_bytes);
        owner_process.address_space_mut().unwrap().write(
            TEST_HANDLES_ARRAY,
            &server_handle.to_le_bytes(),
        ).unwrap();

        // The X1/X2 user-buffer range is page aligned and writable/readable.
        // An unaligned range must fail before the wait is registered.
        let mut invalid_buffer = svc_context(
            1,
            [0, USER_IPC_BUFFER + 1, PAGE_SIZE as u64, TEST_HANDLES_ARRAY,
                1, 0, u64::MAX, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_REPLY_AND_RECEIVE_WITH_USER_BUFFER,
                &mut invalid_buffer,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Handled,
        );
        assert_eq!(invalid_buffer.x[0], GuestSyncSvcResult::InvalidPointer as u32 as u64);
        assert!(owner_runtime.pending_reply_and_receive.is_empty());

        // Arm the service-owned ReceiveList pointer buffer. The request will
        // overwrite the command bytes, so each subsequent ReplyAndReceive
        // call must supply the server C descriptor again.
        write_server_pointer_buffer_descriptor(
            &mut owner_process, USER_IPC_BUFFER, SERVER_POINTER_BUFFER, PAGE_SIZE as u32,
        );
        // Wait using SVC 0x44's distinct register layout:
        // X1=buffer, X2=size, X3=handles, W4=count, W5=reply target, X6=timeout.
        let mut wait = svc_context(
            1,
            [0, USER_IPC_BUFFER, PAGE_SIZE as u64, TEST_HANDLES_ARRAY,
                1, 0, u64::MAX, 0],
        );
        let wait_result = dispatch(
            &mut owner_runtime,
            &mut owner_process,
            SVC_REPLY_AND_RECEIVE_WITH_USER_BUFFER,
            &mut wait,
            &mut owner_sync,
        );
        assert_eq!(
            wait_result.disposition,
            GuestSvcDisposition::Blocked,
            "initial ReplyAndReceiveWithUserBuffer returned {:#x}",
            wait.x[0],
        );
        block_thread(&mut owner_process);

        // Remap the same server virtual address after blocking. The generation
        // check must reject writing into the new mapping under the stale wait.
        owner_process.address_space_mut().unwrap().unmap(TEST_TLS_BASE).unwrap();
        owner_process.address_space_mut().unwrap().map(
            TEST_HANDLES_ARRAY,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            None,
        ).unwrap();
        owner_process.address_space_mut().unwrap().map(
            USER_IPC_BUFFER,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            None,
        ).unwrap();
        owner_process.address_space_mut().unwrap().write(
            TEST_HANDLES_ARRAY,
            &server_handle.to_le_bytes(),
        ).unwrap();
        let server_mapped_before_request =
            owner_process.address_space().unwrap().mapped_bytes();

        const CLIENT_POINTER_BASE: u64 = 0xA0000;
        const CLIENT_POINTER_BUFFER: u64 = CLIENT_POINTER_BASE + 0x123;
        const CLIENT_STATIC_BUFFER: u64 = 0xB0000;
        write_pointer_send_receive_exchange_static_request(
            &mut client_process,
            CLIENT_POINTER_BUFFER,
            CLIENT_SEND_BUFFER,
            CLIENT_RECEIVE_BUFFER,
            CLIENT_EXCHANGE_BUFFER,
            CLIENT_STATIC_BUFFER,
        );
        let mut encoded_request = [0u8; HIPC_MESSAGE_SIZE];
        client_process.address_space().unwrap()
            .read(TEST_IPC_BUFFER, &mut encoded_request).unwrap();
        let decoded_request = parse_hipc_request(TEST_IPC_BUFFER, &encoded_request)
            .expect("SendBuffer/ReceiveBuffer test request must be well-formed HIPC");
        assert_eq!(decoded_request.pointer_count, 1);
        assert_eq!(decoded_request.send_count, 1);
        assert_eq!(decoded_request.receive_count, 1);
        assert_eq!(decoded_request.exchange_count, 1);
        assert_eq!(decoded_request.receive_static_mode, 2);
        assert_eq!(decoded_request.receive_static_count, 1);
        let mut send = svc_context(1, [u64::from(client_handle), 0, 0, 0, 0, 0, 0, 0]);
        let send_result = dispatch(
            &mut client_runtime,
            &mut client_process,
            SVC_SEND_SYNC_REQUEST,
            &mut send,
            &mut client_sync,
        );
        assert_eq!(
            send_result.disposition,
            GuestSvcDisposition::Blocked,
            "SendSyncRequest result code was {:#x}",
            send.x[0],
        );
        block_thread(&mut client_process);

        let stale_buffer_wakeup = owner_runtime.peek_ipc_completion(&mut owner_process).unwrap();
        assert_eq!(stale_buffer_wakeup.result, GuestSyncSvcResult::InvalidPointer as u32);
        assert_eq!(stale_buffer_wakeup.handle_index, Some(0));
        assert!(owner_runtime.acknowledge_ipc_completion(stale_buffer_wakeup.sequence));
        resume_thread(
            &mut owner_process,
            stale_buffer_wakeup.result,
            stale_buffer_wakeup.handle_index,
        );

        // Reissue ReplyAndReceiveWithUserBuffer with the new mapping. The
        // still-pending request is now delivered to the replacement region.
        write_server_pointer_buffer_descriptor(
            &mut owner_process, USER_IPC_BUFFER, SERVER_POINTER_BUFFER, PAGE_SIZE as u32,
        );
        let mut retry_wait = svc_context(
            1,
            [0, USER_IPC_BUFFER, PAGE_SIZE as u64, TEST_HANDLES_ARRAY,
                1, 0, u64::MAX, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_REPLY_AND_RECEIVE_WITH_USER_BUFFER,
                &mut retry_wait,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Handled,
        );
        assert_eq!(retry_wait.x[0], GuestSyncSvcResult::Success as u32 as u64);
        assert_eq!(retry_wait.x[1], 0);

        let mut server_request = [0u8; HIPC_MESSAGE_SIZE];
        owner_process.address_space().unwrap()
            .read(USER_IPC_BUFFER, &mut server_request).unwrap();
        let parsed = parse_hipc_request(USER_IPC_BUFFER, &server_request).unwrap();
        assert_eq!(parsed.message_type, HIPC_CMIF_REQUEST);
        assert_eq!(read_u32(&parsed.raw, 0), Some(CMIF_SFCI));
        assert_eq!(parsed.pointer_count, 1);
        assert_eq!(parsed.send_count, 1);
        assert_eq!(parsed.receive_count, 1);
        assert_eq!(parsed.exchange_count, 1);
        assert_eq!(parsed.receive_static_mode, 2);
        assert_eq!(parsed.receive_static_count, 1);
        assert_eq!(parsed.pointer_buffers[0].address, SERVER_POINTER_BUFFER);
        assert_eq!(parsed.pointer_buffers[0].address % 16, 0);
        assert_eq!(parsed.pointer_buffers[0].index, 3);
        assert_ne!(parsed.send_buffers[0].address, CLIENT_SEND_BUFFER);
        assert_ne!(parsed.receive_buffers[0].address, CLIENT_RECEIVE_BUFFER);
        assert_ne!(parsed.exchange_buffers[0].address, CLIENT_EXCHANGE_BUFFER);
        assert_ne!(parsed.receive_static_buffers[0].address, CLIENT_STATIC_BUFFER);
        let mut pointer_input = [0u8; 19];
        owner_process.address_space().unwrap()
            .read(parsed.pointer_buffers[0].address, &mut pointer_input).unwrap();
        assert_eq!(&pointer_input, b"client-pointer-data");
        owner_process.address_space_mut().unwrap().write(
            parsed.pointer_buffers[0].address,
            b"server-pointer-data",
        ).unwrap();
        let mut input = [0u8; 19];
        owner_process.address_space().unwrap()
            .read(parsed.send_buffers[0].address, &mut input).unwrap();
        assert_eq!(&input, b"client-input-buffer");
        let mut exchange_input = [0u8; 14];
        owner_process.address_space().unwrap()
            .read(parsed.exchange_buffers[0].address, &mut exchange_input).unwrap();
        assert_eq!(&exchange_input, b"exchange-input");
        owner_process.address_space_mut().unwrap().write(
            parsed.receive_buffers[0].address,
            b"server-output-buffer",
        ).unwrap();
        owner_process.address_space_mut().unwrap().write(
            parsed.exchange_buffers[0].address,
            b"exchange-output-buffer",
        ).unwrap();
        owner_process.address_space_mut().unwrap().write(
            parsed.receive_static_buffers[0].address,
            b"static-output",
        ).unwrap();

        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(
            &mut response,
            0,
            u32::from(HIPC_CMIF_RESPONSE) | (2 << 16),
        );
        write_u32(&mut response, 4, 2 << 10);
        // ReceiveListCount=2 packs multiple PointerData outputs in order.
        // ReceiveIndex is ignored for the single-entry ReceiveList.
        write_u32(&mut response, 8, (19 << 16) | 0);
        rewrite_hipc_pointer_address(
            &mut response, 0, parsed.pointer_buffers[0].address,
        ).unwrap();
        write_u32(&mut response, 16, (14 << 16) | 7);
        rewrite_hipc_pointer_address(
            &mut response, 1, parsed.pointer_buffers[0].address,
        ).unwrap();
        // The server response also re-arms its service-owned pointer buffer.
        write_u32(&mut response, 24, SERVER_POINTER_BUFFER as u32);
        write_u32(&mut response, 28, (PAGE_SIZE as u32) << 16);
        owner_process.address_space_mut().unwrap()
            .write(USER_IPC_BUFFER, &response).unwrap();

        // A nonzero reply target sends the response from the custom buffer.
        let mut reply_and_wait = svc_context(
            1,
            [0, USER_IPC_BUFFER, PAGE_SIZE as u64, TEST_HANDLES_ARRAY,
                1, u64::from(server_handle), u64::MAX, 0],
        );
        let reply_result = dispatch(
            &mut owner_runtime,
            &mut owner_process,
            SVC_REPLY_AND_RECEIVE_WITH_USER_BUFFER,
            &mut reply_and_wait,
            &mut owner_sync,
        );
        assert_eq!(
            reply_result.disposition,
            GuestSvcDisposition::Blocked,
            "reply-and-receive returned {:#x}",
            reply_and_wait.x[0],
        );
        block_thread(&mut owner_process);

        let client_wakeup = client_runtime.peek_ipc_completion(&mut client_process).unwrap();
        assert_eq!(client_wakeup.result, GuestSyncSvcResult::Success as u32);
        let mut client_response = [0u8; HIPC_MESSAGE_SIZE];
        client_process.address_space().unwrap()
            .read(TEST_IPC_BUFFER, &mut client_response).unwrap();
        assert_eq!(
            read_u32(&client_response, 0).unwrap() & 0xFFFF,
            u32::from(HIPC_CMIF_RESPONSE),
        );
        assert!(client_runtime.acknowledge_ipc_completion(client_wakeup.sequence));
        let mut received = [0u8; 20];
        client_process.address_space().unwrap()
            .read(CLIENT_RECEIVE_BUFFER, &mut received).unwrap();
        assert_eq!(&received, b"server-output-buffer");
        let mut exchange_received = [0u8; 22];
        client_process.address_space().unwrap()
            .read(CLIENT_EXCHANGE_BUFFER, &mut exchange_received).unwrap();
        assert_eq!(&exchange_received, b"exchange-output-buffer");
        let mut pointer_received = [0u8; 19];
        client_process.address_space().unwrap()
            .read(CLIENT_POINTER_BUFFER, &mut pointer_received).unwrap();
        assert_eq!(&pointer_received, b"client-pointer-data");
        let mut static_received = [0u8; 19];
        client_process.address_space().unwrap()
            .read(CLIENT_STATIC_BUFFER, &mut static_received).unwrap();
        assert_eq!(&static_received, b"server-pointer-data");
        let mut packed_second = [0u8; 14];
        client_process.address_space().unwrap()
            .read(CLIENT_STATIC_BUFFER + 32, &mut packed_second).unwrap();
        assert_eq!(&packed_second, b"server-pointer");
        let mut parsed_client_reply = [0u8; HIPC_MESSAGE_SIZE];
        client_process.address_space().unwrap()
            .read(TEST_IPC_BUFFER, &mut parsed_client_reply).unwrap();
        let parsed_client_reply = parse_hipc_request(TEST_IPC_BUFFER, &parsed_client_reply)
            .expect("reply PointerData must remain a valid HIPC descriptor");
        assert_eq!(parsed_client_reply.pointer_count, 2);
        assert_eq!(parsed_client_reply.pointer_buffers[0].index, 0);
        assert_eq!(parsed_client_reply.pointer_buffers[0].size, 19);
        assert_eq!(parsed_client_reply.pointer_buffers[0].address, CLIENT_STATIC_BUFFER);
        assert_eq!(parsed_client_reply.pointer_buffers[1].index, 7);
        assert_eq!(parsed_client_reply.pointer_buffers[1].size, 14);
        assert_eq!(parsed_client_reply.pointer_buffers[1].address, CLIENT_STATIC_BUFFER + 32);
        assert_eq!(
            owner_process.address_space().unwrap().mapped_bytes(),
            server_mapped_before_request,
            "all receiver-side IPC staging mappings must be reclaimed after the reply",
        );
        {
            let registry = sm_service_registry_lock();
            assert!(
                !registry.messages.iter().flatten()
                    .any(|message| message.connection_id == connection_id),
                "this test's completed IPC connection must release its message",
            );
        }

        owner_runtime.release_process_services(&mut owner_process);
        client_runtime.release_process_services(&mut client_process);
    }

    #[test]
    fn blocked_service_port_accept_request_reply_and_client_wakeup_round_trip() {
        let mut owner_process = process_with_ipc_thread(0xA101);
        let mut client_process = process_with_ipc_thread(0xA202);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let mut owner_sync = GuestSyncRuntime::new();
        let mut client_sync = GuestSyncRuntime::new();

        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_sm_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        let service_name = *b"ipcflow1";
        let port_handle = owner_runtime.register_sm_service(
            &mut owner_process,
            owner_sm_index,
            service_name,
            2,
            false,
        ).unwrap();

        // Wait on the server port before a client connects. The port must
        // signal ReplyAndReceive so the service can call AcceptSession.
        owner_process.address_space_mut().unwrap().write(
            TEST_HANDLES_ARRAY,
            &port_handle.to_le_bytes(),
        ).unwrap();
        let mut wait_port = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, 0, u64::MAX, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_REPLY_AND_RECEIVE,
                &mut wait_port,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Blocked,
        );
        block_thread(&mut owner_process);

        let (_, client_sm_handle) = client_runtime.insert_session(
            &mut client_process, IpcServiceKind::Sm,
        ).unwrap();
        let client_sm_index = client_runtime.session_index_for_handle(
            &client_process, client_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);
        let (get_result, client_handle) = client_runtime.get_sm_service_handle(
            &mut client_process, client_sm_index, service_name,
        );
        assert_eq!(get_result, RESULT_SUCCESS);
        let client_handle = client_handle.unwrap();
        let client_session_index = client_runtime.session_index_for_handle(
            &client_process,
            client_handle,
        ).unwrap();
        let connection_id = client_runtime.sessions[client_session_index].unwrap()
            .registered_service_connection_id.unwrap();

        let accept_wakeup = owner_runtime.peek_ipc_completion(&mut owner_process).unwrap();
        assert_eq!(accept_wakeup.result, GuestSyncSvcResult::Success as u32);
        assert_eq!(accept_wakeup.handle_index, Some(0));
        assert!(owner_runtime.acknowledge_ipc_completion(accept_wakeup.sequence));
        resume_thread(
            &mut owner_process,
            accept_wakeup.result,
            accept_wakeup.handle_index,
        );

        let mut accept = svc_context(
            1,
            [TEST_ACCEPT_OUTPUT, u64::from(port_handle), 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_ACCEPT_SESSION,
                &mut accept,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Handled,
        );
        assert_eq!(accept.x[0], GuestSyncSvcResult::Success as u32 as u64);
        let mut server_handle_bytes = [0u8; 4];
        owner_process.address_space().unwrap()
            .read(TEST_ACCEPT_OUTPUT, &mut server_handle_bytes).unwrap();
        let server_handle = u32::from_le_bytes(server_handle_bytes);
        owner_process.address_space_mut().unwrap().write(
            TEST_HANDLES_ARRAY,
            &server_handle.to_le_bytes(),
        ).unwrap();

        // The accepted server endpoint now blocks on its session handle.
        let mut wait_session = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, 0, u64::MAX, 0, 0, 0],
        );
        assert_eq!(
            dispatch(
                &mut owner_runtime,
                &mut owner_process,
                SVC_REPLY_AND_RECEIVE,
                &mut wait_session,
                &mut owner_sync,
            ).disposition,
            GuestSvcDisposition::Blocked,
        );
        block_thread(&mut owner_process);

        // The client queues a descriptor-free HIPC request and blocks until
        // the server writes a reply through ReplyAndReceive.
        write_descriptor_free_request(&mut client_process);
        let mut send = svc_context(1, [u64::from(client_handle), 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            dispatch(
                &mut client_runtime,
                &mut client_process,
                SVC_SEND_SYNC_REQUEST,
                &mut send,
                &mut client_sync,
            ).disposition,
            GuestSvcDisposition::Blocked,
        );
        block_thread(&mut client_process);

        let request_wakeup = owner_runtime.peek_ipc_completion(&mut owner_process).unwrap();
        assert_eq!(request_wakeup.result, GuestSyncSvcResult::Success as u32);
        assert_eq!(request_wakeup.handle_index, Some(0));
        assert!(owner_runtime.acknowledge_ipc_completion(request_wakeup.sequence));
        resume_thread(
            &mut owner_process,
            request_wakeup.result,
            request_wakeup.handle_index,
        );
        let mut server_request = [0u8; HIPC_MESSAGE_SIZE];
        owner_process.address_space().unwrap()
            .read(TEST_IPC_BUFFER, &mut server_request).unwrap();
        let parsed = parse_hipc_request(TEST_IPC_BUFFER, &server_request).unwrap();
        assert_eq!(parsed.message_type, HIPC_CMIF_REQUEST);
        assert_eq!(read_u32(&parsed.raw, 0), Some(CMIF_SFCI));

        // ReplyAndReceive sends the current TLS response to the target client,
        // then blocks while waiting for another request.
        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut response, 0, u32::from(HIPC_CMIF_RESPONSE));
        write_u32(&mut response, 4, 2 << 10);
        owner_process.address_space_mut().unwrap()
            .write(TEST_IPC_BUFFER, &response).unwrap();
        let mut reply_and_wait = svc_context(
            1,
            [0, TEST_HANDLES_ARRAY, 1, u64::from(server_handle), u64::MAX, 0, 0, 0],
        );
        let reply_result = dispatch(
            &mut owner_runtime,
            &mut owner_process,
            SVC_REPLY_AND_RECEIVE,
            &mut reply_and_wait,
            &mut owner_sync,
        );
        assert_eq!(
            reply_result.disposition,
            GuestSvcDisposition::Blocked,
            "ReplyAndReceive returned disposition {:?}, result {:#x}",
            reply_result.disposition,
            reply_and_wait.x[0],
        );
        block_thread(&mut owner_process);

        let client_wakeup = client_runtime.peek_ipc_completion(&mut client_process).unwrap();
        assert_eq!(client_wakeup.result, GuestSyncSvcResult::Success as u32);
        assert_eq!(client_wakeup.handle_index, None);
        let mut client_response = [0u8; HIPC_MESSAGE_SIZE];
        client_process.address_space().unwrap()
            .read(TEST_IPC_BUFFER, &mut client_response).unwrap();
        assert_eq!(
            read_u32(&client_response, 0).unwrap() & 0xFFFF,
            u32::from(HIPC_CMIF_RESPONSE),
        );
        assert!(client_runtime.acknowledge_ipc_completion(client_wakeup.sequence));
        {
            let registry = sm_service_registry_lock();
            assert!(
                !registry.messages.iter().flatten()
                    .any(|message| message.connection_id == connection_id),
                "this test's completed IPC connection must release its message",
            );
        }

        owner_runtime.release_process_services(&mut owner_process);
        client_runtime.release_process_services(&mut client_process);
    }

    #[test]
    fn hid_applet_resource_shared_memory_is_transferable_between_processes() {
        let mut source_process = ready_process_for_shared_memory_transfer_tests(0xA488);
        let mut target_process = ready_process_for_shared_memory_transfer_tests(0xA489);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut target_runtime = GuestIpcRuntime::new();
        let mut source_sync = GuestSyncRuntime::new();
        let mut target_sync = GuestSyncRuntime::new();
        let mut source_gpu_map = GuestGpuMemoryMap::new();
        let mut target_gpu_map = GuestGpuMemoryMap::new();
        let mut source_maxwell = MaxwellCommandProcessorState::new();
        let mut target_maxwell = MaxwellCommandProcessorState::new();

        let (_, hid_session_handle) = source_runtime.insert_session(
            &mut source_process,
            IpcServiceKind::Hid,
        ).unwrap();
        let hid_session_index = source_runtime.session_index_for_handle(
            &source_process,
            hid_session_handle,
        ).unwrap();
        let hid_reply = source_runtime.dispatch_cmif(
            &mut source_process,
            hid_session_index,
            &cmif_request(0, &[0; 8]),
            &mut source_sync,
            &mut source_gpu_map,
            &mut source_maxwell,
        ).unwrap();
        let (applet_resource_handle, move_applet_resource) =
            hid_reply.output_handle.expect("CreateAppletResource must return a session");
        assert!(!move_applet_resource);
        let applet_resource_index = source_runtime.session_index_for_handle(
            &source_process,
            applet_resource_handle,
        ).unwrap();
        assert_eq!(
            source_runtime.sessions[applet_resource_index].as_ref().unwrap().service,
            IpcServiceKind::AppletResource,
        );

        let shared_memory_reply = source_runtime.dispatch_cmif(
            &mut source_process,
            applet_resource_index,
            &cmif_request(0, &[0; 8]),
            &mut source_sync,
            &mut source_gpu_map,
            &mut source_maxwell,
        ).unwrap();
        let (source_handle, move_shared_memory) =
            shared_memory_reply.output_handle.expect("AppletResource must return HID shared memory");
        assert!(move_shared_memory);
        assert!(matches!(
            source_process.handle_object(source_handle),
            Ok(GuestHandleObject::SharedMemory { .. }),
        ));

        let transfers = capture_ipc_handle_values(
            &source_runtime,
            &source_process,
            &source_sync,
            &[source_handle],
            &[],
        ).unwrap();
        let mut descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut descriptor, 4, 1 << 31);
        write_u32(&mut descriptor, 8, 1 << 1);
        write_u32(&mut descriptor, 12, source_handle);
        let imported = import_ipc_handle_transfers(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &mut descriptor,
            &transfers,
            true,
        ).unwrap();
        let target_handle = imported[0];

        let (object_id, backing) = match source_runtime.export_shared_memory_handle(
            &source_process,
            source_handle,
        ).unwrap() {
            SmServiceHandleTransferObject::SharedMemory { object_id, backing } => {
                (object_id, backing)
            }
            _ => unreachable!(),
        };
        let (target_object_id, target_backing) = match target_runtime.export_shared_memory_handle(
            &target_process,
            target_handle,
        ).unwrap() {
            SmServiceHandleTransferObject::SharedMemory { object_id, backing } => {
                (object_id, backing)
            }
            _ => unreachable!(),
        };
        assert_eq!(object_id, target_object_id);
        assert!(backing.same_backing(&target_backing));

        source_runtime.hid_shared_memory.as_mut().unwrap().map_into(
            source_process.address_space_mut().unwrap(),
            0x1_0000,
            HID_SHARED_MEMORY_SIZE,
            1,
        ).unwrap();
        target_runtime.imported_shared_memories.iter_mut()
            .find(|shared| shared.object_id() == object_id).unwrap()
            .map_into(
                target_process.address_space_mut().unwrap(),
                0x2_0000,
                HID_SHARED_MEMORY_SIZE,
                1,
            ).unwrap();
        backing.write_all(&vec![0x6B; HID_SHARED_MEMORY_SIZE]).unwrap();
        let mut received = [0u8; 16];
        target_process.address_space().unwrap()
            .read(0x2_0000, &mut received).unwrap();
        assert_eq!(received, [0x6B; 16]);

        rollback_imported_ipc_handles(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &imported,
        );
        assert!(target_process.handle_object(target_handle).is_err());
        target_runtime.imported_shared_memories.iter_mut()
            .find(|shared| shared.object_id() == object_id).unwrap()
            .unmap_from(
                target_process.address_space_mut().unwrap(),
                0x2_0000,
                HID_SHARED_MEMORY_SIZE,
            ).unwrap();
        target_runtime.prune_orphaned_shared_memories(&target_process);
        assert!(!target_runtime.imported_shared_memories.iter()
            .any(|shared| shared.object_id() == object_id));

        source_runtime.hid_shared_memory.as_mut().unwrap().unmap_from(
            source_process.address_space_mut().unwrap(),
            0x1_0000,
            HID_SHARED_MEMORY_SIZE,
        ).unwrap();
    }

    #[test]
    fn hid_shared_memory_handles_transfer_the_same_backing_between_processes() {
        let mut source_process = ready_process_for_shared_memory_transfer_tests(0xA484);
        let mut target_process = ready_process_for_shared_memory_transfer_tests(0xA485);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut target_runtime = GuestIpcRuntime::new();
        let source_handle = source_runtime.insert_shared_memory_handle(
            &mut source_process,
        ).unwrap();

        let no_sync = GuestSyncRuntime::new();
        let transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &no_sync, &[source_handle], &[],
        ).unwrap();
        let mut descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut descriptor, 4, 1 << 31);
        write_u32(&mut descriptor, 8, 1 << 1);
        write_u32(&mut descriptor, 12, source_handle);
        let mut target_sync = GuestSyncRuntime::new();
        let imported = import_ipc_handle_transfers(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &mut descriptor,
            &transfers,
            true,
        ).unwrap();
        assert_eq!(imported.len(), 1);
        let target_handle = imported[0];

        let (source_object_id, source_backing) = match source_runtime
            .export_shared_memory_handle(&source_process, source_handle).unwrap()
        {
            SmServiceHandleTransferObject::SharedMemory { object_id, backing } => {
                (object_id, backing)
            }
            _ => unreachable!(),
        };
        let (target_object_id, target_backing) = match target_runtime
            .export_shared_memory_handle(&target_process, target_handle).unwrap()
        {
            SmServiceHandleTransferObject::SharedMemory { object_id, backing } => {
                (object_id, backing)
            }
            _ => unreachable!(),
        };
        assert_eq!(source_object_id, target_object_id);
        assert!(source_backing.same_backing(&target_backing));
        assert_eq!(
            target_process.handle_object(target_handle),
            Ok(GuestHandleObject::SharedMemory { object_id: source_object_id }),
        );

        // Map both process-local views and verify that bytes written through
        // the kernel-owned shared backing are visible in the receiver.
        source_runtime.hid_shared_memory.as_mut().unwrap()
            .map_into(
                source_process.address_space_mut().unwrap(),
                0x1_0000,
                HID_SHARED_MEMORY_SIZE,
                1,
            ).unwrap();
        target_runtime.imported_shared_memories.iter_mut()
            .find(|shared| shared.object_id() == target_object_id).unwrap()
            .map_into(
                target_process.address_space_mut().unwrap(),
                0x2_0000,
                HID_SHARED_MEMORY_SIZE,
                1,
            ).unwrap();
        let shared_bytes = vec![0x5A; HID_SHARED_MEMORY_SIZE];
        source_backing.write_all(&shared_bytes).unwrap();
        let mut observed = [0u8; 16];
        target_process.address_space().unwrap()
            .read(0x2_0000, &mut observed).unwrap();
        assert_eq!(observed, [0x5A; 16]);
        assert_eq!(
            target_process.address_space_mut().unwrap().write(0x2_0000, &[0x11]),
            Err(MemoryError::PermissionDenied),
            "HID shared memory remains guest read-only after handle transfer",
        );

        rollback_imported_ipc_handles(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &imported,
        );
        assert!(target_process.handle_object(target_handle).is_err());
        assert_eq!(
            target_runtime.imported_shared_memories.len(),
            1,
            "a mapped shared-memory object must outlive its final guest handle",
        );
        assert!(target_process.address_space().unwrap().region_count() > 0);

        // Process-service teardown retires the address-space mapping and only
        // then drops the kernel-owned shared-memory object.
        target_runtime.release_process_services(&mut target_process);
        assert!(target_runtime.imported_shared_memories.is_empty());
        assert_eq!(target_process.address_space().unwrap().region_count(), 0);
    }

    #[test]
    fn transfer_memory_handles_copy_and_move_through_hipc_between_processes() {
        let mut source_process = process_with_ipc_thread(0xA486);
        let mut target_process = process_with_ipc_thread(0xA487);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut target_runtime = GuestIpcRuntime::new();
        let mut source_sync = GuestSyncRuntime::new();
        let mut target_sync = GuestSyncRuntime::new();
        // Bind the source synchronization runtime to this process epoch so its
        // transactional close path can validate the moved kernel handles.
        let _source_event_pair = source_sync
            .create_event_pair(&mut source_process, false)
            .unwrap();

        source_process.address_space_mut().unwrap()
            .map(0x60_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        source_process.address_space_mut().unwrap()
            .write(0x60_000, &[1, 2, 3, 4]).unwrap();
        let source_handle = source_process.create_transfer_memory(
            0x60_000, PAGE_SIZE as u64, 3,
        ).unwrap();

        let copy_transfers = capture_ipc_handle_values(
            &source_runtime,
            &source_process,
            &source_sync,
            &[source_handle],
            &[],
        ).unwrap();
        let mut copy_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut copy_descriptor, 4, 1 << 31);
        write_u32(&mut copy_descriptor, 8, 1 << 1);
        write_u32(&mut copy_descriptor, 12, source_handle);
        let copied = import_ipc_handle_transfers(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &mut copy_descriptor,
            &copy_transfers,
            true,
        ).unwrap();
        let copied_handle = copied[0];
        let transfer_object_id = target_process.transfer_memory_info(copied_handle)
            .unwrap().object_id;
        assert!(source_process.handle_object(source_handle).is_ok());
        target_process.map_transfer_memory(
            copied_handle, 0x70_000, PAGE_SIZE as u64, 3,
        ).unwrap();
        target_process.address_space_mut().unwrap()
            .write(0x70_000, &[9, 8, 7, 6]).unwrap();
        let mut observed = [0u8; 4];
        source_process.address_space().unwrap()
            .read(0x60_000, &mut observed).unwrap();
        assert_eq!(observed, [9, 8, 7, 6]);

        // A second source alias is transferred with MoveHandle. Closing that
        // source alias must not release the receiver's shared page backing.
        let moved_source_handle = source_process.duplicate_handle(source_handle).unwrap();
        let move_transfers = capture_ipc_handle_values(
            &source_runtime,
            &source_process,
            &source_sync,
            &[],
            &[moved_source_handle],
        ).unwrap();
        let mut move_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut move_descriptor, 4, 1 << 31);
        write_u32(&mut move_descriptor, 8, 1 << 5);
        write_u32(&mut move_descriptor, 12, moved_source_handle);
        let moved = import_ipc_handle_transfers(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &mut move_descriptor,
            &move_transfers,
            true,
        ).unwrap();
        let moved_handle = moved[0];
        target_process.map_transfer_memory(
            moved_handle, 0x71_000, PAGE_SIZE as u64, 3,
        ).unwrap();
        assert_eq!(
            source_sync.close_ipc_handles_batch(
                &mut source_process,
                &[moved_source_handle],
            ),
            GuestSyncSvcResult::Success,
        );
        assert!(source_process.handle_object(moved_source_handle).is_err());
        assert!(source_process.handle_object(source_handle).is_ok());
        assert_eq!(
            source_sync.close_ipc_handles_batch(&mut source_process, &[source_handle]),
            GuestSyncSvcResult::Success,
        );
        assert!(source_process.handle_object(source_handle).is_err());

        source_process.address_space_mut().unwrap().unmap(0x60_000).unwrap();
        target_process.address_space_mut().unwrap()
            .write(0x71_000, &[0xAA, 0xBB, 0xCC, 0xDD]).unwrap();
        target_process.address_space().unwrap()
            .read(0x70_000, &mut observed).unwrap();
        assert_eq!(observed, [0xAA, 0xBB, 0xCC, 0xDD]);

        rollback_imported_ipc_handles(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &[copied_handle, moved_handle],
        );
        assert!(target_process.handle_object(copied_handle).is_err());
        assert!(target_process.handle_object(moved_handle).is_err());
        assert_eq!(
            target_process.transfer_memory_reference_count(transfer_object_id),
            0,
        );
    }

    #[test]
    fn generic_shared_memory_handles_copy_and_move_between_processes() {
        let mut source_process = ready_process_for_shared_memory_transfer_tests(0xA488);
        let mut target_process = ready_process_for_shared_memory_transfer_tests(0xA489);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut target_runtime = GuestIpcRuntime::new();
        let mut source_sync = GuestSyncRuntime::new();
        let mut target_sync = GuestSyncRuntime::new();
        let size = PAGE_SIZE * 2;

        source_process.address_space_mut().unwrap()
            .map(0x60_000, size, Permissions::READ_WRITE, None).unwrap();
        source_process.address_space_mut().unwrap()
            .write(0x60_000, &[0x21, 0x22, 0x23, 0x24]).unwrap();
        let source_handle = source_runtime.create_shared_memory_handle(
            &mut source_process, 0x60_000, size, 3, 1,
        ).unwrap();
        let object_id = match source_process.handle_object(source_handle).unwrap() {
            GuestHandleObject::SharedMemory { object_id } => object_id,
            _ => unreachable!(),
        };

        let copy_transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &source_sync, &[source_handle], &[],
        ).unwrap();
        assert!(matches!(
            copy_transfers.first().map(|transfer| &transfer.object),
            Some(SmServiceHandleTransferObject::KernelSharedMemory(_)),
        ));
        let mut copy_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut copy_descriptor, 4, 1 << 31);
        write_u32(&mut copy_descriptor, 8, 1 << 1);
        write_u32(&mut copy_descriptor, 12, source_handle);
        let copied = import_ipc_handle_transfers(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &mut copy_descriptor,
            &copy_transfers,
            true,
        ).unwrap();
        let copied_handle = copied[0];
        let target_transfer = match target_runtime.export_shared_memory_handle(
            &target_process, copied_handle,
        ).unwrap() {
            SmServiceHandleTransferObject::KernelSharedMemory(transfer) => transfer,
            _ => unreachable!(),
        };
        let source_transfer = match source_runtime.export_shared_memory_handle(
            &source_process, source_handle,
        ).unwrap() {
            SmServiceHandleTransferObject::KernelSharedMemory(transfer) => transfer,
            _ => unreachable!(),
        };
        assert_eq!(target_transfer.object_id(), object_id);
        assert!(source_transfer.same_backing(&target_transfer));

        target_runtime.kernel_shared_memories.iter_mut()
            .find(|shared| shared.object_id() == object_id).unwrap()
            .map_into(
                target_process.address_space_mut().unwrap(),
                0x70_000,
                size,
                1,
            ).unwrap();
        let mut observed = [0u8; 4];
        target_process.address_space().unwrap()
            .read(0x70_000, &mut observed).unwrap();
        assert_eq!(observed, [0x21, 0x22, 0x23, 0x24]);
        assert_eq!(
            target_process.address_space_mut().unwrap().write(0x70_000, &[0xAA]),
            Err(MemoryError::PermissionDenied),
            "receiver access must not exceed the transferred guest permission",
        );

        // Transfer a second alias with MoveHandle. The receiver retains the
        // same kernel object and backing; only the moved sender alias is closed.
        let moved_source_handle = source_process.duplicate_handle(source_handle).unwrap();
        let move_transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &source_sync, &[], &[moved_source_handle],
        ).unwrap();
        let mut move_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut move_descriptor, 4, 1 << 31);
        write_u32(&mut move_descriptor, 8, 1 << 5);
        write_u32(&mut move_descriptor, 12, moved_source_handle);
        let moved = import_ipc_handle_transfers(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &mut move_descriptor,
            &move_transfers,
            true,
        ).unwrap();
        let moved_handle = moved[0];
        source_process.close_handle(moved_source_handle).unwrap();
        source_runtime.prune_orphaned_shared_memories(&source_process);
        assert!(source_process.handle_object(moved_source_handle).is_err());
        assert!(source_process.handle_object(source_handle).is_ok());
        assert_eq!(
            target_process.handle_object_reference_count(
                GuestHandleObject::SharedMemory { object_id },
            ),
            2,
        );

        source_process.address_space_mut().unwrap()
            .write(0x60_000, &[0x31, 0x32, 0x33, 0x34]).unwrap();
        target_process.address_space().unwrap()
            .read(0x70_000, &mut observed).unwrap();
        assert_eq!(observed, [0x31, 0x32, 0x33, 0x34]);

        rollback_imported_ipc_handles(
            &mut target_runtime,
            &mut target_process,
            Some(&mut target_sync),
            &[copied_handle, moved_handle],
        );
        assert!(target_process.handle_object(copied_handle).is_err());
        assert!(target_process.handle_object(moved_handle).is_err());
        assert!(
            target_runtime.kernel_shared_memories.iter()
                .any(|shared| shared.object_id() == object_id),
            "the mapped alias must keep the shared-memory kernel object alive after its final handle closes",
        );
        target_runtime.kernel_shared_memories.iter_mut()
            .find(|shared| shared.object_id() == object_id).unwrap()
            .unmap_from(
                target_process.address_space_mut().unwrap(),
                0x70_000,
                size,
            ).unwrap();
        target_runtime.prune_orphaned_shared_memories(&target_process);
        assert!(!target_runtime.kernel_shared_memories.iter()
            .any(|shared| shared.object_id() == object_id));
    }

    #[test]
    fn generic_shared_memory_import_failure_rolls_back_receiver_object() {
        let mut source_process = ready_process_for_shared_memory_transfer_tests(0xA48A);
        let mut target_process = ready_process_for_shared_memory_transfer_tests(0xA48B);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut target_runtime = GuestIpcRuntime::new();
        let source_sync = GuestSyncRuntime::new();
        let mut target_sync = GuestSyncRuntime::new();

        source_process.address_space_mut().unwrap()
            .map(0x80_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let source_handle = source_runtime.create_shared_memory_handle(
            &mut source_process, 0x80_000, PAGE_SIZE, 3, 1,
        ).unwrap();
        let shared_transfer = source_runtime.export_shared_memory_handle(
            &source_process, source_handle,
        ).unwrap();

        let transfers = [
            SmServiceHandleTransfer {
                handle_index: 0,
                move_handle: false,
                source_handle,
                object: shared_transfer,
            },
            SmServiceHandleTransfer {
                handle_index: 1,
                move_handle: false,
                source_handle,
                object: SmServiceHandleTransferObject::ServicePort {
                    port_object_id: 0xA48B01,
                },
            },
        ];
        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut request, 4, 1 << 31);
        write_u32(&mut request, 8, 2 << 1);
        write_u32(&mut request, 12, source_handle);
        write_u32(&mut request, 16, source_handle);

        assert_eq!(
            import_ipc_handle_transfers(
                &mut target_runtime,
                &mut target_process,
                Some(&mut target_sync),
                &mut request,
                &transfers,
                false,
            ),
            Err(GuestSyncSvcResult::InvalidHandle),
        );
        assert_eq!(target_process.handle_count(), 0);
        assert!(
            target_runtime.kernel_shared_memories.is_empty(),
            "a later service-resource import failure must reclaim the earlier shared-memory import",
        );
        drop(source_sync);
    }

    #[test]
    fn applet_resource_sessions_copy_and_move_with_their_hid_backing() {
        let mut source_process = ready_process_for_shared_memory_transfer_tests(0xA490);
        let mut copy_process = ready_process_for_shared_memory_transfer_tests(0xA491);
        let mut move_process = ready_process_for_shared_memory_transfer_tests(0xA492);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut copy_runtime = GuestIpcRuntime::new();
        let mut move_runtime = GuestIpcRuntime::new();
        let mut source_sync = GuestSyncRuntime::new();
        let mut copy_sync = GuestSyncRuntime::new();
        let mut move_sync = GuestSyncRuntime::new();
        let mut source_gpu_map = GuestGpuMemoryMap::new();
        let mut source_maxwell = MaxwellCommandProcessorState::new();
        let (_, hid_session_handle) = source_runtime.insert_session(
            &mut source_process, IpcServiceKind::Hid,
        ).unwrap();
        let hid_session_index = source_runtime.session_index_for_handle(
            &source_process, hid_session_handle,
        ).unwrap();
        let create_reply = source_runtime.dispatch_cmif(
            &mut source_process,
            hid_session_index,
            &cmif_request(0, &[0; 8]),
            &mut source_sync,
            &mut source_gpu_map,
            &mut source_maxwell,
        ).unwrap();
        let (applet_handle, move_applet_handle) =
            create_reply.output_handle.expect("HID must return AppletResource");
        assert!(!move_applet_handle);
        let applet_index = source_runtime.session_index_for_handle(
            &source_process, applet_handle,
        ).unwrap();
        let applet_session = source_runtime.sessions[applet_index].unwrap();
        let shared_memory_object_id = applet_session
            .applet_resource_shared_memory_object_id.unwrap();
        assert_eq!(applet_session.service, IpcServiceKind::AppletResource);

        // Copy the AppletResource service session into a separate process.
        let copy_transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &source_sync, &[applet_handle], &[],
        ).unwrap();
        assert!(matches!(
            copy_transfers.first().map(|transfer| &transfer.object),
            Some(SmServiceHandleTransferObject::AppletResourceSession { .. }),
        ));
        let mut copy_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut copy_descriptor, 4, 1 << 31);
        write_u32(&mut copy_descriptor, 8, 1 << 1);
        write_u32(&mut copy_descriptor, 12, applet_handle);
        let copied = import_ipc_handle_transfers(
            &mut copy_runtime,
            &mut copy_process,
            Some(&mut copy_sync),
            &mut copy_descriptor,
            &copy_transfers,
            true,
        ).unwrap();
        let copied_applet_handle = copied[0];
        let copied_applet_index = copy_runtime.session_index_for_handle(
            &copy_process, copied_applet_handle,
        ).unwrap();
        assert_eq!(
            copy_runtime.sessions[copied_applet_index]
                .unwrap().applet_resource_shared_memory_object_id,
            Some(shared_memory_object_id),
        );
        assert!(source_process.handle_object(applet_handle).is_ok());

        // A second alias moves to a different process. The move must consume
        // only that sender alias; the original copied source handle remains live.
        let moved_source_handle = source_process.duplicate_handle(applet_handle).unwrap();
        let move_transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &source_sync, &[], &[moved_source_handle],
        ).unwrap();
        let mut move_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut move_descriptor, 4, 1 << 31);
        write_u32(&mut move_descriptor, 8, 1 << 5);
        write_u32(&mut move_descriptor, 12, moved_source_handle);
        let moved = import_ipc_handle_transfers(
            &mut move_runtime,
            &mut move_process,
            Some(&mut move_sync),
            &mut move_descriptor,
            &move_transfers,
            true,
        ).unwrap();
        let moved_applet_handle = moved[0];
        source_process.close_handle(moved_source_handle).unwrap();
        source_runtime.prune_orphaned_sessions(&mut source_process);
        assert!(source_process.handle_object(moved_source_handle).is_err());
        assert!(source_process.handle_object(applet_handle).is_ok());

        // GetSharedMemory on both transferred sessions must return aliases to
        // the same kernel-owned HID pages, not a receiver-local replacement.
        let source_shared_handle = source_runtime.insert_shared_memory_handle_for_object(
            &mut source_process, shared_memory_object_id,
        ).unwrap();
        let copy_shared_handle = copy_runtime.insert_shared_memory_handle_for_object(
            &mut copy_process, shared_memory_object_id,
        ).unwrap();
        let move_shared_handle = move_runtime.insert_shared_memory_handle_for_object(
            &mut move_process, shared_memory_object_id,
        ).unwrap();
        let source_backing = match source_runtime.export_shared_memory_handle(
            &source_process, source_shared_handle,
        ).unwrap() {
            SmServiceHandleTransferObject::SharedMemory { object_id, backing } => {
                assert_eq!(object_id, shared_memory_object_id);
                backing
            }
            _ => panic!("source AppletResource must expose HID shared memory"),
        };
        for (runtime, process, handle) in [
            (&copy_runtime, &copy_process, copy_shared_handle),
            (&move_runtime, &move_process, move_shared_handle),
        ] {
            let transfer = runtime.export_shared_memory_handle(process, handle).unwrap();
            match transfer {
                SmServiceHandleTransferObject::SharedMemory { object_id, backing } => {
                    assert_eq!(object_id, shared_memory_object_id);
                    assert!(source_backing.same_backing(&backing));
                }
                _ => panic!("transferred AppletResource must retain HID shared memory"),
            }
        }
        assert!(move_process.handle_object(moved_applet_handle).is_ok());
    }

    #[test]
    fn applet_resource_session_import_failure_rolls_back_session_and_hid_backing() {
        let mut source_process = ready_process_for_shared_memory_transfer_tests(0xA493);
        let mut target_process = ready_process_for_shared_memory_transfer_tests(0xA494);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut target_runtime = GuestIpcRuntime::new();
        let source_sync = GuestSyncRuntime::new();
        let mut target_sync = GuestSyncRuntime::new();
        let mut source_gpu_map = GuestGpuMemoryMap::new();
        let mut source_maxwell = MaxwellCommandProcessorState::new();

        let (_, hid_session_handle) = source_runtime.insert_session(
            &mut source_process, IpcServiceKind::Hid,
        ).unwrap();
        let hid_session_index = source_runtime.session_index_for_handle(
            &source_process, hid_session_handle,
        ).unwrap();
        let create_reply = source_runtime.dispatch_cmif(
            &mut source_process,
            hid_session_index,
            &cmif_request(0, &[0; 8]),
            &mut GuestSyncRuntime::new(),
            &mut source_gpu_map,
            &mut source_maxwell,
        ).unwrap();
        let (applet_handle, _) = create_reply.output_handle.unwrap();
        let transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &source_sync, &[applet_handle], &[],
        ).unwrap();
        let mut all_transfers = Vec::new();
        all_transfers.try_reserve_exact(2).unwrap();
        all_transfers.push(SmServiceHandleTransfer {
            handle_index: 0,
            move_handle: false,
            source_handle: applet_handle,
            object: match transfers.into_iter().next().unwrap().object {
                object @ SmServiceHandleTransferObject::AppletResourceSession { .. } => object,
                _ => panic!("expected AppletResource session transfer"),
            },
        });
        all_transfers.push(SmServiceHandleTransfer {
            handle_index: 1,
            move_handle: false,
            source_handle: applet_handle,
            object: SmServiceHandleTransferObject::ServicePort {
                port_object_id: 0xA49401,
            },
        });

        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut request, 4, 1 << 31);
        write_u32(&mut request, 8, 2 << 1);
        write_u32(&mut request, 12, applet_handle);
        write_u32(&mut request, 16, applet_handle);
        assert_eq!(
            import_ipc_handle_transfers(
                &mut target_runtime,
                &mut target_process,
                Some(&mut target_sync),
                &mut request,
                &all_transfers,
                false,
            ),
            Err(GuestSyncSvcResult::InvalidHandle),
        );
        assert_eq!(target_process.handle_count(), 0);
        assert!(target_runtime.sessions.iter().all(Option::is_none));
        assert!(target_runtime.imported_shared_memories.is_empty());
    }

    #[test]
    fn hid_domain_session_transfer_preserves_applet_resource_object_ids_and_backing() {
        let mut source_process = ready_process_for_shared_memory_transfer_tests(0xA495);
        let mut copy_process = ready_process_for_shared_memory_transfer_tests(0xA496);
        let mut move_process = ready_process_for_shared_memory_transfer_tests(0xA497);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut copy_runtime = GuestIpcRuntime::new();
        let mut move_runtime = GuestIpcRuntime::new();
        let source_sync = GuestSyncRuntime::new();
        let mut copy_sync = GuestSyncRuntime::new();
        let mut move_sync = GuestSyncRuntime::new();

        let (session_object_id, source_handle) =
            source_runtime.insert_session(&mut source_process, IpcServiceKind::Hid).unwrap();
        let shared_memory_object_id = source_runtime.ensure_hid_shared_memory().unwrap();
        let domain_object_id = {
            let session = source_runtime.sessions.iter_mut().flatten()
                .find(|session| session.object_id == session_object_id).unwrap();
            session.domain = true;
            session.applet_resource_shared_memory_object_id = Some(shared_memory_object_id);
            session.add_domain_object(IpcServiceKind::AppletResource).unwrap()
        };
        let source_backing = source_runtime.hid_shared_memory.as_ref().unwrap()
            .export_shared_region().unwrap();

        // Transfer the complete domain session; the receiver must retain the
        // same child object ID and the same pinned HID shared-memory backing.
        let copy_transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &source_sync, &[source_handle], &[],
        ).unwrap();
        assert!(matches!(
            copy_transfers.first().map(|transfer| &transfer.object),
            Some(SmServiceHandleTransferObject::BuiltinHidSession { .. }),
        ));
        let mut copy_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut copy_descriptor, 4, 1 << 31);
        write_u32(&mut copy_descriptor, 8, 1 << 1);
        write_u32(&mut copy_descriptor, 12, source_handle);
        let copied = import_ipc_handle_transfers(
            &mut copy_runtime, &mut copy_process, Some(&mut copy_sync),
            &mut copy_descriptor, &copy_transfers, true,
        ).unwrap();
        let copied_handle = copied[0];
        let copied_index = copy_runtime.session_index_for_handle(
            &copy_process, copied_handle,
        ).unwrap();
        let copied_session = copy_runtime.sessions[copied_index].unwrap();
        assert!(copied_session.domain);
        assert_eq!(
            copied_session.service_for_domain_object(domain_object_id),
            Some(IpcServiceKind::AppletResource),
        );
        assert_eq!(
            copied_session.applet_resource_shared_memory_object_id,
            Some(shared_memory_object_id),
        );
        assert!(copy_runtime.imported_shared_memories.iter()
            .any(|shared| shared.object_id() == shared_memory_object_id));

        // CopyFromCurrentDomain creates a detached AppletResource session that
        // still references the same HID shared-memory kernel object.
        let mut control = ParsedHipcMessage {
            message_type: HIPC_CMIF_CONTROL,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE + 4 + 8,
            has_pid: false,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        };
        write_u32(&mut control.raw, 0, CMIF_SFCI);
        write_u32(&mut control.raw, 8, 1); // CopyFromCurrentDomain.
        write_u32(&mut control.raw, CMIF_HEADER_SIZE, domain_object_id);
        let copy_reply = copy_runtime.dispatch_control(
            &mut copy_process, copied_handle, copied_index, &control,
        ).unwrap();
        let (applet_handle, is_copy) = copy_reply.output_handle.unwrap();
        assert!(!is_copy);
        let applet_index = copy_runtime.session_index_for_handle(
            &copy_process, applet_handle,
        ).unwrap();
        assert_eq!(
            copy_runtime.sessions[applet_index]
                .unwrap().applet_resource_shared_memory_object_id,
            Some(shared_memory_object_id),
        );
        let shared_handle = copy_runtime.insert_shared_memory_handle_for_object(
            &mut copy_process, shared_memory_object_id,
        ).unwrap();
        let transferred_backing = match copy_runtime.export_shared_memory_handle(
            &copy_process, shared_handle,
        ).unwrap() {
            SmServiceHandleTransferObject::SharedMemory { backing, .. } => backing,
            _ => panic!("domain AppletResource must retain a HID shared-memory handle"),
        };
        assert!(source_backing.same_backing(&transferred_backing));

        // Move a second alias of the same domain session to a third process.
        let moved_source_handle = source_process.duplicate_handle(source_handle).unwrap();
        let move_transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &source_sync, &[], &[moved_source_handle],
        ).unwrap();
        let mut move_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut move_descriptor, 4, 1 << 31);
        write_u32(&mut move_descriptor, 8, 1 << 5);
        write_u32(&mut move_descriptor, 12, moved_source_handle);
        let moved = import_ipc_handle_transfers(
            &mut move_runtime, &mut move_process, Some(&mut move_sync),
            &mut move_descriptor, &move_transfers, true,
        ).unwrap();
        source_process.close_handle(moved_source_handle).unwrap();
        source_runtime.prune_orphaned_sessions(&mut source_process);
        assert!(source_process.handle_object(source_handle).is_ok());
        let moved_index = move_runtime.session_index_for_handle(
            &move_process, moved[0],
        ).unwrap();
        assert_eq!(
            move_runtime.sessions[moved_index]
                .unwrap().service_for_domain_object(domain_object_id),
            Some(IpcServiceKind::AppletResource),
        );
    }

    #[test]
    fn hid_domain_session_import_failure_rolls_back_session_and_backing() {
        let mut source_process = ready_process_for_shared_memory_transfer_tests(0xA498);
        let mut target_process = ready_process_for_shared_memory_transfer_tests(0xA499);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut target_runtime = GuestIpcRuntime::new();
        let source_sync = GuestSyncRuntime::new();
        let mut target_sync = GuestSyncRuntime::new();

        let (session_object_id, source_handle) =
            source_runtime.insert_session(&mut source_process, IpcServiceKind::Hid).unwrap();
        let shared_memory_object_id = source_runtime.ensure_hid_shared_memory().unwrap();
        {
            let session = source_runtime.sessions.iter_mut().flatten()
                .find(|session| session.object_id == session_object_id).unwrap();
            session.domain = true;
            session.applet_resource_shared_memory_object_id = Some(shared_memory_object_id);
            session.add_domain_object(IpcServiceKind::AppletResource).unwrap();
        }
        let transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &source_sync, &[source_handle], &[],
        ).unwrap();
        let mut all_transfers = Vec::new();
        all_transfers.try_reserve_exact(2).unwrap();
        all_transfers.push(transfers.into_iter().next().unwrap());
        all_transfers.push(SmServiceHandleTransfer {
            handle_index: 1,
            move_handle: false,
            source_handle,
            object: SmServiceHandleTransferObject::ServicePort {
                port_object_id: 0xA49901,
            },
        });
        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut request, 4, 1 << 31);
        write_u32(&mut request, 8, 2 << 1);
        write_u32(&mut request, 12, source_handle);
        write_u32(&mut request, 16, source_handle);
        assert_eq!(
            import_ipc_handle_transfers(
                &mut target_runtime, &mut target_process, Some(&mut target_sync),
                &mut request, &all_transfers, false,
            ),
            Err(GuestSyncSvcResult::InvalidHandle),
        );
        assert_eq!(target_process.handle_count(), 0);
        assert!(target_runtime.sessions.iter().all(Option::is_none));
        assert!(target_runtime.imported_shared_memories.is_empty());
    }

    #[test]
    fn delegated_service_port_move_preserves_owner_registration() {
        let mut owner_process = ready_process_for_control_tests_with_id(0xA49A);
        let mut worker_process = ready_process_for_control_tests_with_id(0xA49B);
        let mut receiver_process = ready_process_for_control_tests_with_id(0xA49C);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut worker_runtime = GuestIpcRuntime::new();
        let mut receiver_runtime = GuestIpcRuntime::new();
        let owner_sync = GuestSyncRuntime::new();
        let mut worker_sync = GuestSyncRuntime::new();
        let mut receiver_sync = GuestSyncRuntime::new();

        let (_, sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let sm_index = owner_runtime.session_index_for_handle(&owner_process, sm_handle).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, sm_index);
        let name = *b"portmove";
        let owner_port = owner_runtime.register_sm_service(
            &mut owner_process, sm_index, name, 1, false,
        ).unwrap();
        let port_object_id = match owner_process.handle_object(owner_port).unwrap() {
            GuestHandleObject::ServicePort { object_id } => object_id,
            _ => unreachable!(),
        };

        let copy = capture_ipc_handle_values(
            &owner_runtime, &owner_process, &owner_sync, &[owner_port], &[],
        ).unwrap();
        let mut copy_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut copy_descriptor, 4, 1 << 31);
        write_u32(&mut copy_descriptor, 8, 1 << 1);
        write_u32(&mut copy_descriptor, 12, owner_port);
        let copied = import_ipc_handle_transfers(
            &mut worker_runtime, &mut worker_process, Some(&mut worker_sync),
            &mut copy_descriptor, &copy, true,
        ).unwrap();
        let worker_port = copied[0];

        // The registration anchor is not transferable. A delegated alias can
        // move onward without changing SM registration ownership.
        assert!(capture_ipc_handle_values(
            &owner_runtime, &owner_process, &owner_sync, &[], &[owner_port],
        ).is_ok());
        let moved_source = worker_process.duplicate_handle(worker_port).unwrap();
        let move_transfers = capture_ipc_handle_values(
            &worker_runtime, &worker_process, &worker_sync, &[], &[moved_source],
        ).unwrap();
        let mut move_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut move_descriptor, 4, 1 << 31);
        write_u32(&mut move_descriptor, 8, 1 << 5);
        write_u32(&mut move_descriptor, 12, moved_source);
        let moved = import_ipc_handle_transfers(
            &mut receiver_runtime, &mut receiver_process, Some(&mut receiver_sync),
            &mut move_descriptor, &move_transfers, true,
        ).unwrap();
        assert_eq!(
            receiver_process.handle_object(moved[0]),
            Ok(GuestHandleObject::ServicePort { object_id: port_object_id }),
        );
        worker_process.close_handle(moved_source).unwrap();
        assert!(worker_process.handle_object(worker_port).is_ok());
        assert!(sm_service_port_is_live(port_object_id));
        assert!(owner_process.handle_object(owner_port).is_ok());

        owner_runtime.unregister_sm_service(&mut owner_process, sm_index, name);
        assert!(!sm_service_port_is_live(port_object_id));
        receiver_process.close_handle(moved[0]).unwrap();
        worker_process.close_handle(worker_port).unwrap();
        owner_runtime.release_process_services(&mut owner_process);
        worker_runtime.release_process_services(&mut worker_process);
        receiver_runtime.release_process_services(&mut receiver_process);
    }

    #[test]
    fn pristine_nvdrv_session_moves_to_receiver_without_retargeting_live_driver_state() {
        let mut source_process = ready_process_for_shared_memory_transfer_tests(0xA49D);
        let mut target_process = ready_process_for_shared_memory_transfer_tests(0xA49E);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut target_runtime = GuestIpcRuntime::new();
        let source_sync = GuestSyncRuntime::new();
        let mut target_sync = GuestSyncRuntime::new();

        let (session_object_id, source_handle) =
            source_runtime.insert_session(&mut source_process, IpcServiceKind::NvDrv).unwrap();
        assert_eq!(source_runtime.nvdrv_open_file_count(), 0);
        assert!(source_runtime.nvdrv.initialization().is_none());

        assert!(matches!(
            capture_ipc_handle_values(
                &source_runtime, &source_process, &source_sync, &[source_handle], &[],
            ),
            Err(GuestSyncSvcResult::InvalidHandle),
        ));
        let transfers = capture_ipc_handle_values(
            &source_runtime, &source_process, &source_sync, &[], &[source_handle],
        ).unwrap();
        assert!(matches!(
            transfers.first().map(|transfer| &transfer.object),
            Some(SmServiceHandleTransferObject::BuiltinNvDrvSession(_)),
        ));

        let mut descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut descriptor, 4, 1 << 31);
        write_u32(&mut descriptor, 8, 1 << 5);
        write_u32(&mut descriptor, 12, source_handle);
        let imported = import_ipc_handle_transfers(
            &mut target_runtime, &mut target_process, Some(&mut target_sync),
            &mut descriptor, &transfers, true,
        ).unwrap();
        let target_handle = imported[0];
        assert_eq!(
            target_process.handle_object(target_handle),
            Ok(GuestHandleObject::Session { object_id: session_object_id }),
        );

        source_process.close_handle(source_handle).unwrap();
        source_runtime.prune_orphaned_sessions(&mut source_process);
        assert!(source_process.handle_object(source_handle).is_err());
        assert!(!source_runtime.sessions.iter().flatten()
            .any(|session| session.object_id == session_object_id));
        assert!(target_runtime.session_index_for_handle(
            &target_process, target_handle,
        ).is_ok());

        // The receiver receives a fresh manager, not process-owned descriptors.
        let fd = target_runtime.nvdrv_open(NvDrvDevice::NvMap).unwrap();
        assert_ne!(fd, 0);
        assert_eq!(target_runtime.nvdrv_open_file_count(), 1);
        assert_eq!(source_runtime.nvdrv_open_file_count(), 0);
    }

    #[test]
    fn unregistered_sm_root_session_copies_and_moves_before_client_registration() {
        let mut source = ready_process_for_control_tests_with_id(0xA4A0);
        let mut copy_target = ready_process_for_control_tests_with_id(0xA4A1);
        let mut move_target = ready_process_for_control_tests_with_id(0xA4A2);
        let mut source_runtime = GuestIpcRuntime::new();
        let mut copy_runtime = GuestIpcRuntime::new();
        let mut move_runtime = GuestIpcRuntime::new();
        let source_sync = GuestSyncRuntime::new();
        let mut copy_sync = GuestSyncRuntime::new();
        let mut move_sync = GuestSyncRuntime::new();

        let (object_id, source_handle) =
            source_runtime.insert_session(&mut source, IpcServiceKind::Sm).unwrap();
        let transfers = capture_ipc_handle_values(
            &source_runtime, &source, &source_sync, &[source_handle], &[],
        ).unwrap();
        assert!(matches!(
            transfers.first().map(|transfer| &transfer.object),
            Some(SmServiceHandleTransferObject::BuiltinSmSession(_)),
        ));
        let mut copy_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut copy_descriptor, 4, 1 << 31);
        write_u32(&mut copy_descriptor, 8, 1 << 1);
        write_u32(&mut copy_descriptor, 12, source_handle);
        let copied = import_ipc_handle_transfers(
            &mut copy_runtime, &mut copy_target, Some(&mut copy_sync),
            &mut copy_descriptor, &transfers, true,
        ).unwrap();
        assert_eq!(
            copy_target.handle_object(copied[0]),
            Ok(GuestHandleObject::Session { object_id }),
        );
        let copy_index = copy_runtime.session_index_for_handle(&copy_target, copied[0]).unwrap();
        copy_runtime.register_sm_client(&copy_target, copy_index).unwrap();
        assert!(copy_runtime.sm_client_is_registered(&copy_target, copy_index));
        assert!(source.handle_object(source_handle).is_ok());

        let moved_source = source.duplicate_handle(source_handle).unwrap();
        let move_transfers = capture_ipc_handle_values(
            &source_runtime, &source, &source_sync, &[], &[moved_source],
        ).unwrap();
        let mut move_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut move_descriptor, 4, 1 << 31);
        write_u32(&mut move_descriptor, 8, 1 << 5);
        write_u32(&mut move_descriptor, 12, moved_source);
        let moved = import_ipc_handle_transfers(
            &mut move_runtime, &mut move_target, Some(&mut move_sync),
            &mut move_descriptor, &move_transfers, true,
        ).unwrap();
        source.close_handle(moved_source).unwrap();
        source_runtime.prune_orphaned_sessions(&mut source);
        assert!(source.handle_object(source_handle).is_ok());
        let move_index = move_runtime.session_index_for_handle(&move_target, moved[0]).unwrap();
        move_runtime.register_sm_client(&move_target, move_index).unwrap();
        assert!(move_runtime.sm_client_is_registered(&move_target, move_index));
    }

    #[test]
    fn sm_root_session_transfer_is_rejected_after_process_registration() {
        let mut source = ready_process_for_control_tests_with_id(0xA4A3);
        let mut runtime = GuestIpcRuntime::new();
        let sync = GuestSyncRuntime::new();
        let (_, handle) = runtime.insert_session(&mut source, IpcServiceKind::Sm).unwrap();
        let index = runtime.session_index_for_handle(&source, handle).unwrap();
        runtime.register_sm_client(&source, index).unwrap();
        assert!(matches!(
            capture_ipc_handle_values(&runtime, &source, &sync, &[handle], &[]),
            Err(GuestSyncSvcResult::InvalidHandle),
        ));
    }

    #[test]
    fn create_shared_memory_svc_allocates_sparse_backing_and_selects_owner_permissions() {
        let mut process = ready_process_for_shared_memory_transfer_tests(0xA4A4);
        let target = ready_process_for_shared_memory_transfer_tests(0xA4A5);
        let mut runtime = GuestIpcRuntime::new();
        process.address_space_mut().unwrap()
            .map(0x20_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let context = GuestSvcContext {
            x: [0x20_000, (PAGE_SIZE * 2) as u64, 3, 1, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        assert_eq!(runtime.create_kernel_shared_memory(&mut process, &context), 0);
        let mut out = [0u8; 4];
        process.address_space().unwrap().read(0x20_000, &mut out).unwrap();
        let handle = u32::from_le_bytes(out);
        let GuestHandleObject::SharedMemory { object_id } = process.handle_object(handle).unwrap()
        else { panic!("CreateSharedMemory must return KSharedMemory"); };
        let shared = runtime.kernel_shared_memories.iter()
            .find(|shared| shared.object_id() == object_id).unwrap();
        assert_eq!(shared.permission_for_process(
            process.address_space_owner_process_id(), process.process_object_generation(),
        ), Ok(3));
        assert_eq!(shared.permission_for_process(
            target.address_space_owner_process_id(), target.process_object_generation(),
        ), Ok(1));

        let fail_write = GuestSvcContext {
            x: [0x30_000, (PAGE_SIZE * 2) as u64, 1, 1, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        assert_eq!(
            runtime.create_kernel_shared_memory(&mut process, &fail_write),
            HorizonMemorySvcResult::InvalidAddress as u32,
        );
        assert_eq!(
            process.handle_object_reference_count(GuestHandleObject::SharedMemory { object_id }),
            1,
        );
    }

    #[test]
    fn close_handle_svc_releases_shared_memory_alias_and_kernel_object() {
        let mut process = ready_process_for_shared_memory_transfer_tests(0xA4A6);
        let mut runtime = GuestIpcRuntime::new();
        let handle = runtime.create_shared_memory_object(
            &mut process, PAGE_SIZE, 3, 1,
        ).unwrap();
        let object_id = match process.handle_object(handle).unwrap() {
            GuestHandleObject::SharedMemory { object_id } => object_id,
            _ => unreachable!(),
        };
        assert_eq!(runtime.kernel_shared_memories.len(), 1);
        let context = GuestSvcContext {
            x: [u64::from(handle), 0, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        assert_eq!(
            runtime.close_guest_handle(
                &mut process, &context, &mut GuestSyncRuntime::new(),
                &mut GuestGpuMemoryMap::new(), &mut MaxwellCommandProcessorState::new(),
            ),
            GuestSyncSvcResult::Success as u32,
        );
        assert!(process.handle_object(handle).is_err());
        assert!(runtime.kernel_shared_memories.iter()
            .all(|shared| shared.object_id() != object_id));
    }

    #[test]
    fn registered_session_handles_copy_and_move_between_processes() {
        let mut owner_process = ready_process_for_control_tests_with_id(0xA480);
        let mut client_process = ready_process_for_control_tests_with_id(0xA481);
        let mut copy_process = ready_process_for_control_tests_with_id(0xA482);
        let mut move_process = ready_process_for_control_tests_with_id(0xA483);
        let mut owner_runtime = GuestIpcRuntime::new();
        let mut client_runtime = GuestIpcRuntime::new();
        let mut copy_runtime = GuestIpcRuntime::new();
        let mut move_runtime = GuestIpcRuntime::new();

        let (_, owner_sm_handle) = owner_runtime.insert_session(
            &mut owner_process, IpcServiceKind::Sm,
        ).unwrap();
        let (_, client_sm_handle) = client_runtime.insert_session(
            &mut client_process, IpcServiceKind::Sm,
        ).unwrap();
        let owner_sm_index = owner_runtime.session_index_for_handle(
            &owner_process, owner_sm_handle,
        ).unwrap();
        let client_sm_index = client_runtime.session_index_for_handle(
            &client_process, client_sm_handle,
        ).unwrap();
        register_tipc_sm_client(&mut owner_runtime, &mut owner_process, owner_sm_index);
        register_tipc_sm_client(&mut client_runtime, &mut client_process, client_sm_index);

        let name = *b"sessxfer";
        let registration = sm_register_tipc_payload(name, 2, false);
        let registration_reply = owner_runtime.dispatch_tipc(
            &mut owner_process,
            owner_sm_index,
            &sm_tipc_request(2, &registration),
        ).unwrap();
        assert_eq!(read_u32(&registration_reply.raw, 0), Some(RESULT_SUCCESS as u32));
        let (port_handle, _) = registration_reply.output_handle.unwrap();

        let (result, client_handle) = client_runtime.get_sm_service_handle(
            &mut client_process, client_sm_index, name,
        );
        assert_eq!(result, RESULT_SUCCESS);
        let client_handle = client_handle.unwrap();
        let session_object_id = match client_process.handle_object(client_handle).unwrap() {
            GuestHandleObject::Session { object_id } => object_id,
            _ => panic!("GetService must return a session object"),
        };

        // Copy a registered client session into another process. Both process
        // runtimes retain a lease for the same connection endpoint.
        let no_sync = GuestSyncRuntime::new();
        let copy_transfers = capture_ipc_handle_values(
            &client_runtime, &client_process, &no_sync, &[client_handle], &[],
        ).unwrap();
        let mut copy_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut copy_descriptor, 4, 1 << 31);
        write_u32(&mut copy_descriptor, 8, 1 << 1);
        write_u32(&mut copy_descriptor, 12, client_handle);
        let mut copy_sync = GuestSyncRuntime::new();
        let copied_handles = import_ipc_handle_transfers(
            &mut copy_runtime,
            &mut copy_process,
            Some(&mut copy_sync),
            &mut copy_descriptor,
            &copy_transfers,
            true,
        ).unwrap();
        let copied_handle = copied_handles[0];
        assert_eq!(
            copy_process.handle_object(copied_handle),
            Ok(GuestHandleObject::Session { object_id: session_object_id }),
        );
        assert_eq!(
            copy_runtime.session_index_for_handle(&copy_process, copied_handle).unwrap(),
            copy_runtime.sessions.iter().position(|entry| {
                entry.is_some_and(|session| session.object_id == session_object_id)
            }).unwrap(),
        );
        assert!(client_runtime.session_index_for_handle(&client_process, client_handle).is_ok());

        // Move a second alias. The sender's moved handle is consumed, but the
        // copied source alias and both receiver leases keep the endpoint live.
        let moved_source_handle = client_process.duplicate_handle(client_handle).unwrap();
        let move_transfers = capture_ipc_handle_values(
            &client_runtime, &client_process, &no_sync, &[], &[moved_source_handle],
        ).unwrap();
        let mut move_descriptor = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut move_descriptor, 4, 1 << 31);
        write_u32(&mut move_descriptor, 8, 1 << 5);
        write_u32(&mut move_descriptor, 12, moved_source_handle);
        let mut move_sync = GuestSyncRuntime::new();
        let moved_handles = import_ipc_handle_transfers(
            &mut move_runtime,
            &mut move_process,
            Some(&mut move_sync),
            &mut move_descriptor,
            &move_transfers,
            true,
        ).unwrap();
        assert_eq!(
            move_process.handle_object(moved_handles[0]),
            Ok(GuestHandleObject::Session { object_id: session_object_id }),
        );
        client_process.close_handle(moved_source_handle).unwrap();
        client_runtime.prune_orphaned_sessions(&mut client_process);
        assert!(client_process.handle_object(moved_source_handle).is_err());
        assert!(client_runtime.session_index_for_handle(&client_process, client_handle).is_ok());

        // The copied and moved aliases both resolve to the same still-live
        // connection, not merely to a valid numeric guest handle.
        let copy_session_index = copy_runtime.session_index_for_handle(
            &copy_process, copied_handle,
        ).unwrap();
        let move_session_index = move_runtime.session_index_for_handle(
            &move_process, moved_handles[0],
        ).unwrap();
        assert_eq!(
            copy_runtime.sessions[copy_session_index]
                .as_ref().and_then(|session| session.registered_service_connection_id),
            move_runtime.sessions[move_session_index]
                .as_ref().and_then(|session| session.registered_service_connection_id),
        );
        assert!(sm_service_port_is_live(match owner_process.handle_object(port_handle).unwrap() {
            GuestHandleObject::ServicePort { object_id } => object_id,
            _ => unreachable!(),
        }));

        // Do not leak the process-global SM registration or connection leases
        // into later tests. Receiver aliases are released before the client,
        // and the owner runtime is released last so it revokes the registration.
        move_runtime.release_process_services(&mut move_process);
        copy_runtime.release_process_services(&mut copy_process);
        client_runtime.release_process_services(&mut client_process);
        owner_runtime.release_process_services(&mut owner_process);
    }

}

/// Module-level core-initialization ABI guard.
pub fn abi_self_check() -> bool {
    GuestIpcRuntime::abi_self_check()
}

#[cfg(test)]
mod fsp_ipc_tests {
    use super::*;
    use crate::fsp_srv::FspMemoryBackend;
    use crate::guest_memory::{GuestMemory, Permissions};
    use std::sync::Arc;

    fn empty_request() -> ParsedHipcMessage {
        ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: 0,
            has_pid: false,
            process_id: None,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
            exchange_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            exchange_count: 0,
            receive_static_mode: 0,
            receive_static_buffers: [GuestIpcReceiveStatic::default(); MAXIMUM_RECEIVE_STATIC_BUFFERS],
            receive_static_count: 0,
        }
    }

    fn process_with_memory() -> GuestProcessSession {
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        memory.map(0x10_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x1234).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process
    }

    fn write_memory(process: &mut GuestProcessSession, address: u64, bytes: &[u8]) {
        process.address_space_mut().unwrap().write(address, bytes).unwrap();
    }

    fn read_memory(process: &GuestProcessSession, address: u64, size: usize) -> Vec<u8> {
        let mut bytes = vec![0; size];
        process.address_space().unwrap().read(address, &mut bytes).unwrap();
        bytes
    }

    struct FspRangeOnlyBackend {
        file_size: u64,
    }

    impl FspReadOnlyBackend for FspRangeOnlyBackend {
        fn entry_type(
            &self,
            path: &str,
        ) -> Result<crate::fsp_srv::FspEntryType, crate::fsp_srv::FspError> {
            if path == "large.bin" {
                Ok(crate::fsp_srv::FspEntryType::File)
            } else {
                Err(crate::fsp_srv::FspError::NotFound)
            }
        }

        fn read_file(
            &self,
            _path: &str,
            _maximum_bytes: u64,
        ) -> Result<Arc<[u8]>, crate::fsp_srv::FspError> {
            Err(crate::fsp_srv::FspError::FileTooLarge)
        }

        fn file_size(&self, path: &str) -> Result<u64, crate::fsp_srv::FspError> {
            if path == "large.bin" {
                Ok(self.file_size)
            } else {
                Err(crate::fsp_srv::FspError::NotFound)
            }
        }

        fn read_file_range(
            &self,
            path: &str,
            offset: u64,
            maximum_bytes: u64,
        ) -> Result<Vec<u8>, crate::fsp_srv::FspError> {
            if path != "large.bin" {
                return Err(crate::fsp_srv::FspError::NotFound);
            }
            if offset > self.file_size {
                return Err(crate::fsp_srv::FspError::InvalidOffset);
            }
            let count = usize::try_from(maximum_bytes.min(self.file_size - offset))
                .map_err(|_| crate::fsp_srv::FspError::FileTooLarge)?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(count)
                .map_err(|_| crate::fsp_srv::FspError::AllocationFailure)?;
            bytes.resize(count, 0x5a);
            Ok(bytes)
        }

        fn read_directory(
            &self,
            _path: &str,
        ) -> Result<Vec<FspDirectoryEntry>, crate::fsp_srv::FspError> {
            Err(crate::fsp_srv::FspError::NotDirectory)
        }
    }

    #[test]
    fn fsp_file_reads_bounded_ranges_without_materializing_large_files() {
        let file_size = 128 * 1024 * 1024u64;
        let backend: Arc<dyn FspReadOnlyBackend> =
            Arc::new(FspRangeOnlyBackend { file_size });
        let mut ipc = GuestIpcRuntime::new();
        ipc.mount_read_only_fsp_filesystem(backend).unwrap();
        let mut process = process_with_memory();
        let (_, proxy_handle) =
            ipc.insert_session(&mut process, IpcServiceKind::FspProxy).unwrap();
        let proxy_index = ipc.session_index_for_handle(&process, proxy_handle).unwrap();
        let proxy_session = ipc.sessions[proxy_index].unwrap();

        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut domain_ids = [0u32; 1];
        let mut domain_count = 0usize;
        let mut output_handle = None;
        let mut result = RESULT_SUCCESS;
        ipc.dispatch_fsp_cmif(
            &mut process, proxy_index, proxy_session, IpcServiceKind::FspProxy,
            false, 0, &empty_request(), 2, &[],
            &mut body, &mut body_len, &mut domain_ids, &mut domain_count,
            &mut output_handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        let filesystem_handle = output_handle.unwrap().0;
        let filesystem_index = ipc.session_index_for_handle(&process, filesystem_handle).unwrap();
        let filesystem_session = ipc.sessions[filesystem_index].unwrap();

        write_memory(&mut process, 0x10_000, b"large.bin\0");
        let mut path_request = empty_request();
        path_request.pointer_count = 1;
        path_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            address: 0x10_000, index: 0, size: 10,
        };
        result = RESULT_SUCCESS;
        ipc.dispatch_fsp_cmif(
            &mut process, filesystem_index, filesystem_session, IpcServiceKind::FspFileSystem,
            false, 0, &path_request, 8, &1u32.to_le_bytes(),
            &mut body, &mut body_len, &mut domain_ids, &mut domain_count,
            &mut output_handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        let file_handle = output_handle.unwrap().0;
        let file_index = ipc.session_index_for_handle(&process, file_handle).unwrap();
        let file_session = ipc.sessions[file_index].unwrap();

        result = RESULT_SUCCESS;
        ipc.dispatch_fsp_cmif(
            &mut process, file_index, file_session, IpcServiceKind::FspFile,
            false, 0, &empty_request(), 4, &[],
            &mut body, &mut body_len, &mut domain_ids, &mut domain_count,
            &mut output_handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(read_u64(&body, 0), Some(file_size));

        let mut read_request = empty_request();
        read_request.receive_count = 1;
        read_request.receive_buffers[0] = GuestIpcMappedBuffer { address: 0x10_100, size: 8 };
        let mut read_payload = [0u8; 20];
        write_u64(&mut read_payload, 0, file_size - 3);
        write_u64(&mut read_payload, 8, 8);
        write_u32(&mut read_payload, 16, 0);
        result = RESULT_SUCCESS;
        ipc.dispatch_fsp_cmif(
            &mut process, file_index, file_session, IpcServiceKind::FspFile,
            false, 0, &read_request, 0, &read_payload,
            &mut body, &mut body_len, &mut domain_ids, &mut domain_count,
            &mut output_handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(read_u64(&body, 0), Some(3));
        assert_eq!(read_memory(&process, 0x10_100, 3), vec![0x5a; 3]);
    }

    #[test]
    fn sm_name_resolves_fsp_srv_only_with_exact_eight_byte_name() {
        assert_eq!(builtin_service_for_name(b"fsp-srv\0"), Some(IpcServiceKind::FspProxy));
        assert_eq!(builtin_service_for_name(b"aoc:u\0\0\0"), Some(IpcServiceKind::AocManager));
        assert_eq!(builtin_service_for_name(b"fsp-srv "), None);
    }

    #[test]
    fn aoc_u_counts_and_lists_selected_add_on_indices() {
        let application_id = 0x0100_0000_0000_0000u64;
        let mut ipc = GuestIpcRuntime::new();
        let mut backend = FspMemoryBackend::new();
        backend.insert_file("dlc.bin", Arc::<[u8]>::from(&b"dlc"[..])).unwrap();
        let backend: Arc<dyn FspReadOnlyBackend> = Arc::new(backend);
        let mut second_backend = FspMemoryBackend::new();
        second_backend.insert_file("dlc2.bin", Arc::<[u8]>::from(&b"dlc2"[..])).unwrap();
        ipc.mount_add_on_content_filesystems(application_id, vec![2, 1], vec![
            (application_id + 0x1001, backend),
            (application_id + 0x1002, Arc::new(second_backend) as Arc<dyn FspReadOnlyBackend>),
        ]).unwrap();
        let mut process = process_with_memory();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut req = empty_request();
        req.has_pid = true;
        req.process_id = Some(0x1234);
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut handle = None;
        let mut result = RESULT_SUCCESS;

        let by_application_request = empty_request();
        ipc.dispatch_aoc_cmif(
            &mut process, &by_application_request, &mut sync_runtime, 0,
            &application_id.to_le_bytes(), &mut body, &mut body_len, &mut handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(read_u32(&body, 0), Some(2));

        let mut by_application_list_request = empty_request();
        by_application_list_request.receive_count = 1;
        by_application_list_request.receive_buffers[0] =
            GuestIpcMappedBuffer { address: 0x10_100, size: 8 };
        let mut by_application_list_payload = [0u8; 16];
        write_u32(&mut by_application_list_payload, 0, 0);
        write_u32(&mut by_application_list_payload, 4, 8);
        write_u64(&mut by_application_list_payload, 8, application_id);
        ipc.dispatch_aoc_cmif(
            &mut process, &by_application_list_request, &mut sync_runtime, 1,
            &by_application_list_payload, &mut body, &mut body_len, &mut handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(read_u32(&body, 0), Some(2));
        let by_application_list = read_memory(&process, 0x10_100, 8);
        assert_eq!(read_u32(&by_application_list, 0), Some(1));
        assert_eq!(read_u32(&by_application_list, 4), Some(2));

        ipc.dispatch_aoc_cmif(
            &mut process, &by_application_request, &mut sync_runtime, 4,
            &application_id.to_le_bytes(), &mut body, &mut body_len, &mut handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(read_u64(&body, 0), Some(application_id + 0x1000));

        ipc.dispatch_aoc_cmif(
            &mut process, &by_application_request, &mut sync_runtime, 9,
            &[], &mut body, &mut body_len, &mut handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(body_len, 8);
        assert_eq!(read_u64(&body, 0), Some(0));

        ipc.dispatch_aoc_cmif(&mut process, &req, &mut sync_runtime, 2, &application_id.to_le_bytes(),
            &mut body, &mut body_len, &mut handle, &mut result).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(read_u32(&body, 0), Some(2));

        let mut list_req = empty_request();
        list_req.has_pid = true;
        list_req.process_id = Some(0x1234);
        list_req.receive_count = 1;
        list_req.receive_buffers[0] = GuestIpcMappedBuffer { address: 0x10_100, size: 8 };
        let mut payload = [0u8; 16];
        write_u32(&mut payload, 0, 0);
        write_u32(&mut payload, 4, 8);
        write_u64(&mut payload, 8, application_id);
        result = RESULT_SUCCESS;
        ipc.dispatch_aoc_cmif(&mut process, &list_req, &mut sync_runtime, 3, &payload,
            &mut body, &mut body_len, &mut handle, &mut result).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        let list = read_memory(&process, 0x10_100, 8);
        assert_eq!(read_u32(&list, 0), Some(1));
        assert_eq!(read_u32(&list, 4), Some(2));

        // The exact end offset is a successful empty list.
        write_u32(&mut payload, 0, 2);
        result = RESULT_SUCCESS;
        ipc.dispatch_aoc_cmif(&mut process, &list_req, &mut sync_runtime, 3, &payload,
            &mut body, &mut body_len, &mut handle, &mut result).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(read_u32(&body, 0), Some(0));

        // An offset beyond the end is a distinct AOC error.
        write_u32(&mut payload, 0, 3);
        result = RESULT_SUCCESS;
        ipc.dispatch_aoc_cmif(&mut process, &list_req, &mut sync_runtime, 3, &payload,
            &mut body, &mut body_len, &mut handle, &mut result).unwrap();
        assert_eq!(result, RESULT_APPLICATION_RECORD_NOT_FOUND);

        // PID-bearing calls must address this process, not another process.
        let mut wrong_pid = req;
        wrong_pid.process_id = Some(0x5678);
        assert_eq!(
            ipc.dispatch_aoc_cmif(
                &mut process, &wrong_pid, &mut sync_runtime, 2, &application_id.to_le_bytes(),
                &mut body, &mut body_len, &mut handle, &mut result,
            ),
            Err(HorizonIpcError::InvalidHandle),
        );

        // Prepare succeeds for a selected index and returns the exact AOC
        // record-not-found result for an absent one.
        let mut prepare_payload = [0u8; 12];
        write_u32(&mut prepare_payload, 0, 1);
        write_u64(&mut prepare_payload, 4, application_id);
        result = RESULT_SUCCESS;
        ipc.dispatch_aoc_cmif(&mut process, &req, &mut sync_runtime, 7, &prepare_payload,
            &mut body, &mut body_len, &mut handle, &mut result).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        write_u32(&mut prepare_payload, 0, 9);
        result = RESULT_SUCCESS;
        ipc.dispatch_aoc_cmif(&mut process, &req, &mut sync_runtime, 7, &prepare_payload,
            &mut body, &mut body_len, &mut handle, &mut result).unwrap();
        assert_eq!(result, RESULT_APPLICATION_RECORD_NOT_FOUND);

        result = RESULT_SUCCESS;
        ipc.dispatch_aoc_cmif(&mut process, &req, &mut sync_runtime, 5, &application_id.to_le_bytes(),
            &mut body, &mut body_len, &mut handle, &mut result).unwrap();
        assert_eq!(read_u64(&body, 0), Some(application_id + 0x1000));

        let event_req = empty_request();
        let mut first_handle = None;
        result = RESULT_SUCCESS;
        ipc.dispatch_aoc_cmif(
            &mut process, &event_req, &mut sync_runtime, 8, &[],
            &mut body, &mut body_len, &mut first_handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert!(first_handle.is_some_and(|(_, is_copy)| is_copy));
        let first_handle = first_handle.unwrap().0;
        assert!(matches!(process.handle_object(first_handle), Ok(GuestHandleObject::Event { .. })));

        let mut second_handle = None;
        result = RESULT_SUCCESS;
        ipc.dispatch_aoc_cmif(
            &mut process, &event_req, &mut sync_runtime, 8, &[],
            &mut body, &mut body_len, &mut second_handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert!(second_handle.is_some_and(|(_, is_copy)| is_copy));
        assert_ne!(first_handle, second_handle.unwrap().0);

        let mut pid_event_req = empty_request();
        pid_event_req.has_pid = true;
        pid_event_req.process_id = Some(0x1234);
        let mut process_event_handle = None;
        result = RESULT_SUCCESS;
        ipc.dispatch_aoc_cmif(
            &mut process, &pid_event_req, &mut sync_runtime, 10, &[],
            &mut body, &mut body_len, &mut process_event_handle, &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert!(process_event_handle.is_some_and(|(_, is_copy)| is_copy));
    }

    #[test]
    fn fsp_proxy_opens_add_on_data_filesystem_by_program_id() {
        let application_id = 0x0100_0000_0000_0000u64;
        let dlc_title_id = application_id + 0x1001;
        let mut backend = FspMemoryBackend::new();
        backend.insert_file("dlc.bin", Arc::<[u8]>::from(&b"dlc"[..])).unwrap();
        let backend: Arc<dyn FspReadOnlyBackend> = Arc::new(backend);
        let mut ipc = GuestIpcRuntime::new();
        ipc.mount_add_on_content_filesystems(application_id, vec![1],
            vec![(dlc_title_id, backend)]).unwrap();
        let mut process = process_with_memory();
        let (_, proxy_handle) = ipc.insert_session(&mut process, IpcServiceKind::FspProxy).unwrap();
        let proxy_index = ipc.session_index_for_handle(&process, proxy_handle).unwrap();
        let proxy_session = ipc.sessions[proxy_index].unwrap();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut domain_ids = [0u32; 1];
        let mut domain_count = 0usize;
        let mut output_handle = None;
        let mut result = RESULT_SUCCESS;
        ipc.dispatch_fsp_cmif(&mut process, proxy_index, proxy_session, IpcServiceKind::FspProxy,
            false, 0, &empty_request(), 9, &dlc_title_id.to_le_bytes(),
            &mut body, &mut body_len, &mut domain_ids, &mut domain_count,
            &mut output_handle, &mut result).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        let fs_handle = output_handle.unwrap().0;
        let fs_index = ipc.session_index_for_handle(&process, fs_handle).unwrap();
        let fs_session = ipc.sessions[fs_index].unwrap();
        write_memory(&mut process, 0x10_000, b"dlc.bin\0");
        let mut path_req = empty_request();
        path_req.pointer_count = 1;
        path_req.pointer_buffers[0] = GuestIpcPointerBuffer { address: 0x10_000, index: 0, size: 8 };
        result = RESULT_SUCCESS;
        ipc.dispatch_fsp_cmif(&mut process, fs_index, fs_session, IpcServiceKind::FspFileSystem,
            false, 0, &path_req, 7, &[],
            &mut body, &mut body_len, &mut domain_ids, &mut domain_count,
            &mut output_handle, &mut result).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(read_u32(&body, 0), Some(0));
    }

    #[test]
    fn fsp_service_opens_read_only_file_and_reads_bounded_ranges() {
        let mut backend = FspMemoryBackend::new();
        backend.insert_file("romfs/data.bin", Arc::<[u8]>::from(&b"abcdef"[..])).unwrap();

        let mut ipc = GuestIpcRuntime::new();
        ipc.mount_read_only_fsp_filesystem(Arc::new(backend)).unwrap();

        let mut process = process_with_memory();
        write_memory(&mut process, 0x10_000, b"romfs/data.bin\0");
        let (_, proxy_handle) =
            ipc.insert_session(&mut process, IpcServiceKind::FspProxy).unwrap();
        let proxy_index = ipc.session_index_for_handle(&process, proxy_handle).unwrap();
        let proxy_session = ipc.sessions[proxy_index].unwrap();
        let mut body = [0u8; 24];
        let mut body_len = 0usize;
        let mut domain_ids = [0u32; 1];
        let mut domain_count = 0usize;
        let mut output_handle = None;
        let mut result = RESULT_SUCCESS;
        ipc.dispatch_fsp_cmif(
            &mut process,
            proxy_index,
            proxy_session,
            IpcServiceKind::FspProxy,
            false,
            0,
            &empty_request(),
            2,
            &[],
            &mut body,
            &mut body_len,
            &mut domain_ids,
            &mut domain_count,
            &mut output_handle,
            &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        let filesystem_handle = output_handle.unwrap().0;
        let filesystem_index = ipc.session_index_for_handle(&process, filesystem_handle).unwrap();
        let filesystem_session = ipc.sessions[filesystem_index].unwrap();

        let mut open_request = empty_request();
        open_request.pointer_count = 1;
        open_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            address: 0x10_000,
            index: 0,
            size: 14,
        };
        ipc.dispatch_fsp_cmif(
            &mut process,
            filesystem_index,
            filesystem_session,
            IpcServiceKind::FspFileSystem,
            false,
            0,
            &open_request,
            8,
            &1u32.to_le_bytes(),
            &mut body,
            &mut body_len,
            &mut domain_ids,
            &mut domain_count,
            &mut output_handle,
            &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(body_len, 0);
        assert_eq!(output_handle.map(|(_, moved)| moved), Some(false));
        let file_handle = output_handle.unwrap().0;
        let file_session_index = ipc.session_index_for_handle(&process, file_handle).unwrap();
        let file_session = ipc.sessions[file_session_index].unwrap();

        ipc.dispatch_fsp_cmif(
            &mut process,
            file_session_index,
            file_session,
            IpcServiceKind::FspFile,
            false,
            0,
            &empty_request(),
            4,
            &[],
            &mut body,
            &mut body_len,
            &mut domain_ids,
            &mut domain_count,
            &mut output_handle,
            &mut result,
        ).unwrap();
        assert_eq!(body_len, 8);
        assert_eq!(read_u64(&body, 0), Some(6));

        let mut read_request = empty_request();
        read_request.receive_count = 1;
        read_request.receive_buffers[0] = GuestIpcMappedBuffer {
            address: 0x10_100,
            size: 4,
        };
        let mut read_payload = [0u8; 20];
        write_u64(&mut read_payload, 0, 1);
        write_u64(&mut read_payload, 8, 4);
        write_u32(&mut read_payload, 16, 0);
        ipc.dispatch_fsp_cmif(
            &mut process,
            file_session_index,
            file_session,
            IpcServiceKind::FspFile,
            false,
            0,
            &read_request,
            0,
            &read_payload,
            &mut body,
            &mut body_len,
            &mut domain_ids,
            &mut domain_count,
            &mut output_handle,
            &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        assert_eq!(read_u64(&body, 0), Some(4));
        assert_eq!(read_memory(&process, 0x10_100, 4), b"bcde");

        // Open and enumerate a directory through a second FSP object. The
        // cursor advances only after the guest output buffer is written.
        write_memory(&mut process, 0x10_200, b"romfs\0");
        assert_eq!(read_memory(&process, 0x10_200, 6), b"romfs\0");
        assert_eq!(
            decode_fsp_path_buffer(&read_memory(&process, 0x10_200, 6)),
            Ok("romfs".to_owned()),
        );
        let mut open_directory_request = empty_request();
        open_directory_request.pointer_count = 1;
        open_directory_request.pointer_buffers[0] = GuestIpcPointerBuffer {
            address: 0x10_200,
            index: 0,
            size: 6,
        };
        ipc.dispatch_fsp_cmif(
            &mut process,
            filesystem_index,
            filesystem_session,
            IpcServiceKind::FspFileSystem,
            false,
            0,
            &open_directory_request,
            9,
            &3u32.to_le_bytes(),
            &mut body,
            &mut body_len,
            &mut domain_ids,
            &mut domain_count,
            &mut output_handle,
            &mut result,
        ).unwrap();
        assert_eq!(result, RESULT_SUCCESS);
        let directory_handle = output_handle.unwrap().0;
        let directory_index = ipc.session_index_for_handle(&process, directory_handle).unwrap();
        let directory_session = ipc.sessions[directory_index].unwrap();
        let mut directory_read_request = empty_request();
        directory_read_request.receive_count = 1;
        directory_read_request.receive_buffers[0] = GuestIpcMappedBuffer {
            address: 0x10_400,
            size: HORIZON_DIRECTORY_ENTRY_SIZE as u64,
        };
        for expected_count in [1u64, 0u64] {
            ipc.dispatch_fsp_cmif(
                &mut process,
                directory_index,
                directory_session,
                IpcServiceKind::FspDirectory,
                false,
                0,
                &directory_read_request,
                0,
                &[],
                &mut body,
                &mut body_len,
                &mut domain_ids,
                &mut domain_count,
                &mut output_handle,
                &mut result,
            ).unwrap();
            assert_eq!(result, RESULT_SUCCESS);
            assert_eq!(read_u64(&body, 0), Some(expected_count));
        }
        let directory_bytes = read_memory(&process, 0x10_400, HORIZON_DIRECTORY_ENTRY_SIZE);
        assert_eq!(&directory_bytes[..8], b"data.bin");
        assert_eq!(directory_bytes[0x304], 1);
        assert_eq!(read_u64(&directory_bytes, 0x308), Some(6));
    }

    #[test]
    fn fsp_runtime_rejects_duplicate_mount_and_unmounts_all_open_objects() {
        let mut backend = FspMemoryBackend::new();
        backend.insert_file("asset.bin", Arc::<[u8]>::from(&b"x"[..])).unwrap();
        let mut ipc = GuestIpcRuntime::new();
        ipc.mount_read_only_fsp_filesystem(Arc::new(backend.clone())).unwrap();
        assert_eq!(
            ipc.mount_read_only_fsp_filesystem(Arc::new(backend)),
            Err(HorizonIpcError::InvalidState),
        );
        ipc.fsp_objects.push(FspObjectEntry {
            session_object_id: 1,
            domain_object_id: 2,
            state: FspObjectState::File {
                backend: Arc::new(FspMemoryBackend::new()),
                file_handle: None,
                path: "asset.bin".to_owned(),
                file_size: 1,
            },
        });
        ipc.unmount_read_only_fsp_filesystem();
        assert!(ipc.fsp_backend.is_none());
        assert!(ipc.fsp_objects.is_empty());
    }
}

