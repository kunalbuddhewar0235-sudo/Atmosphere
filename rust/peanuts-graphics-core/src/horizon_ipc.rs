//! Bounded Horizon SM/HID/NvDrv IPC for an authenticated guest process.
//!
//! Synchronous HIPC/CMIF supports SM service lookup, the controller/touch HID
//! surface, and the implemented NvDrv device Open/Ioctl/Close/Ioctl2 subset.
//! Per-process NvDrv descriptors are owned by this same IPC runtime and share
//! the same memory/GPU command-state backend as Android's NativeActivity API.
//!
//! Selected SM TIPC and HIPC receive-list pointer transfers are implemented.
//! True deferred server scheduling, domain input-object transfer, Ioctl3, and
//! unsupported NvDrv device ioctls remain explicitly unsupported.
//! Transfer-memory SVC 0x51/0x52 aliases are backed by shared Rust-owned pages.

use crate::guest_handles::GuestHandleObject;
use crate::guest_gpu_memory_map::GuestGpuMemoryMap;
use crate::guest_memory::{GuestMemoryRegionIdentity, MemoryError, Permissions, PAGE_SIZE};
use crate::maxwell_command_processor::MaxwellCommandProcessorState;
use crate::guest_process::{GuestProcessError, GuestProcessSession};
use crate::guest_sync_abi::GuestSyncSvcResult;
use crate::guest_sync_runtime::GuestSyncRuntime;
use crate::hid_input::HidInputSnapshot;
use crate::hid_shared_memory::{HidSharedMemory, HidSharedMemoryError, HID_SHARED_MEMORY_SIZE};
use crate::horizon_svc::{
    GuestSvcContext, GuestSvcDisposition, GuestSvcResult, HorizonMemorySvcResult,
};
use crate::nvdrv::{
    NvDrvDevice, NvDrvError, NvDrvManager, NvDrvMemoryApi, NvDrvReply, NvResultCode,
    MAX_NVHOST_GPFIFO_INLINE_BYTES,
};
use crate::process_nvdrv_memory::ProcessNvDrvMemoryApi;
use crate::horizon_kernel::{KernelSessionObject, KernelSessionRequest};

const SVC_MAP_SHARED_MEMORY: u32 = 0x13;
const SVC_UNMAP_SHARED_MEMORY: u32 = 0x14;
const SVC_CREATE_TRANSFER_MEMORY: u32 = 0x15;
const SVC_MAP_TRANSFER_MEMORY: u32 = 0x51;
const SVC_UNMAP_TRANSFER_MEMORY: u32 = 0x52;
const CUR_PROCESS_HANDLE: u32 = 0xFFFF_8001;
const SVC_CONNECT_TO_NAMED_PORT: u32 = 0x1F;
const SVC_SEND_SYNC_REQUEST: u32 = 0x21;
const SVC_SEND_ASYNC_REQUEST_WITH_USER_BUFFER: u32 = 0x23;

const HIPC_CMIF_RESPONSE: u16 = 0;
const HIPC_CMIF_CLOSE_SESSION: u16 = 2;
const HIPC_CMIF_REQUEST: u16 = 4;
const HIPC_CMIF_CONTROL: u16 = 5;
const HIPC_CMIF_REQUEST_WITH_CONTEXT: u16 = 6;
const HIPC_CMIF_CONTROL_WITH_CONTEXT: u16 = 7;

const CMIF_SFCI: u32 = 0x4943_4653;
const CMIF_SFCO: u32 = 0x4F43_4653;

const MAXIMUM_SESSIONS: usize = 16;
const MAXIMUM_DOMAIN_OBJECTS: usize = 8;
const MAXIMUM_DOMAIN_INPUT_OBJECTS: usize = 8;
const MAXIMUM_RECEIVE_LIST_ENTRIES: usize = 11;
const MAXIMUM_POINTER_BUFFERS: usize = 4;
const MAXIMUM_MAPPED_BUFFERS: usize = 4;
const MAXIMUM_IPC_MAP_ALIAS_DESCRIPTORS: usize = MAXIMUM_MAPPED_BUFFERS * 3;
const MAXIMUM_COPY_HANDLES: usize = 4;
const MAXIMUM_MOVE_HANDLES: usize = 4;
const MAXIMUM_SUPPORTED_NPAD_IDS: usize = 9;
const MAXIMUM_NVDRV_IOCTL_BYTES: usize = 64;
const HIPC_MESSAGE_SIZE: usize = 0x100;
const MAXIMUM_ASYNC_IPC_BUFFER_SIZE: usize = 1024 * 1024;
const TLS_IPC_BUFFER_OFFSET: u64 = 0x80;
const CMIF_HEADER_SIZE: usize = 0x10;
const DOMAIN_HEADER_SIZE: usize = 0x10;
const POINTER_BUFFER_SIZE: u32 = 0x8000;

const RESULT_SUCCESS: u64 = 0;
const RESULT_NOT_SUPPORTED: u64 = GuestSyncSvcResult::InvalidState as u64;
const RESULT_TIPC_INVALID_METHOD: u32 = (10 << 9) | 35;
const RESULT_TIPC_REQUEST_DEFERRED: u32 = (100 << 9) | 35;
const RESULT_TIPC_INVALID_CLIENT: u32 = (2 << 9) | 21;
const RESULT_SM_INVALID_SERVICE_NAME: u32 = (6 << 9) | 21;
const RESULT_SM_INVALID_CLIENT: u32 = (2 << 9) | 21;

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
}

impl From<MemoryError> for HorizonIpcError {
    fn from(error: MemoryError) -> Self { Self::Memory(error) }
}

impl From<HidSharedMemoryError> for HorizonIpcError {
    fn from(error: HidSharedMemoryError) -> Self { Self::SharedMemory(error) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum IpcServiceKind {
    Sm = 0,
    Hid = 1,
    AppletResource = 2,
    NvDrv = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DomainObject {
    id: u32,
    service: IpcServiceKind,
}

#[derive(Clone, Copy)]
struct IpcSession {
    object_id: u64,
    kernel: KernelSessionObject,
    service: IpcServiceKind,
    domain: bool,
    next_domain_object_id: u32,
    domain_objects: [Option<DomainObject>; MAXIMUM_DOMAIN_OBJECTS],
    tipc_client_process_id: Option<u64>,
    next_request_id: u64,
}

impl IpcSession {
    fn new(
        object_id: u64,
        service: IpcServiceKind,
        process_identity: u64,
    ) -> Result<Self, HorizonIpcError> {
        let kernel = KernelSessionObject::create(object_id, process_identity)
            .map_err(|_| HorizonIpcError::InvalidState)?;
        Ok(Self {
            object_id,
            kernel,
            service,
            domain: false,
            next_domain_object_id: 2,
            domain_objects: [None; MAXIMUM_DOMAIN_OBJECTS],
            tipc_client_process_id: None,
            next_request_id: 1,
        })
    }

    fn begin_request(
        &mut self,
        client_thread_id: u64,
        asynchronous: bool,
    ) -> Result<KernelSessionRequest, HorizonIpcError> {
        if self.kernel.has_in_flight_request() {
            return Err(HorizonIpcError::InvalidState);
        }
        let request_id = self.next_request_id;
        let next_request_id = request_id.checked_add(1)
            .filter(|value| *value != 0)
            .ok_or(HorizonIpcError::OutOfResource)?;
        let request = KernelSessionRequest {
            request_id,
            client_thread_id,
            asynchronous,
        };
        self.kernel.enqueue_request(request)
            .map_err(|_| HorizonIpcError::InvalidState)?;
        let active = self.kernel.begin_next_request()
            .map_err(|_| HorizonIpcError::InvalidState)?
            .ok_or(HorizonIpcError::InvalidState)?;
        if active.request_id != request_id {
            return Err(HorizonIpcError::InvalidState);
        }
        self.next_request_id = next_request_id;
        Ok(active)
    }

    fn complete_request(&mut self, request_id: u64) -> Result<(), HorizonIpcError> {
        self.kernel.complete_request(request_id)
            .map_err(|_| HorizonIpcError::InvalidState)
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GuestIpcMappedBuffer {
    address: u64,
    size: u64,
    attribute: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GuestIpcMapAliasMapping {
    base: u64,
    size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestIpcScratchBuffer {
    base: u64,
    identity: GuestMemoryRegionIdentity,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GuestIpcReceiveListEntry {
    address: u64,
    size: u64,
}

#[derive(Clone, Copy)]
struct ParsedHipcMessage {
    message_type: u16,
    raw: [u8; HIPC_MESSAGE_SIZE],
    raw_len: usize,
    raw_end_offset: usize,
    has_pid: bool,
    process_id: Option<u64>,
    receive_list_type: usize,
    receive_list_offset: usize,
    receive_list_entries: [GuestIpcReceiveListEntry; MAXIMUM_RECEIVE_LIST_ENTRIES],
    receive_list_entry_count: usize,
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
}

#[derive(Clone, Copy)]
struct CmifReply {
    raw: [u8; HIPC_MESSAGE_SIZE],
    raw_len: usize,
    message_type: u16,
    is_tipc: bool,
    output_handle: Option<(u32, bool)>, // bool=true: copy; false: move
}

pub struct GuestIpcRuntime {
    sessions: [Option<IpcSession>; MAXIMUM_SESSIONS],
    next_object_id: u64,
    /// One NvDrv device/descriptor namespace shared by guest HIPC and the
    /// authenticated-title NativeActivity bridge.
    nvdrv: NvDrvManager,
    /// Copy-handle alias retained by INvDrvServices::Initialize until NvDrv teardown.
    nvdrv_transfer_memory_handle: Option<u32>,
    hid_shared_memory: Option<HidSharedMemory>,
    hid_shared_memory_object_id: u64,
    touch_active: bool,
    npad_active: bool,
    supported_npad_style_set: u32,
    npad_communication_mode: u64,
    touch_width: u32,
    touch_height: u32,
    npad_state_index: usize,
    npad_style_update_events: [Option<(u32, u32)>; 10], // per-Npad writable/readable pairs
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
            nvdrv_transfer_memory_handle: None,
            hid_shared_memory: None,
            hid_shared_memory_object_id: 0,
            touch_active: false,
            npad_active: false,
            supported_npad_style_set: 0x1F | (1u32 << 29) | (1u32 << 30),
            npad_communication_mode: 0,
            touch_width: 1280,
            touch_height: 720,
            npad_state_index: 0,
            npad_style_update_events: [None; 10],
        }
    }

    fn allocate_object_id(&mut self) -> Result<u64, HorizonIpcError> {
        let id = self.next_object_id;
        if id == 0 {
            return Err(HorizonIpcError::OutOfResource);
        }
        self.next_object_id = id.checked_add(1).unwrap_or(0);
        Ok(id)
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
        let session = IpcSession::new(object_id, service, process.address_space_owner_process_id())?;
        let handle = process.insert_session_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        self.sessions[slot] = Some(session);
        Ok((object_id, handle))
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

    fn insert_shared_memory_handle(
        &mut self,
        process: &mut GuestProcessSession,
    ) -> Result<u32, HorizonIpcError> {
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
        process.insert_shared_memory_handle(self.hid_shared_memory_object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)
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

    pub fn nvdrv_complete_gpu_submission(
        &mut self,
        submission_id: u64,
    ) -> Result<Vec<crate::nvhost_syncpoint::NvHostFence>, crate::nvhost_syncpoint::NvHostSyncpointError> {
        self.nvdrv.complete_gpu_submission(submission_id)
    }

    pub fn nvdrv_fail_gpu_submission(&mut self, submission_id: u64) -> usize {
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

    pub fn prune_orphaned_sessions(&mut self, process: &GuestProcessSession) {
        for slot in &mut self.sessions {
            let Some(session) = slot.as_mut() else { continue; };
            let object = GuestHandleObject::Session { object_id: session.object_id };
            if process.handle_object_reference_count(object) == 0 {
                // The client endpoint becomes unreachable when the final
                // guest handle alias is gone. This bounded runtime owns the
                // paired service endpoint, so retire both sides together.
                let _ = session.kernel.cancel_pending_requests();
                if session.kernel.is_client_endpoint_open() {
                    let _ = session.kernel.on_client_closed();
                }
                if session.kernel.is_server_endpoint_open() {
                    let _ = session.kernel.on_server_closed();
                }
                if session.kernel.finalize().is_ok() {
                    *slot = None;
                }
            }
        }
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
        let result = match svc_number {
            SVC_CONNECT_TO_NAMED_PORT => self.connect_to_named_port(process, context),
            SVC_SEND_SYNC_REQUEST => self.send_sync_request(
                process, thread_id, context, sync_runtime, gpu_memory_map, maxwell,
            ),
            SVC_SEND_ASYNC_REQUEST_WITH_USER_BUFFER => self.send_async_request_with_user_buffer(
                process, thread_id, context, sync_runtime, gpu_memory_map, maxwell,
            ),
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

    fn prepare_map_alias_buffers(
        process: &mut GuestProcessSession,
        request: &mut ParsedHipcMessage,
        mappings: &mut [GuestIpcMapAliasMapping; MAXIMUM_IPC_MAP_ALIAS_DESCRIPTORS],
        mapping_count: &mut usize,
    ) -> Result<(), HorizonIpcError> {
        for buffer in request.send_buffers.iter_mut().take(request.send_count) {
            Self::prepare_one_map_alias_buffer(process, buffer, false, mappings, mapping_count)?;
        }
        for buffer in request.receive_buffers.iter_mut().take(request.receive_count) {
            Self::prepare_one_map_alias_buffer(process, buffer, true, mappings, mapping_count)?;
        }
        for buffer in request.exchange_buffers.iter_mut().take(request.exchange_count) {
            Self::prepare_one_map_alias_buffer(process, buffer, true, mappings, mapping_count)?;
        }
        Ok(())
    }

    fn prepare_one_map_alias_buffer(
        process: &mut GuestProcessSession,
        buffer: &mut GuestIpcMappedBuffer,
        writable: bool,
        mappings: &mut [GuestIpcMapAliasMapping; MAXIMUM_IPC_MAP_ALIAS_DESCRIPTORS],
        mapping_count: &mut usize,
    ) -> Result<(), HorizonIpcError> {
        if !matches!(buffer.attribute, 0 | 1 | 3) {
            return Err(HorizonIpcError::InvalidMessage);
        }
        if buffer.size == 0 {
            buffer.address = 0;
            return Ok(());
        }
        if buffer.address == 0 {
            return Err(HorizonIpcError::InvalidPointer);
        }
        if *mapping_count >= mappings.len() {
            return Err(HorizonIpcError::LimitReached);
        }

        let size = usize::try_from(buffer.size)
            .map_err(|_| HorizonIpcError::InvalidPointer)?;
        let source_end = buffer.address.checked_add(buffer.size)
            .ok_or(HorizonIpcError::InvalidPointer)?;
        let page_mask = PAGE_SIZE as u64 - 1;
        let source_base = buffer.address & !page_mask;
        let aligned_end = source_end.checked_add(page_mask)
            .ok_or(HorizonIpcError::InvalidPointer)? & !page_mask;
        let alias_size_u64 = aligned_end.checked_sub(source_base)
            .ok_or(HorizonIpcError::InvalidPointer)?;
        let alias_size = usize::try_from(alias_size_u64)
            .map_err(|_| HorizonIpcError::InvalidPointer)?;

        let memory = process.address_space().ok_or(HorizonIpcError::InvalidState)?;
        if !memory.validate_read(buffer.address, size)
            || (writable && !memory.validate_write(buffer.address, size))
        {
            return Err(HorizonIpcError::InvalidPointer);
        }
        let source_identity = memory.mapped_region_identity(source_base, alias_size)?;
        let alias_permissions = if writable { Permissions::READ_WRITE } else { Permissions::READ };
        let (alias_base, _) = process.address_space_mut()
            .ok_or(HorizonIpcError::InvalidState)?
            .map_transfer_memory_alias_auto(
                source_base,
                alias_size,
                alias_permissions,
                source_identity,
            )?;
        let alias_address = match alias_base.checked_add(buffer.address - source_base) {
            Some(address) => address,
            None => {
                let _ = process.address_space_mut()
                    .ok_or(HorizonIpcError::InvalidState)?
                    .unmap_transfer_memory_alias(alias_base, alias_size);
                return Err(HorizonIpcError::InvalidPointer);
            }
        };
        mappings[*mapping_count] = GuestIpcMapAliasMapping {
            base: alias_base,
            size: alias_size,
        };
        *mapping_count += 1;
        buffer.address = alias_address;
        Ok(())
    }

    fn cleanup_map_alias_buffers(
        process: &mut GuestProcessSession,
        mappings: &[GuestIpcMapAliasMapping; MAXIMUM_IPC_MAP_ALIAS_DESCRIPTORS],
        mapping_count: &mut usize,
    ) -> Result<(), HorizonIpcError> {
        let memory = process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?;
        let mut cleanup_error = None;
        for mapping in mappings.iter().take(*mapping_count).rev() {
            if let Err(error) = memory.unmap_transfer_memory_alias(mapping.base, mapping.size) {
                if cleanup_error.is_none() {
                    cleanup_error = Some(HorizonIpcError::Memory(error));
                }
            }
        }
        *mapping_count = 0;
        match cleanup_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn cleanup_receive_scratch_buffer(
        process: &mut GuestProcessSession,
        scratch: &mut Option<GuestIpcScratchBuffer>,
    ) -> Result<(), HorizonIpcError> {
        let Some(workspace) = scratch.take() else {
            return Ok(());
        };
        process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?
            .unmap_ipc_scratch_buffer(workspace.base, workspace.identity)?;
        Ok(())
    }

    fn dispatch_parsed_request(
        &mut self,
        process: &mut GuestProcessSession,
        client_thread_id: u64,
        asynchronous: bool,
        session_index: usize,
        request: &mut ParsedHipcMessage,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
    ) -> Result<CmifReply, HorizonIpcError> {
        let active_request = self.sessions.get_mut(session_index)
            .and_then(Option::as_mut)
            .ok_or(HorizonIpcError::InvalidHandle)?
            .begin_request(client_thread_id, asynchronous)?;
        let mut alias_mappings =
            [GuestIpcMapAliasMapping::default(); MAXIMUM_IPC_MAP_ALIAS_DESCRIPTORS];
        let mut alias_mapping_count = 0usize;
        let mut receive_scratch = None;

        let prepare_result = match request.message_type {
            HIPC_CMIF_REQUEST | HIPC_CMIF_REQUEST_WITH_CONTEXT => {
                Self::prepare_map_alias_buffers(
                    process, request, &mut alias_mappings, &mut alias_mapping_count,
                ).and_then(|()| prepare_receive_list_pointer_buffers(
                    process, request, &mut receive_scratch,
                ))
            }
            HIPC_CMIF_CONTROL | HIPC_CMIF_CONTROL_WITH_CONTEXT => {
                if request.has_pid || request.copy_count != 0 || request.move_count != 0
                    || request.pointer_count != 0 || request.send_count != 0
                    || request.receive_count != 0 || request.exchange_count != 0
                    || request.receive_list_type != 0
                {
                    Err(HorizonIpcError::UnsupportedMessage)
                } else {
                    Ok(())
                }
            }
            tag if tag >= 0x10 => {
                if request.pointer_count != 0 || request.send_count != 0
                    || request.receive_count != 0 || request.exchange_count != 0
                    || request.receive_list_type != 0
                    || request.copy_count != 0 || request.move_count != 0
                {
                    Err(HorizonIpcError::UnsupportedMessage)
                } else {
                    Ok(())
                }
            }
            _ => Err(HorizonIpcError::InvalidMessage),
        };

        if let Err(error) = prepare_result {
            let alias_cleanup = Self::cleanup_map_alias_buffers(
                process, &alias_mappings, &mut alias_mapping_count,
            );
            let scratch_cleanup = Self::cleanup_receive_scratch_buffer(
                process, &mut receive_scratch,
            );
            let complete_result = self.sessions.get_mut(session_index)
                .and_then(Option::as_mut)
                .ok_or(HorizonIpcError::InvalidHandle)?
                .complete_request(active_request.request_id);
            alias_cleanup?;
            scratch_cleanup?;
            complete_result?;
            return Err(error);
        }

        let dispatch_result = match request.message_type {
            HIPC_CMIF_CONTROL | HIPC_CMIF_CONTROL_WITH_CONTEXT => {
                if request.has_pid || request.copy_count != 0 || request.move_count != 0
                    || request.pointer_count != 0 || request.send_count != 0
                    || request.receive_count != 0 || request.exchange_count != 0
                    || request.receive_list_type != 0
                {
                    Err(HorizonIpcError::UnsupportedMessage)
                } else {
                    self.dispatch_control(process, session_index, request)
                }
            }
            HIPC_CMIF_REQUEST | HIPC_CMIF_REQUEST_WITH_CONTEXT => {
                self.dispatch_cmif(
                    process, session_index, request, sync_runtime, gpu_memory_map, maxwell,
                )
            }
            tag if tag >= 0x10 => self.dispatch_tipc(process, session_index, request),
            _ => Err(HorizonIpcError::InvalidMessage),
        };

        let alias_cleanup = Self::cleanup_map_alias_buffers(
            process, &alias_mappings, &mut alias_mapping_count,
        );
        let scratch_cleanup = Self::cleanup_receive_scratch_buffer(
            process, &mut receive_scratch,
        );
        let complete_result = self.sessions.get_mut(session_index)
            .and_then(Option::as_mut)
            .ok_or(HorizonIpcError::InvalidHandle)?
            .complete_request(active_request.request_id);
        alias_cleanup?;
        scratch_cleanup?;
        complete_result?;
        if self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .is_some_and(|session| process.handle_object_reference_count(
                GuestHandleObject::Session { object_id: session.object_id }
            ) == 0)
        {
            self.prune_orphaned_sessions(process);
        }
        dispatch_result
    }

    fn map_ipc_error_to_sync_result(error: &HorizonIpcError) -> GuestSyncSvcResult {
        match error {
            HorizonIpcError::InvalidHandle => GuestSyncSvcResult::InvalidHandle,
            HorizonIpcError::InvalidPointer => GuestSyncSvcResult::InvalidPointer,
            HorizonIpcError::LimitReached => GuestSyncSvcResult::LimitReached,
            HorizonIpcError::OutOfResource => GuestSyncSvcResult::OutOfResource,
            HorizonIpcError::Synchronization(result) => *result,
            HorizonIpcError::Memory(MemoryError::InvalidInput)
            | HorizonIpcError::InvalidArgument => GuestSyncSvcResult::OutOfRange,
            _ => GuestSyncSvcResult::InvalidState,
        }
    }

    fn write_async_ipc_result(
        process: &mut GuestProcessSession,
        message_address: u64,
        result: GuestSyncSvcResult,
    ) -> Result<(), HorizonIpcError> {
        let mut response = [0u8; 12];
        // Async IPC errors are represented by a zero HIPC header followed by
        // the kernel result word at byte offset eight.
        write_u32(&mut response, 8, result as u32);
        process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?
            .write(message_address, &response)?;
        Ok(())
    }

    fn send_async_request_with_user_buffer(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        context: &GuestSvcContext,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
    ) -> u32 {
        let output_handle_address = context.x[0];
        let message_address = context.x[1];
        let message_size = match usize::try_from(context.x[2]) {
            Ok(size) => size,
            Err(_) => return GuestSyncSvcResult::OutOfRange as u32,
        };
        let session_handle = match u32::try_from(context.x[3]) {
            Ok(handle) if handle != 0 => handle,
            _ => return GuestSyncSvcResult::InvalidHandle as u32,
        };

        if output_handle_address == 0 || message_address == 0 {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        if message_address % PAGE_SIZE as u64 != 0
            || message_size == 0
            || message_size % PAGE_SIZE != 0
            || message_size < HIPC_MESSAGE_SIZE
            || message_size > MAXIMUM_ASYNC_IPC_BUFFER_SIZE
            || message_address.checked_add(message_size as u64).is_none()
        {
            return GuestSyncSvcResult::OutOfRange as u32;
        }
        let Some(memory) = process.address_space() else {
            return GuestSyncSvcResult::InvalidState as u32;
        };
        if !memory.validate_write(output_handle_address, 4)
            || !memory.validate_read(message_address, message_size)
            || !memory.validate_write(message_address, message_size)
        {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }

        let session_index = match self.session_index_for_handle(process, session_handle) {
            Ok(index) => index,
            Err(_) => return GuestSyncSvcResult::InvalidHandle as u32,
        };
        let mut request_bytes = [0u8; HIPC_MESSAGE_SIZE];
        if process.address_space().is_none_or(|memory| {
            memory.read(message_address, &mut request_bytes).is_err()
        }) {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        let mut request = match parse_hipc_request(message_address, &request_bytes) {
            Some(request) => request,
            None => return GuestSyncSvcResult::InvalidState as u32,
        };
        // SVC CloseSession is a synchronous endpoint teardown, not a queued
        // request. Async user-buffer requests fail closed for this message type.
        if request.message_type == HIPC_CMIF_CLOSE_SESSION {
            return GuestSyncSvcResult::InvalidState as u32;
        }

        // Allocate the event pair before dispatch, matching the kernel's
        // SendAsyncRequestWithUserBuffer resource ordering.
        let (write_event, read_event) = match sync_runtime.create_event_pair(process, false) {
            Ok(pair) => pair,
            Err(error) => return error as u32,
        };

        let result = self.dispatch_parsed_request(
            process, thread_id, true, session_index, &mut request,
            sync_runtime, gpu_memory_map, maxwell,
        );
        let write_result = match result {
            Ok(reply) => write_hipc_response(process, message_address, &reply)
                .map_err(|_| GuestSyncSvcResult::InvalidPointer),
            Err(error) => {
                let async_result = Self::map_ipc_error_to_sync_result(&error);
                Self::write_async_ipc_result(process, message_address, async_result)
                    .map_err(|_| GuestSyncSvcResult::InvalidPointer)
            }
        };

        if let Err(error) = write_result {
            let _ = sync_runtime.close_handle(process, write_event);
            let _ = sync_runtime.close_handle(process, read_event);
            return error as u32;
        }
        let signal_result = sync_runtime.signal_event(process, write_event);
        if signal_result != GuestSyncSvcResult::Success {
            let _ = sync_runtime.close_handle(process, write_event);
            let _ = sync_runtime.close_handle(process, read_event);
            return signal_result as u32;
        }
        let close_result = sync_runtime.close_handle(process, write_event);
        if close_result != GuestSyncSvcResult::Success {
            let _ = sync_runtime.close_handle(process, read_event);
            return close_result as u32;
        }

        if process.address_space_mut().is_none_or(|memory| {
            memory.write(output_handle_address, &read_event.to_le_bytes()).is_err()
        }) {
            let _ = sync_runtime.close_handle(process, read_event);
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        GuestSyncSvcResult::Success as u32
    }

    fn send_sync_request(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        context: &GuestSvcContext,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
    ) -> u32 {
        let Ok(handle) = u32::try_from(context.x[0]) else {
            return GuestSyncSvcResult::InvalidHandle as u32;
        };
        let session_index = match self.session_index_for_handle(process, handle) {
            Ok(index) => index,
            Err(_) => return GuestSyncSvcResult::InvalidHandle as u32,
        };
        let Some(tls_address) = process.thread_local_region(thread_id) else {
            return GuestSyncSvcResult::InvalidState as u32;
        };
        let Some(command_buffer_address) = tls_address.checked_add(TLS_IPC_BUFFER_OFFSET) else {
            return GuestSyncSvcResult::InvalidPointer as u32;
        };
        let mut request_bytes = [0u8; HIPC_MESSAGE_SIZE];
        if process.address_space().is_none_or(|memory| {
            memory.read(command_buffer_address, &mut request_bytes).is_err()
        }) {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        let mut request = match parse_hipc_request(command_buffer_address, &request_bytes) {
            Some(request) => request,
            None => return GuestSyncSvcResult::InvalidState as u32,
        };
        if request.message_type == HIPC_CMIF_CLOSE_SESSION {
            if request.pointer_count != 0 || request.send_count != 0
                || request.receive_count != 0 || request.copy_count != 0
                || request.move_count != 0 || request.raw_len != 0
            {
                return GuestSyncSvcResult::InvalidState as u32;
            }
            if process.close_handle(handle).is_err() {
                return GuestSyncSvcResult::InvalidHandle as u32;
            }
            self.prune_orphaned_sessions(process);
            return GuestSyncSvcResult::Success as u32;
        }
        let reply = match self.dispatch_parsed_request(
            process, thread_id, false, session_index, &mut request,
            sync_runtime, gpu_memory_map, maxwell,
        ) {
            Ok(reply) => reply,
            Err(error) => return Self::map_ipc_error_to_sync_result(&error) as u32,
        };
        if write_hipc_response(process, command_buffer_address, &reply).is_err() {
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        GuestSyncSvcResult::Success as u32
    }

    /// Dispatch the source-verified SM TIPC user-service commands.
    ///
    /// This deliberately implements only RegisterClient, GetServiceHandle,
    /// and DetachClient. Dynamic service registration, manager-port commands,
    /// deferral, and Atmosphere MITM extensions remain unsupported.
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
            || request.receive_count != 0 || request.receive_list_type != 0
            || request.copy_count != 0 || request.move_count != 0
        {
            return Err(HorizonIpcError::UnsupportedMessage);
        }

        let owner_process_id = process.address_space_owner_process_id();
        if owner_process_id == 0 {
            return Err(HorizonIpcError::InvalidState);
        }

        let registered_process_id = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .ok_or(HorizonIpcError::InvalidHandle)?
            .tipc_client_process_id;
        let mut result = 0u32;
        let mut output_handle = None;

        match request.message_type {
            // IUserInterface::RegisterClient(ClientProcessId), command 0x10.
            0x10 => {
                if !request.has_pid || request.process_id != Some(owner_process_id)
                    || request.raw_len != 0
                {
                    result = RESULT_TIPC_INVALID_CLIENT;
                } else {
                    // Atmosphère's RegisterClient simply assigns the client
                    // process and marks the interface initialized. Repeated
                    // registration replaces the same value and succeeds.
                    self.sessions[session_index].as_mut()
                        .ok_or(HorizonIpcError::InvalidHandle)?
                        .tipc_client_process_id = Some(owner_process_id);
                }
            }
            // IUserInterface::GetServiceHandle(OutMoveHandle, ServiceName), command 0x11.
            0x11 => {
                if request.has_pid || request.raw_len != 8 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                if registered_process_id != Some(owner_process_id) {
                    result = RESULT_TIPC_INVALID_CLIENT;
                } else {
                    let name_bytes = &request.raw[..8];
                    if !is_valid_service_name(name_bytes) {
                        result = RESULT_SM_INVALID_SERVICE_NAME;
                        let mut reply = CmifReply::empty();
                        reply.message_type = request.message_type;
                        reply.is_tipc = true;
                        write_u32(&mut reply.raw, 0, result);
                        reply.raw_len = 4;
                        return Ok(reply);
                    }
                    let end = name_bytes.iter().position(|byte| *byte == 0).unwrap_or(8);
                    let name = &name_bytes[..end];
                    let target = match name {
                        b"hid" | b"hid:sys" => Some(IpcServiceKind::Hid),
                        b"nvdrv" => Some(IpcServiceKind::NvDrv),
                        _ => None,
                    };
                    if let Some(target) = target {
                        let (_, handle) = self.insert_session(process, target)?;
                        output_handle = Some((handle, false));
                    } else {
                        // SM's GetServiceHandle is deferrable. The upstream
                        // implementation returns TIPC RequestDeferred when
                        // the service is not registered and the TIPC client
                        // wrapper retries after the service becomes available.
                        result = RESULT_TIPC_REQUEST_DEFERRED;
                    }
                }
            }
            // IUserInterface::RegisterService(OutMoveHandle, ServiceName,
            // max_sessions, is_light), command 0x12. This runtime has no
            // service-manager process registry or kernel server-port object,
            // so a well-formed request receives the source-defined
            // SM InvalidClient result instead of the incorrect TIPC
            // InvalidMethod result.
            0x12 => {
                if request.has_pid || request.raw_len != 16 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let name = &request.raw[..8];
                let max_sessions = read_u32(&request.raw, 8)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                if !is_valid_service_name(name)
                    || max_sessions == 0
                    || request.raw[12] > 1
                    || request.raw[13..16].iter().any(|byte| *byte != 0)
                {
                    result = if !is_valid_service_name(name) {
                        RESULT_SM_INVALID_SERVICE_NAME
                    } else {
                        RESULT_TIPC_INVALID_METHOD
                    };
                } else if registered_process_id != Some(owner_process_id) {
                    result = RESULT_SM_INVALID_CLIENT;
                } else {
                    // TIPC RegisterClient is not SM's separate process
                    // registration. This bounded runtime has not registered
                    // the caller's ACID/ACI service permissions.
                    result = RESULT_SM_INVALID_CLIENT;
                }
            }
            // IUserInterface::UnregisterService(ServiceName), command 0x13.
            0x13 => {
                if request.has_pid || request.raw_len != 8 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                if !is_valid_service_name(&request.raw[..8]) {
                    result = RESULT_SM_INVALID_SERVICE_NAME;
                } else {
                    // No registered SM process/service owner table exists in
                    // this runtime yet; report the source-defined client error.
                    result = RESULT_SM_INVALID_CLIENT;
                }
            }
            // Atmosphère's DetachClient ignores its ClientProcessId argument
            // and unconditionally clears the interface's initialized state.
            0x14 => {
                if !request.has_pid || request.raw_len != 0 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                self.sessions[session_index].as_mut()
                    .ok_or(HorizonIpcError::InvalidHandle)?
                    .tipc_client_process_id = None;
            }
            _ => result = RESULT_TIPC_INVALID_METHOD,
        }

        let mut reply = CmifReply::empty();
        reply.message_type = request.message_type;
        reply.is_tipc = true;
        reply.output_handle = output_handle;
        write_u32(&mut reply.raw, 0, result);
        reply.raw_len = 4;
        Ok(reply)
    }

    fn dispatch_control(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        request: &ParsedHipcMessage,
    ) -> Result<CmifReply, HorizonIpcError> {
        if request.raw_len < CMIF_HEADER_SIZE
            || read_u32(&request.raw, 0) != Some(CMIF_SFCI)
        {
            return Err(HorizonIpcError::InvalidMessage);
        }
        if request.has_pid || request.copy_count != 0 || request.move_count != 0
            || request.pointer_count != 0 || request.send_count != 0
            || request.receive_count != 0 || request.receive_list_type != 0
        {
            return Err(HorizonIpcError::UnsupportedMessage);
        }

        let command_id = read_u32(&request.raw, 8).ok_or(HorizonIpcError::InvalidMessage)?;
        let session = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .copied()
            .ok_or(HorizonIpcError::InvalidHandle)?;
        let mut body = [0u8; 8];
        let mut output_handle = None;
        let body_len = match command_id {
            // ConvertSessionToDomain; the root service is domain object 1.
            0 => {
                if session.domain {
                    return Err(HorizonIpcError::InvalidState);
                }
                let entry = self.sessions.get_mut(session_index)
                    .and_then(Option::as_mut)
                    .ok_or(HorizonIpcError::InvalidHandle)?;
                entry.domain = true;
                write_u32(&mut body, 0, 1);
                4
            }
            // CloneCurrentObject: create a new client session for the root service.
            1 => {
                let (_, handle) = self.insert_session(process, session.service)?;
                output_handle = Some((handle, false));
                0
            }
            // CopyFromCurrentDomain: create a client session for an existing domain object.
            2 => {
                if request.raw_len < CMIF_HEADER_SIZE + 4 || !session.domain {
                    return Err(HorizonIpcError::InvalidState);
                }
                let object_id = read_u32(&request.raw, CMIF_HEADER_SIZE)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                let service = self.session_object_service(session_index, object_id)?;
                let (_, handle) = self.insert_session(process, service)?;
                output_handle = Some((handle, false));
                0
            }
            // QueryPointerBufferSize.
            3 => {
                write_u32(&mut body, 0, POINTER_BUFFER_SIZE);
                4
            }
            _ => return Err(HorizonIpcError::UnsupportedMessage),
        };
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
        let (domain, domain_object_id, header_offset, data_payload_size) = if session.domain {
            // The domain header is independently valid for CloseObject. Unlike
            // SendMessage, a close carries no nested 0x10-byte CMIF header.
            if request.raw_len < DOMAIN_HEADER_SIZE {
                return Err(HorizonIpcError::InvalidMessage);
            }
            let domain_word = read_u32(&request.raw, 0).ok_or(HorizonIpcError::InvalidMessage)?;
            let domain_command = (domain_word & 0xFF) as u8;
            let input_object_count = ((domain_word >> 8) & 0xFF) as usize;
            let payload_size = ((domain_word >> 16) & 0xFFFF) as usize;
            let object_id = read_u32(&request.raw, 4).ok_or(HorizonIpcError::InvalidMessage)?;

            if domain_command == 2 {
                if object_id == 1 || input_object_count != 0
                    || payload_size != 0 || request.raw_len != DOMAIN_HEADER_SIZE
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                if request.has_pid || request.copy_count != 0 || request.move_count != 0
                    || request.pointer_count != 0 || request.send_count != 0
                    || request.receive_count != 0 || request.exchange_count != 0
                    || request.receive_list_type != 0 || request.receive_list_offset != 0
                    || request.receive_list_entry_count != 0
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let entry = self.sessions.get_mut(session_index)
                    .and_then(Option::as_mut)
                    .ok_or(HorizonIpcError::InvalidHandle)?;
                if !entry.remove_domain_object(object_id) {
                    return Err(HorizonIpcError::InvalidHandle);
                }
                let mut reply = CmifReply::empty();
                write_u64(&mut reply.raw, 0, 0);
                reply.raw_len = 8;
                return Ok(reply);
            }

            if domain_command != 1 {
                return Err(HorizonIpcError::InvalidMessage);
            }
            if input_object_count > MAXIMUM_DOMAIN_INPUT_OBJECTS {
                return Err(HorizonIpcError::LimitReached);
            }
            if payload_size < CMIF_HEADER_SIZE
                || DOMAIN_HEADER_SIZE.checked_add(payload_size)
                    .and_then(|end| end.checked_add(input_object_count.checked_mul(4)?))
                    .map_or(true, |end| end > request.raw_len)
            {
                return Err(HorizonIpcError::InvalidMessage);
            }
            if input_object_count != 0 {
                let input_objects_start = DOMAIN_HEADER_SIZE.checked_add(payload_size)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                let session = self.sessions.get(session_index)
                    .and_then(Option::as_ref)
                    .ok_or(HorizonIpcError::InvalidHandle)?;
                for index in 0..input_object_count {
                    let offset = input_objects_start.checked_add(index.checked_mul(4)
                        .ok_or(HorizonIpcError::InvalidMessage)?)
                        .ok_or(HorizonIpcError::InvalidMessage)?;
                    let input_object_id = read_u32(&request.raw, offset)
                        .ok_or(HorizonIpcError::InvalidMessage)?;
                    if session.service_for_domain_object(input_object_id).is_none() {
                        return Err(HorizonIpcError::InvalidHandle);
                    }
                }
                // IDs are validated against this exact session/domain, but no
                // currently implemented SM/HID/NvDrv method consumes objects.
                return Err(HorizonIpcError::UnsupportedMessage);
            }
            (true, object_id, DOMAIN_HEADER_SIZE, payload_size)
        } else {
            (false, 0, 0, request.raw_len)
        };

        let service = self.session_object_service(session_index, domain_object_id)?;
        if service != IpcServiceKind::NvDrv
            && (request.send_count != 0 || request.receive_count != 0
                || request.exchange_count != 0 || request.copy_count != 0
                || request.move_count != 0)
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

        let mut body = [0u8; 16];
        let mut body_len = 0usize;
        let mut output_domain_ids = [0u32; 1];
        let mut output_domain_count = 0usize;
        let mut output_handle = None;
        let mut result = RESULT_SUCCESS;

        match service {
            IpcServiceKind::Sm => match command_id {
                // sm::Initialize
                0 => {}
                // sm::GetService
                1 => {
                    if payload.len() < 8 {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    let name_bytes = &payload[..8];
                    let end = name_bytes.iter().position(|byte| *byte == 0).unwrap_or(8);
                    let name = core::str::from_utf8(&name_bytes[..end])
                        .map_err(|_| HorizonIpcError::InvalidMessage)?;
                    let target = match name {
                        "hid" | "hid:sys" => Some(IpcServiceKind::Hid),
                        "nvdrv" => Some(IpcServiceKind::NvDrv),
                        _ => None,
                    };
                    if let Some(target) = target {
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
                    } else {
                        result = RESULT_NOT_SUPPORTED;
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
                        let entry = self.sessions.get_mut(session_index)
                            .and_then(Option::as_mut)
                            .ok_or(HorizonIpcError::InvalidHandle)?;
                        output_domain_ids[0] = entry.add_domain_object(IpcServiceKind::AppletResource)?;
                        output_domain_count = 1;
                    } else {
                        let (_, handle) = self.insert_session(process, IpcServiceKind::AppletResource)?;
                        output_handle = Some((handle, false));
                    }
                }
                // hid::ActivateTouchScreen(nn::applet::AppletResourceUserId)
                11 => {
                    if payload.len() < 8 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        self.touch_active = true;
                        if let Some(shared) = self.hid_shared_memory.as_mut() {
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
                                        if let Some(shared) = self.hid_shared_memory.as_mut() {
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
                            if let Some(shared) = self.hid_shared_memory.as_mut() {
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
                            if let Some(shared) = self.hid_shared_memory.as_mut() {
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
                            if let Some(shared) = self.hid_shared_memory.as_mut() {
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
                            if let Some(shared) = self.hid_shared_memory.as_mut() {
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
                    let handle = self.insert_shared_memory_handle(process)?;
                    output_handle = Some((handle, true));
                } else {
                    result = RESULT_NOT_SUPPORTED;
                }
            }
            IpcServiceKind::NvDrv => {
                self.dispatch_nvdrv_cmif(
                    process, request, command_id, payload,
                    gpu_memory_map, maxwell, &mut body, &mut body_len,
                )?;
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

    fn dispatch_nvdrv_cmif(
        &mut self,
        process: &mut GuestProcessSession,
        request: &ParsedHipcMessage,
        command_id: u32,
        payload: &[u8],
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
        body: &mut [u8; 16],
        body_len: &mut usize,
    ) -> Result<(), HorizonIpcError> {
        if request.exchange_count != 0 {
            return Err(HorizonIpcError::UnsupportedMessage);
        }
        match command_id {
            // INvDrvServices::Open(path) -> (fd, nv_result).
            0 => {
                if request.copy_count != 0 || request.move_count != 0 {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let path = read_nvdrv_open_path(process, request)?;
                let result = match path.as_slice() {
                    b"/dev/nvmap" => self.nvdrv.open(NvDrvDevice::NvMap),
                    b"/dev/nvhost-as-gpu" => self.nvdrv.open(NvDrvDevice::NvHostAsGpu),
                    b"/dev/nvhost-gpu" => self.nvdrv.open(NvDrvDevice::NvHostGpu),
                    b"/dev/nvhost-ctrl" => self.nvdrv.open(NvDrvDevice::NvHostCtrl),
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
                validate_nvdrv_payload(payload, 8)?;
                let fd = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let command = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                let direction = (command >> 30) & 0x3;
                let command_size = ((command >> 16) & 0x3FFF) as usize;
                if command_size == 0 || command_size > MAXIMUM_NVDRV_IOCTL_BYTES {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let input = if direction & 1 != 0 {
                    read_nvdrv_ioctl_input(process, request, command_size)?
                } else {
                    if request.send_count != 0 || request.pointer_count != 0 {
                        return Err(HorizonIpcError::UnsupportedMessage);
                    }
                    Vec::new()
                };
                let output_buffer = if direction & 2 != 0 {
                    let buffer = select_nvdrv_output_buffer(request)?;
                    validate_nvdrv_output_buffer(process, buffer, command_size)?;
                    Some(buffer)
                } else {
                    if request.receive_count != 0 {
                        return Err(HorizonIpcError::UnsupportedMessage);
                    }
                    None
                };
                let reply = {
                    let mut memory = ProcessNvDrvMemoryApi::new(
                        process, gpu_memory_map, maxwell,
                    );
                    self.nvdrv.ioctl(fd, command, &input, &mut memory)
                };
                if let Some(output_buffer) = output_buffer {
                    if reply.result == NvResultCode::Success {
                        if reply.output.len() != command_size
                            || output_buffer.size < reply.output.len() as u64
                        {
                            write_u32(body, 0, NvResultCode::InvalidSize as u32);
                        } else {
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
                write_u32(body, 0, code as u32);
                *body_len = 4;
            }
            // INvDrvServices::Initialize(u32 size, copy process, copy transfer-memory).
            // Only the current process pseudo-handle or an exact process object
            // already owned by this guest may be supplied. Both handles must be
            // copy descriptors; moved/foreign/stale handles fail closed.
            3 => {
                validate_nvdrv_payload(payload, 4)?;
                if request.copy_count != 2 || request.move_count != 0 || request.has_pid {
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
            // INvDrvServices::Ioctl2(fd, request, argp, inline-input, output).
            // The current backend implements only the bounded GPFIFO2 request.
            11 => {
                if request.copy_count != 0 || request.move_count != 0 {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                validate_nvdrv_payload(payload, 8)?;
                if request.pointer_count != 0
                    || request.send_count != 2 || request.receive_count != 1
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let fd = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let command = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                let header = read_guest_mapped_buffer(
                    process, request.send_buffers[0], 24,
                )?;
                if header.len() != 24 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let inline_input = read_guest_mapped_buffer(
                    process, request.send_buffers[1], MAX_NVHOST_GPFIFO_INLINE_BYTES,
                )?;
                let output_buffer = select_nvdrv_output_buffer(request)?;
                validate_nvdrv_output_buffer(process, output_buffer, 24)?;
                let reply = {
                    let mut memory = ProcessNvDrvMemoryApi::new(
                        process, gpu_memory_map, maxwell,
                    );
                    self.nvdrv.ioctl2(fd, command, &header, &inline_input, &mut memory)
                };
                if !reply.output.is_empty() {
                    if reply.output.len() > 24 || reply.output.len() as u64 > output_buffer.size {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    write_nvdrv_output(process, output_buffer, &reply.output)?;
                }
                write_u32(body, 0, reply.result as u32);
                *body_len = 4;
            }
            // Ioctl3, QueryEvent, MapSharedMemory, GetStatus, SetAruid and
            // other NvDrv commands are not implemented by this runtime.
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
        if object_id == 0 || object_id != self.hid_shared_memory_object_id {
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
        if size != HID_SHARED_MEMORY_SIZE || size % PAGE_SIZE != 0 {
            return ((101 << 9) | 1) as u32;
        }
        let Some(shared) = self.hid_shared_memory.as_mut() else {
            return GuestSyncSvcResult::InvalidHandle as u32;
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
        if object_id == 0 || object_id != self.hid_shared_memory_object_id {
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
        if size != HID_SHARED_MEMORY_SIZE || size % PAGE_SIZE != 0 {
            return ((101 << 9) | 1) as u32;
        }
        let Some(shared) = self.hid_shared_memory.as_mut() else {
            return GuestSyncSvcResult::InvalidHandle as u32;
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
            && MAXIMUM_MAPPED_BUFFERS == 4
            && HIPC_MESSAGE_SIZE == 0x100
            && CMIF_HEADER_SIZE == 0x10
            && DOMAIN_HEADER_SIZE == 0x10
            && SVC_CONNECT_TO_NAMED_PORT == 0x1F
            && SVC_SEND_SYNC_REQUEST == 0x21
            && SVC_SEND_ASYNC_REQUEST_WITH_USER_BUFFER == 0x23
            && SVC_MAP_SHARED_MEMORY == 0x13
            && SVC_UNMAP_SHARED_MEMORY == 0x14
            && SVC_CREATE_TRANSFER_MEMORY == 0x15
            && SVC_MAP_TRANSFER_MEMORY == 0x51
            && SVC_UNMAP_TRANSFER_MEMORY == 0x52
            && CUR_PROCESS_HANDLE == 0xFFFF_8001
            && MAXIMUM_MAPPED_BUFFERS == 4
            && MAXIMUM_IPC_MAP_ALIAS_DESCRIPTORS == 12
            && MAXIMUM_COPY_HANDLES == 4
            && MAXIMUM_MOVE_HANDLES == 4
            && CMIF_SFCI == 0x4943_4653
            && CMIF_SFCO == 0x4F43_4653
            && TLS_IPC_BUFFER_OFFSET == 0x80
    }
}

fn prepare_receive_list_pointer_buffers(
    process: &mut GuestProcessSession,
    request: &mut ParsedHipcMessage,
    scratch: &mut Option<GuestIpcScratchBuffer>,
) -> Result<(), HorizonIpcError> {
    if request.pointer_count == 0 {
        return Ok(());
    }
    if request.pointer_count > MAXIMUM_POINTER_BUFFERS
        || request.receive_list_entry_count > MAXIMUM_RECEIVE_LIST_ENTRIES
    {
        return Err(HorizonIpcError::LimitReached);
    }

    if request.receive_list_type == 1
        && request.pointer_buffers.iter().take(request.pointer_count)
            .any(|pointer| pointer.size != 0)
        && scratch.is_none()
    {
        let (base, identity) = process.address_space_mut()
            .ok_or(HorizonIpcError::InvalidState)?
            .map_ipc_scratch_buffer_auto()?;
        *scratch = Some(GuestIpcScratchBuffer { base, identity });
    }

    let mut staged: Vec<(u64, Vec<u8>)> = Vec::new();
    staged.try_reserve_exact(request.pointer_count)
        .map_err(|_| HorizonIpcError::OutOfResource)?;
    let mut replacement_addresses = [0u64; MAXIMUM_POINTER_BUFFERS];
    let mut shared_buffer_key = 0u64;

    // Stage every source range before writing any destination. This preserves
    // correct behavior when source and receive-list destinations overlap.
    for index in 0..request.pointer_count {
        let pointer = request.pointer_buffers[index];
        if pointer.size == 0 {
            replacement_addresses[index] = 0;
            continue;
        }
        let size = usize::try_from(pointer.size)
            .map_err(|_| HorizonIpcError::InvalidMessage)?;
        if pointer.address == 0 {
            return Err(HorizonIpcError::InvalidPointer);
        }

        let destination = match request.receive_list_type {
            0 => return Err(HorizonIpcError::OutOfResource),
            // ToMessageBuffer starts at the receiver's copied raw-message end,
            // aligns each pointer destination to 16 bytes, and is bounded by the
            // receiver's 0x100-byte message_buffer. This scratch page models the
            // receiver TLS buffer without overwriting the caller's TLS request.
            1 => {
                let workspace = scratch.as_ref().ok_or(HorizonIpcError::InvalidState)?;
                if request.raw_end_offset >= HIPC_MESSAGE_SIZE {
                    return Err(HorizonIpcError::OutOfResource);
                }
                let message_end = workspace.base.checked_add(
                    u64::try_from(request.raw_end_offset)
                        .map_err(|_| HorizonIpcError::InvalidMessage)?,
                ).ok_or(HorizonIpcError::InvalidPointer)?;
                let unaligned = message_end.checked_add(shared_buffer_key)
                    .ok_or(HorizonIpcError::InvalidPointer)?;
                let destination = unaligned.checked_add(15)
                    .ok_or(HorizonIpcError::InvalidPointer)? & !15u64;
                let end = destination.checked_add(pointer.size)
                    .ok_or(HorizonIpcError::InvalidPointer)?;
                let buffer_end = workspace.base.checked_add(HIPC_MESSAGE_SIZE as u64)
                    .ok_or(HorizonIpcError::InvalidPointer)?;
                if destination >= end || end > buffer_end {
                    return Err(HorizonIpcError::OutOfResource);
                }
                shared_buffer_key = end.checked_sub(message_end)
                    .ok_or(HorizonIpcError::InvalidPointer)?;
                destination
            },
            2 => {
                let entry = request.receive_list_entries.first()
                    .copied()
                    .filter(|_| request.receive_list_entry_count == 1)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                let unaligned = entry.address.checked_add(shared_buffer_key)
                    .ok_or(HorizonIpcError::InvalidPointer)?;
                let destination = unaligned.checked_add(15)
                    .ok_or(HorizonIpcError::InvalidPointer)? & !15u64;
                let end = destination.checked_add(pointer.size)
                    .ok_or(HorizonIpcError::InvalidPointer)?;
                let entry_end = entry.address.checked_add(entry.size)
                    .ok_or(HorizonIpcError::InvalidPointer)?;
                if destination >= end || end > entry_end {
                    return Err(HorizonIpcError::OutOfResource);
                }
                shared_buffer_key = end.checked_sub(entry.address)
                    .ok_or(HorizonIpcError::InvalidPointer)?;
                destination
            }
            count @ 3..=13 => {
                let receive_index = pointer.index as usize;
                if receive_index >= request.receive_list_entry_count
                    || request.receive_list_entry_count != count - 2
                {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                let entry = request.receive_list_entries[receive_index];
                if entry.size < pointer.size {
                    return Err(HorizonIpcError::OutOfResource);
                }
                entry.address.checked_add(pointer.size)
                    .ok_or(HorizonIpcError::InvalidPointer)?;
                entry.address
            }
            _ => return Err(HorizonIpcError::InvalidMessage),
        };

        let memory = process.address_space().ok_or(HorizonIpcError::InvalidState)?;
        if !memory.validate_read(pointer.address, size)
            || !memory.validate_write(destination, size)
        {
            return Err(HorizonIpcError::InvalidPointer);
        }

        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        bytes.resize(size, 0);
        memory.read(pointer.address, &mut bytes)?;
        staged.push((destination, bytes));
        replacement_addresses[index] = destination;
    }

    // All guest source and destination ranges have been validated and all
    // source bytes staged before the first write is published.
    let memory = process.address_space_mut().ok_or(HorizonIpcError::InvalidState)?;
    let mut writes: Vec<(u64, &[u8])> = Vec::new();
    writes.try_reserve_exact(staged.len())
        .map_err(|_| HorizonIpcError::OutOfResource)?;
    for (destination, bytes) in &staged {
        writes.push((*destination, bytes.as_slice()));
    }
    memory.write_batch(&writes)?;
    for (index, address) in replacement_addresses
        .iter()
        .copied()
        .enumerate()
        .take(request.pointer_count)
    {
        request.pointer_buffers[index].address = address;
    }
    Ok(())
}

impl CmifReply {
    fn empty() -> Self {
        Self {
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: 0,
            message_type: HIPC_CMIF_RESPONSE,
            is_tipc: false,
            output_handle: None,
        }
    }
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
    let receive_list_type = ((word1 >> 10) & 0xF) as usize;
    let reserved = (word1 >> 14) & 0x3F;
    let receive_list_offset = ((word1 >> 20) & 0x7FF) as usize;
    let has_handle_desc = (word1 & (1 << 31)) != 0;
    if pointer_count > MAXIMUM_POINTER_BUFFERS
        || send_count > MAXIMUM_MAPPED_BUFFERS
        || receive_count > MAXIMUM_MAPPED_BUFFERS
        || exchange_count > MAXIMUM_MAPPED_BUFFERS
        || receive_list_type > 13
        || reserved != 0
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
            if *handle == 0 {
                return None;
            }
            cursor = cursor.checked_add(4)?;
        }
        for handle in move_handles.iter_mut().take(move_count) {
            *handle = read_u32(bytes, cursor)?;
            if *handle == 0 {
                return None;
            }
            cursor = cursor.checked_add(4)?;
        }
    }

    let mut pointer_buffers = [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS];
    for index in 0..pointer_count {
        let word0 = u64::from(read_u32(bytes, cursor)?);
        let word1 = u64::from(read_u32(bytes, cursor.checked_add(4)?)?);
        let address = word1
            | ((word0 << 20) & 0x0F00_0000_00)
            | ((word0 << 30) & 0x7000_0000_00);
        if (word0 as u32) & 0x0E30 != 0 {
            return None;
        }
        let descriptor_index = (word0 as u32) & 0x0F;
        let size = (word0 >> 16) & 0xFFFF;
        if size != 0 && (address == 0 || address.checked_add(size).is_none()) {
            return None;
        }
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

    // TIPC uses the same HIPC message-buffer descriptor layout, but its raw
    // command payload is not a CMIF 0x10-aligned body.
    let is_tipc_tag = message_type >= 0x10;
    let (raw_start, raw_len) = if raw_total == 0 {
        (cursor, 0)
    } else if is_tipc_tag {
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

    // HIPC's receive-list offset is measured from the descriptor end,
    // before CMIF's 0x10-byte raw-data alignment adjustment.
    let raw_end = cursor.checked_add(raw_total)?;
    if raw_end > HIPC_MESSAGE_SIZE {
        return None;
    }
    let receive_list_entry_count = match receive_list_type {
        0 | 1 => 0,
        2 => 1,
        count @ 3..=13 => count.checked_sub(2)?,
        _ => return None,
    };
    if is_tipc_tag && receive_list_type != 0 {
        return None;
    }

    let receive_list_start = if receive_list_offset == 0 {
        raw_end
    } else {
        receive_list_offset.checked_mul(4)?
    };
    if receive_list_start < raw_end {
        return None;
    }
    let receive_list_bytes = receive_list_entry_count.checked_mul(8)?;
    if receive_list_start > HIPC_MESSAGE_SIZE
        || receive_list_bytes > HIPC_MESSAGE_SIZE - receive_list_start
    {
        return None;
    }

    let mut receive_list_entries =
        [GuestIpcReceiveListEntry::default(); MAXIMUM_RECEIVE_LIST_ENTRIES];
    for index in 0..receive_list_entry_count {
        let offset = receive_list_start.checked_add(index.checked_mul(8)?)?;
        let address_low = u64::from(read_u32(bytes, offset)?);
        let packed = read_u32(bytes, offset.checked_add(4)?)?;
        if packed & 0x0000_FF80 != 0 {
            return None;
        }
        let address = address_low | (u64::from(packed & 0x7F) << 32);
        let size = u64::from(packed >> 16);
        if address == 0 || size == 0 || address.checked_add(size).is_none() {
            return None;
        }
        receive_list_entries[index] = GuestIpcReceiveListEntry { address, size };
    }

    let mut raw = [0u8; HIPC_MESSAGE_SIZE];
    raw[..raw_len].copy_from_slice(&bytes[raw_start..raw_start + raw_len]);
    Some(ParsedHipcMessage {
        message_type,
        raw,
        raw_len,
        raw_end_offset: raw_end,
        has_pid,
        process_id,
        receive_list_type,
        receive_list_offset,
        receive_list_entries,
        receive_list_entry_count,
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
    })
}
#[cfg(test)]
mod copy_handle_descriptor_tests {
    use super::*;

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
    fn parser_rejects_handle_descriptors_over_the_bounded_capacity() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut bytes, 4, 1 << 31);
        write_u32(&mut bytes, 8, 5 << 1);
        assert!(parse_hipc_request(0x1000, &bytes).is_none());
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
            raw_end_offset: CMIF_HEADER_SIZE + 4,
            has_pid: false,
            process_id: None,
            receive_list_type: 0,
            receive_list_offset: 0,
            receive_list_entries: [GuestIpcReceiveListEntry::default(); MAXIMUM_RECEIVE_LIST_ENTRIES],
            receive_list_entry_count: 0,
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
        };
        let mut runtime = GuestIpcRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 16];
        let mut body_len = 0usize;
        runtime.dispatch_nvdrv_cmif(
            &mut process,
            &request,
            3,
            &(PAGE_SIZE as u32).to_le_bytes(),
            &mut gpu_memory_map,
            &mut maxwell,
            &mut body,
            &mut body_len,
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
                &process,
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
            raw_end_offset: CMIF_HEADER_SIZE,
            has_pid: false,
            process_id: None,
            receive_list_type: 0,
            receive_list_offset: 0,
            receive_list_entries: [GuestIpcReceiveListEntry::default(); MAXIMUM_RECEIVE_LIST_ENTRIES],
            receive_list_entry_count: 0,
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
        };
        request.pointer_buffers[0] = GuestIpcPointerBuffer {
            index: 0,
            address: 0x40_000,
            size: ctrl_path.len() as u64,
        };

        let mut runtime = GuestIpcRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 16];
        let mut body_len = 0usize;
        runtime.dispatch_nvdrv_cmif(
            &mut process,
            &request,
            0,
            &[],
            &mut gpu_memory_map,
            &mut maxwell,
            &mut body,
            &mut body_len,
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
        body = [0u8; 16];
        body_len = 0;
        runtime.dispatch_nvdrv_cmif(
            &mut process,
            &request,
            0,
            &[],
            &mut gpu_memory_map,
            &mut maxwell,
            &mut body,
            &mut body_len,
        ).unwrap();
        assert_eq!(body_len, 8);
        assert_eq!(read_u32(&body, 0), Some(0));
        assert_eq!(read_u32(&body, 4), Some(NvDrvError::Unsupported.result() as u32));
    }

    #[test]
    fn domain_close_object_accepts_compact_header_and_releases_only_target() {
        let mut runtime = GuestIpcRuntime::new();
        runtime.sessions[0] = Some(IpcSession::new(1, IpcServiceKind::Sm, 1).unwrap());
        let object_id = {
            let session = runtime.sessions[0].as_mut().unwrap();
            session.domain = true;
            session.add_domain_object(IpcServiceKind::Hid).unwrap()
        };

        let mut hipc_bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut hipc_bytes, 0, HIPC_CMIF_REQUEST as u32);
        // Eight bytes of TLS-relative HIPC alignment padding plus the
        // sixteen-byte domain CloseObject header.
        write_u32(&mut hipc_bytes, 4, 6);
        write_u32(&mut hipc_bytes, 16, 2);
        write_u32(&mut hipc_bytes, 20, object_id);
        let request = parse_hipc_request(0x1000, &hipc_bytes).unwrap();
        assert_eq!(request.raw_len, DOMAIN_HEADER_SIZE);
        assert_eq!(read_u32(&request.raw, 0), Some(2));
        assert_eq!(read_u32(&request.raw, 4), Some(object_id));

        let mut process = GuestProcessSession::new();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();

        let reply = runtime.dispatch_cmif(
            &mut process,
            0,
            &request,
            &mut sync_runtime,
            &mut gpu_memory_map,
            &mut maxwell,
        ).unwrap();

        assert_eq!(reply.raw_len, 8);
        assert_eq!(runtime.sessions[0].unwrap().service_for_domain_object(object_id), None);
        assert!(runtime.sessions[0].unwrap().domain);
        assert_eq!(runtime.sessions[0].unwrap().service, IpcServiceKind::Sm);
    }

    #[test]
    fn domain_input_object_ids_are_session_scoped_and_never_silently_ignored() {
        let mut runtime = GuestIpcRuntime::new();
        runtime.sessions[0] = Some(IpcSession::new(1, IpcServiceKind::Sm, 1).unwrap());
        let object_id = {
            let session = runtime.sessions[0].as_mut().unwrap();
            session.domain = true;
            session.add_domain_object(IpcServiceKind::Hid).unwrap()
        };

        let mut request = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: DOMAIN_HEADER_SIZE + CMIF_HEADER_SIZE + 4,
            raw_end_offset: DOMAIN_HEADER_SIZE + CMIF_HEADER_SIZE + 4,
            has_pid: false,
            process_id: None,
            receive_list_type: 0,
            receive_list_offset: 0,
            receive_list_entries: [GuestIpcReceiveListEntry::default(); MAXIMUM_RECEIVE_LIST_ENTRIES],
            receive_list_entry_count: 0,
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
        };
        write_u32(
            &mut request.raw,
            0,
            1 | (1 << 8) | ((CMIF_HEADER_SIZE as u32) << 16),
        );
        write_u32(&mut request.raw, 4, 1);
        write_u32(&mut request.raw, DOMAIN_HEADER_SIZE, CMIF_SFCI);
        write_u32(&mut request.raw, DOMAIN_HEADER_SIZE + 8, 0);
        write_u32(
            &mut request.raw,
            DOMAIN_HEADER_SIZE + CMIF_HEADER_SIZE,
            object_id,
        );

        let mut process = GuestProcessSession::new();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();

        // The reference belongs to this domain and is valid, but no currently
        // implemented method declares an IServiceObject input parameter.
        // Keep rejecting it until a method-specific consumer is implemented.
        assert!(matches!(
            runtime.dispatch_cmif(
                &mut process,
                0,
                &request,
                &mut sync_runtime,
                &mut gpu_memory_map,
                &mut maxwell,
            ),
            Err(HorizonIpcError::UnsupportedMessage),
        ));
        assert_eq!(
            runtime.sessions[0].unwrap().service_for_domain_object(object_id),
            Some(IpcServiceKind::Hid),
        );

        // A stale or foreign object ID must fail validation before dispatch.
        write_u32(
            &mut request.raw,
            DOMAIN_HEADER_SIZE + CMIF_HEADER_SIZE,
            u32::MAX,
        );
        assert!(matches!(
            runtime.dispatch_cmif(
                &mut process,
                0,
                &request,
                &mut sync_runtime,
                &mut gpu_memory_map,
                &mut maxwell,
            ),
            Err(HorizonIpcError::InvalidHandle),
        ));
        assert!(runtime.sessions[0].unwrap().domain);
        assert_eq!(
            runtime.sessions[0].unwrap().service_for_domain_object(object_id),
            Some(IpcServiceKind::Hid),
        );
    }

    #[test]
    fn domain_close_object_rejects_non_compact_or_handle_bearing_requests() {
        let mut runtime = GuestIpcRuntime::new();
        runtime.sessions[0] = Some(IpcSession::new(1, IpcServiceKind::Sm, 1).unwrap());
        let object_id = {
            let session = runtime.sessions[0].as_mut().unwrap();
            session.domain = true;
            session.add_domain_object(IpcServiceKind::Hid).unwrap()
        };
        let mut process = GuestProcessSession::new();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();

        let mut malformed = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: DOMAIN_HEADER_SIZE,
            raw_end_offset: DOMAIN_HEADER_SIZE,
            has_pid: false,
            process_id: None,
            receive_list_type: 0,
            receive_list_offset: 0,
            receive_list_entries: [GuestIpcReceiveListEntry::default(); MAXIMUM_RECEIVE_LIST_ENTRIES],
            receive_list_entry_count: 0,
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
        };
        write_u32(&mut malformed.raw, 0, 2 | (1 << 16));
        write_u32(&mut malformed.raw, 4, object_id);
        assert!(matches!(
            runtime.dispatch_cmif(
                &mut process, 0, &malformed, &mut sync_runtime,
                &mut gpu_memory_map, &mut maxwell,
            ),
            Err(HorizonIpcError::InvalidMessage),
        ));
        assert_eq!(
            runtime.sessions[0].unwrap().service_for_domain_object(object_id),
            Some(IpcServiceKind::Hid),
        );

        malformed.raw[0..4].copy_from_slice(&2u32.to_le_bytes());
        malformed.copy_count = 1;
        assert!(matches!(
            runtime.dispatch_cmif(
                &mut process, 0, &malformed, &mut sync_runtime,
                &mut gpu_memory_map, &mut maxwell,
            ),
            Err(HorizonIpcError::UnsupportedMessage),
        ));
        assert_eq!(
            runtime.sessions[0].unwrap().service_for_domain_object(object_id),
            Some(IpcServiceKind::Hid),
        );

        // Exchange buffers are descriptors too; reject them before removing
        // the domain object even when no copy/move handles are present.
        malformed.copy_count = 0;
        malformed.exchange_count = 1;
        assert!(matches!(
            runtime.dispatch_cmif(
                &mut process, 0, &malformed, &mut sync_runtime,
                &mut gpu_memory_map, &mut maxwell,
            ),
            Err(HorizonIpcError::UnsupportedMessage),
        ));
        assert_eq!(
            runtime.sessions[0].unwrap().service_for_domain_object(object_id),
            Some(IpcServiceKind::Hid),
        );

        // Receive-list descriptors must also be rejected for compact
        // CloseObject messages.
        malformed.exchange_count = 0;
        malformed.receive_list_type = 2;
        malformed.receive_list_entry_count = 1;
        malformed.receive_list_entries[0] = GuestIpcReceiveListEntry {
            address: 0x40_000,
            size: 0x100,
        };
        assert!(matches!(
            runtime.dispatch_cmif(
                &mut process, 0, &malformed, &mut sync_runtime,
                &mut gpu_memory_map, &mut maxwell,
            ),
            Err(HorizonIpcError::UnsupportedMessage),
        ));
        assert_eq!(
            runtime.sessions[0].unwrap().service_for_domain_object(object_id),
            Some(IpcServiceKind::Hid),
        );

        malformed.receive_list_type = 0;
        malformed.receive_list_entry_count = 0;
        malformed.receive_list_entries[0] = GuestIpcReceiveListEntry::default();
        malformed.receive_list_offset = 8;
        assert!(matches!(
            runtime.dispatch_cmif(
                &mut process, 0, &malformed, &mut sync_runtime,
                &mut gpu_memory_map, &mut maxwell,
            ),
            Err(HorizonIpcError::UnsupportedMessage),
        ));
        assert_eq!(
            runtime.sessions[0].unwrap().service_for_domain_object(object_id),
            Some(IpcServiceKind::Hid),
        );
    }

    fn ready_process(owner: u64) -> GuestProcessSession {
        let memory = crate::guest_memory::GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(owner).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process
    }

    fn tipc_request(tag: u16, process_id: Option<u64>, raw: &[u8]) -> ParsedHipcMessage {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, u32::from(tag));
        let mut cursor = 8usize;
        let mut word1 = 0u32;
        if let Some(process_id) = process_id {
            word1 |= 1 << 31;
            write_u32(&mut bytes, 8, 1);
            write_u64(&mut bytes, 12, process_id);
            cursor = 20;
        }
        word1 |= ((raw.len() / 4) as u32) & 0x3FF;
        write_u32(&mut bytes, 4, word1);
        bytes[cursor..cursor + raw.len()].copy_from_slice(raw);
        parse_hipc_request(0x1000, &bytes).unwrap()
    }

    #[test]
    fn parser_decodes_bounded_receive_list_and_rejects_overlap() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut bytes, 0, HIPC_CMIF_REQUEST as u32);
        // Six raw words; one receive-list entry immediately after raw data.
        write_u32(&mut bytes, 4, 6 | (2 << 10));
        write_u32(&mut bytes, 16, CMIF_SFCI);
        write_u32(&mut bytes, 32, 0x40_000);
        write_u32(&mut bytes, 36, 0x100 << 16);
        let parsed = parse_hipc_request(0x1000, &bytes).unwrap();
        assert_eq!(parsed.raw_len, CMIF_HEADER_SIZE);
        assert_eq!(parsed.receive_list_type, 2);
        assert_eq!(parsed.receive_list_entry_count, 1);
        assert_eq!(parsed.receive_list_entries[0], GuestIpcReceiveListEntry {
            address: 0x40_000,
            size: 0x100,
        });

        // An explicit receive-list offset must not overlap the raw payload.
        write_u32(&mut bytes, 4, 6 | (2 << 10) | (6 << 20));
        assert!(parse_hipc_request(0x1000, &bytes).is_none());
    }

    #[test]
    fn service_name_validation_rejects_empty_and_nonzero_tail_bytes() {
        assert!(is_valid_service_name(b"nvdrv\0\0\0"));
        assert!(is_valid_service_name(b"12345678"));
        assert!(!is_valid_service_name(b"\0\0\0\0\0\0\0\0"));
        assert!(!is_valid_service_name(b"n\0vdrv\0\0"));
    }

    #[test]
    fn parser_decodes_send_receive_and_exchange_map_alias_attributes() {
        let mut bytes = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(
            &mut bytes,
            0,
            u32::from(HIPC_CMIF_REQUEST) | (1 << 20) | (1 << 24) | (1 << 28),
        );
        // Three MapAlias descriptors follow the two HIPC header words.
        write_u32(&mut bytes, 8, 4);
        write_u32(&mut bytes, 12, 0x1000);
        write_u32(&mut bytes, 16, 0); // IPC.
        write_u32(&mut bytes, 20, 8);
        write_u32(&mut bytes, 24, 0x2000);
        write_u32(&mut bytes, 28, 1); // NonSecureIPC.
        write_u32(&mut bytes, 32, 16);
        write_u32(&mut bytes, 36, 0x3000);
        write_u32(&mut bytes, 40, 3); // NonDeviceIPC.

        let parsed = parse_hipc_request(0x1000, &bytes).unwrap();
        assert_eq!(parsed.send_count, 1);
        assert_eq!(parsed.receive_count, 1);
        assert_eq!(parsed.exchange_count, 1);
        assert_eq!(parsed.send_buffers[0].attribute, 0);
        assert_eq!(parsed.receive_buffers[0].attribute, 1);
        assert_eq!(parsed.exchange_buffers[0].attribute, 3);

        // Attribute 2 and reserved descriptor bits are malformed.
        write_u32(&mut bytes, 40, 2);
        assert!(parse_hipc_request(0x1000, &bytes).is_none());
        write_u32(&mut bytes, 40, 0x20);
        assert!(parse_hipc_request(0x1000, &bytes).is_none());
    }

    #[test]
    fn parser_keeps_tipc_command_tag_and_raw_payload_unaligned() {
        let request = tipc_request(0x11, None, b"nvdrv\0\0\0");
        assert_eq!(request.message_type, 0x11);
        assert_eq!(request.raw_len, 8);
        assert_eq!(&request.raw[..8], b"nvdrv\0\0\0");
    }

    #[test]
    fn sm_tipc_register_get_service_and_detach_are_process_scoped() {
        let owner = 0x55;
        let mut process = ready_process(owner);
        let mut runtime = GuestIpcRuntime::new();
        let (sm_id, sm_handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let session_index = runtime.session_index_for_handle(&process, sm_handle).unwrap();
        assert_eq!(runtime.sessions[session_index].unwrap().object_id, sm_id);

        let register = tipc_request(0x10, Some(owner), &[]);
        assert_eq!(runtime.dispatch_tipc(&mut process, session_index, &register).unwrap().message_type, 0x10);
        assert_eq!(runtime.sessions[session_index].unwrap().tipc_client_process_id, Some(owner));

        // RegisterClient is an assignment in Atmosphère, not a one-shot
        // transition. Re-registering the same client remains successful.
        let repeated_register = tipc_request(0x10, Some(owner), &[]);
        let repeated_reply = runtime.dispatch_tipc(
            &mut process, session_index, &repeated_register,
        ).unwrap();
        assert_eq!(read_u32(&repeated_reply.raw, 0), Some(0));
        assert_eq!(runtime.sessions[session_index].unwrap().tipc_client_process_id, Some(owner));

        let get_service = tipc_request(0x11, None, b"nvdrv\0\0\0");
        let reply = runtime.dispatch_tipc(&mut process, session_index, &get_service).unwrap();
        assert_eq!(reply.message_type, 0x11);
        assert!(reply.is_tipc);
        assert_eq!(reply.raw_len, 4);
        assert_eq!(read_u32(&reply.raw, 0), Some(0));
        let (service_handle, is_copy) = reply.output_handle.unwrap();
        assert!(!is_copy);
        assert!(matches!(
            process.handle_object(service_handle),
            Ok(GuestHandleObject::Session { .. })
        ));

        let detach = tipc_request(0x14, Some(owner), &[]);
        runtime.dispatch_tipc(&mut process, session_index, &detach).unwrap();
        assert_eq!(runtime.sessions[session_index].unwrap().tipc_client_process_id, None);
    }

    #[test]
    fn sm_tipc_unknown_well_formed_service_returns_request_deferred() {
        let owner = 0x56;
        let mut process = ready_process(owner);
        let mut runtime = GuestIpcRuntime::new();
        let (_, handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let index = runtime.session_index_for_handle(&process, handle).unwrap();
        runtime.dispatch_tipc(&mut process, index, &tipc_request(0x10, Some(owner), &[]))
            .unwrap();

        let request = tipc_request(0x11, None, b"fs\0\0\0\0\0\0");
        let reply = runtime.dispatch_tipc(&mut process, index, &request).unwrap();
        assert_eq!(reply.message_type, 0x11);
        assert!(reply.is_tipc);
        assert_eq!(reply.raw_len, 4);
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_TIPC_REQUEST_DEFERRED));
        assert!(reply.output_handle.is_none());
    }

    #[test]
    fn sm_tipc_valid_service_management_methods_return_sm_results() {
        let owner = 0x55;
        let mut process = ready_process(owner);
        let mut runtime = GuestIpcRuntime::new();
        let (_, handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let index = runtime.session_index_for_handle(&process, handle).unwrap();

        let foreign = tipc_request(0x10, Some(0x66), &[]);
        let reply = runtime.dispatch_tipc(&mut process, index, &foreign).unwrap();
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_TIPC_INVALID_CLIENT));

        let valid_register = tipc_request(0x10, Some(owner), &[]);
        runtime.dispatch_tipc(&mut process, index, &valid_register).unwrap();

        let mut register_payload = [0u8; 16];
        register_payload[..8].copy_from_slice(b"test\0\0\0\0");
        register_payload[8..12].copy_from_slice(&1u32.to_le_bytes());
        register_payload[12] = 0;
        let register_service = tipc_request(0x12, None, &register_payload);
        let reply = runtime.dispatch_tipc(&mut process, index, &register_service).unwrap();
        assert_eq!(reply.raw_len, 4);
        assert_eq!(reply.message_type, 0x12);
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_SM_INVALID_CLIENT));

        let unregister_service = tipc_request(0x13, None, b"test\0\0\0\0");
        let reply = runtime.dispatch_tipc(&mut process, index, &unregister_service).unwrap();
        assert_eq!(reply.message_type, 0x13);
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_SM_INVALID_CLIENT));

        let invalid_name = tipc_request(0x13, None, b"t\0st\0\0\0\0");
        let reply = runtime.dispatch_tipc(&mut process, index, &invalid_name).unwrap();
        assert_eq!(read_u32(&reply.raw, 0), Some(RESULT_SM_INVALID_SERVICE_NAME));
    }

    #[test]
    fn sm_tipc_detach_ignores_supplied_pid_and_is_idempotent() {
        let owner = 0x55;
        let mut process = ready_process(owner);
        let mut runtime = GuestIpcRuntime::new();
        let (_, handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let index = runtime.session_index_for_handle(&process, handle).unwrap();
        runtime.dispatch_tipc(&mut process, index, &tipc_request(0x10, Some(owner), &[]))
            .unwrap();

        // Atmosphère's DetachClient parameter is explicitly unused.
        let detach = tipc_request(0x14, Some(0x66), &[]);
        let reply = runtime.dispatch_tipc(&mut process, index, &detach).unwrap();
        assert_eq!(reply.message_type, 0x14);
        assert_eq!(read_u32(&reply.raw, 0), Some(0));
        assert_eq!(runtime.sessions[index].unwrap().tipc_client_process_id, None);

        let repeated = runtime.dispatch_tipc(&mut process, index, &detach).unwrap();
        assert_eq!(read_u32(&repeated.raw, 0), Some(0));
    }

    #[test]
    fn control_clone_and_copy_from_domain_return_moved_session_handles() {
        let mut process = ready_process(0x77);
        let mut runtime = GuestIpcRuntime::new();
        let (_, root_handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let index = runtime.session_index_for_handle(&process, root_handle).unwrap();

        let mut request = ParsedHipcMessage {
            message_type: HIPC_CMIF_CONTROL,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE,
            raw_end_offset: CMIF_HEADER_SIZE,
            has_pid: false,
            process_id: None,
            receive_list_type: 0,
            receive_list_offset: 0,
            receive_list_entries: [GuestIpcReceiveListEntry::default(); MAXIMUM_RECEIVE_LIST_ENTRIES],
            receive_list_entry_count: 0,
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
        };
        write_u32(&mut request.raw, 0, CMIF_SFCI);
        write_u32(&mut request.raw, 8, 1);
        let clone_reply = runtime.dispatch_control(&mut process, index, &request).unwrap();
        let (cloned_handle, is_copy) = clone_reply.output_handle.unwrap();
        assert!(!is_copy);
        assert!(matches!(
            process.handle_object(cloned_handle),
            Ok(GuestHandleObject::Session { .. })
        ));

        runtime.sessions[index].as_mut().unwrap().domain = true;
        let domain_id = runtime.sessions[index].as_mut().unwrap()
            .add_domain_object(IpcServiceKind::Hid).unwrap();
        write_u32(&mut request.raw, 8, 2);
        write_u32(&mut request.raw, CMIF_HEADER_SIZE, domain_id);
        request.raw_len = CMIF_HEADER_SIZE + 4;
        let copy_reply = runtime.dispatch_control(&mut process, index, &request).unwrap();
        let (copied_handle, copied_as_copy) = copy_reply.output_handle.unwrap();
        assert!(!copied_as_copy);
        assert!(matches!(
            process.handle_object(copied_handle),
            Ok(GuestHandleObject::Session { .. })
        ));
    }

    #[test]
    fn async_ipc_writes_tipc_reply_and_returns_signaled_read_event() {
        use crate::guest_memory::{Permissions, PAGE_SIZE};

        let owner = 0x91;
        let mut process = ready_process(owner);
        process.address_space_mut().unwrap()
            .map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        let mut runtime = GuestIpcRuntime::new();
        let (_, session_handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let session_index = runtime.session_index_for_handle(&process, session_handle).unwrap();

        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut request, 0, 0x10); // TIPC IUserInterface::RegisterClient.
        write_u32(&mut request, 4, 1 << 31); // Has process ID.
        write_u32(&mut request, 8, 1); // SpecialHeader::HasProcessId.
        write_u64(&mut request, 12, owner);
        process.address_space_mut().unwrap().write(0x40_000, &request).unwrap();

        let output_handle_address = 0x40_200;
        let mut context = GuestSvcContext::default();
        context.thread_id = 0xA1;
        context.x[0] = output_handle_address;
        context.x[1] = 0x40_000;
        context.x[2] = PAGE_SIZE as u64;
        context.x[3] = u64::from(session_handle);

        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        assert_eq!(
            runtime.send_async_request_with_user_buffer(
                &mut process, context.thread_id, &context, &mut sync_runtime,
                &mut gpu_memory_map, &mut maxwell,
            ),
            GuestSyncSvcResult::Success as u32,
        );

        let read_event = read_process_u32(&process, output_handle_address);
        assert!(matches!(
            process.handle_object(read_event),
            Ok(GuestHandleObject::Event { .. })
        ));
        assert_eq!(
            sync_runtime.event_is_signaled_for_test(&process, read_event),
            Ok(true),
        );
        let mut response = [0u8; 12];
        process.address_space().unwrap().read(0x40_000, &mut response).unwrap();
        assert_eq!(read_u32(&response, 0), Some(0x10));
        assert_eq!(read_u32(&response, 8), Some(0));
        assert_eq!(runtime.sessions[session_index].unwrap().kernel.pending_request_count(), 0);
    }

    #[test]
    fn async_ipc_completes_with_tipc_request_deferred_for_unavailable_service() {
        use crate::guest_memory::{Permissions, PAGE_SIZE};

        let owner = 0x92;
        let mut process = ready_process(owner);
        process.address_space_mut().unwrap()
            .map(0x50_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        let mut runtime = GuestIpcRuntime::new();
        let (_, session_handle) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let session_index = runtime.session_index_for_handle(&process, session_handle).unwrap();
        runtime.dispatch_tipc(
            &mut process,
            session_index,
            &tipc_request(0x10, Some(owner), &[]),
        ).unwrap();

        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut request, 0, 0x11); // GetServiceHandle.
        write_u32(&mut request, 4, 2); // Two raw data words.
        request[8..16].copy_from_slice(b"nosvc\0\0\0");
        process.address_space_mut().unwrap().write(0x50_000, &request).unwrap();

        let mut context = GuestSvcContext::default();
        context.thread_id = 0xA2;
        context.x[0] = 0x50_200;
        context.x[1] = 0x50_000;
        context.x[2] = PAGE_SIZE as u64;
        context.x[3] = u64::from(session_handle);
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        assert_eq!(
            runtime.send_async_request_with_user_buffer(
                &mut process, context.thread_id, &context, &mut sync_runtime,
                &mut gpu_memory_map, &mut maxwell,
            ),
            GuestSyncSvcResult::Success as u32,
        );
        let read_event = read_process_u32(&process, 0x50_200);
        assert_eq!(sync_runtime.event_is_signaled_for_test(&process, read_event), Ok(true));
        assert_eq!(read_process_u32(&process, 0x50_000), 0x11);
        assert_eq!(
            read_process_u32(&process, 0x50_008),
            RESULT_TIPC_REQUEST_DEFERRED,
        );
        assert_eq!(runtime.sessions[session_index].unwrap().kernel.pending_request_count(), 0);
    }

    fn receive_list_request() -> ParsedHipcMessage {
        ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: 0,
            raw_end_offset: CMIF_HEADER_SIZE,
            has_pid: false,
            process_id: None,
            receive_list_type: 0,
            receive_list_offset: 0,
            receive_list_entries: [GuestIpcReceiveListEntry::default(); MAXIMUM_RECEIVE_LIST_ENTRIES],
            receive_list_entry_count: 0,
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
        }
    }

    #[test]
    fn receive_list_single_buffer_copies_pointer_bytes_and_aligns_destinations() {
        use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x10_000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"DATA")).unwrap();
        memory.map(0x11_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut request = receive_list_request();
        request.pointer_count = 1;
        request.pointer_buffers[0] = GuestIpcPointerBuffer {
            address: 0x10_000,
            index: 0,
            size: 4,
        };
        request.receive_list_type = 2;
        request.receive_list_entry_count = 1;
        request.receive_list_entries[0] = GuestIpcReceiveListEntry {
            address: 0x11_003,
            size: 0x100,
        };

        prepare_receive_list_pointer_buffers(&mut process, &mut request, &mut None).unwrap();
        assert_eq!(request.pointer_buffers[0].address, 0x11_010);
        let mut copied = [0u8; 4];
        process.address_space().unwrap().read(0x11_010, &mut copied).unwrap();
        assert_eq!(&copied, b"DATA");
    }

    #[test]
    fn receive_list_indexed_buffers_select_the_pointer_descriptor_index() {
        use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x20_000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"ABCD")).unwrap();
        memory.map(0x21_000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"WXYZ")).unwrap();
        memory.map(0x22_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.map(0x23_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x45).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut request = receive_list_request();
        request.pointer_count = 2;
        request.pointer_buffers[0] = GuestIpcPointerBuffer {
            address: 0x20_000,
            index: 1,
            size: 4,
        };
        request.pointer_buffers[1] = GuestIpcPointerBuffer {
            address: 0x21_000,
            index: 0,
            size: 4,
        };
        request.receive_list_type = 4;
        request.receive_list_entry_count = 2;
        request.receive_list_entries[0] = GuestIpcReceiveListEntry {
            address: 0x22_000,
            size: 4,
        };
        request.receive_list_entries[1] = GuestIpcReceiveListEntry {
            address: 0x23_000,
            size: 4,
        };

        prepare_receive_list_pointer_buffers(&mut process, &mut request, &mut None).unwrap();
        assert_eq!(request.pointer_buffers[0].address, 0x23_000);
        assert_eq!(request.pointer_buffers[1].address, 0x22_000);
        let mut first = [0u8; 4];
        let mut second = [0u8; 4];
        process.address_space().unwrap().read(0x23_000, &mut first).unwrap();
        process.address_space().unwrap().read(0x22_000, &mut second).unwrap();
        assert_eq!(&first, b"ABCD");
        assert_eq!(&second, b"WXYZ");
    }

    #[test]
    fn receive_list_rejects_short_destinations_and_supports_message_buffer_tail_mode() {
        use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

        let mut memory = GuestMemory::new((PAGE_SIZE * 3) as u64).unwrap();
        memory.map(0x30_000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"DATA")).unwrap();
        memory.map(0x31_000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"KEEP")).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x46).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut short = receive_list_request();
        short.pointer_count = 1;
        short.pointer_buffers[0] = GuestIpcPointerBuffer {
            address: 0x30_000,
            index: 0,
            size: 4,
        };
        short.receive_list_type = 2;
        short.receive_list_entry_count = 1;
        short.receive_list_entries[0] = GuestIpcReceiveListEntry {
            address: 0x31_000,
            size: 2,
        };
        assert!(matches!(
            prepare_receive_list_pointer_buffers(&mut process, &mut short, &mut None),
            Err(HorizonIpcError::OutOfResource),
        ));
        assert_eq!(short.pointer_buffers[0].address, 0x30_000);
        let mut kept = [0u8; 4];
        process.address_space().unwrap().read(0x31_000, &mut kept).unwrap();
        assert_eq!(&kept, b"KEEP");

        process.address_space_mut().unwrap().write(0x30_010, b"MORE").unwrap();
        let mut message_tail = receive_list_request();
        message_tail.pointer_count = 2;
        message_tail.pointer_buffers[0] = short.pointer_buffers[0];
        message_tail.pointer_buffers[1] = GuestIpcPointerBuffer {
            address: 0x30_010,
            index: 0,
            size: 4,
        };
        message_tail.receive_list_type = 1;
        message_tail.raw_end_offset = 0x21;
        let mut scratch = None;
        prepare_receive_list_pointer_buffers(
            &mut process, &mut message_tail, &mut scratch,
        ).unwrap();
        let workspace = scratch.unwrap();
        assert_eq!(message_tail.pointer_buffers[0].address, workspace.base + 0x30);
        assert_eq!(message_tail.pointer_buffers[1].address, workspace.base + 0x40);
        let mut first_tail_bytes = [0u8; 4];
        let mut second_tail_bytes = [0u8; 4];
        process.address_space().unwrap()
            .read(workspace.base + 0x30, &mut first_tail_bytes).unwrap();
        process.address_space().unwrap()
            .read(workspace.base + 0x40, &mut second_tail_bytes).unwrap();
        assert_eq!(&first_tail_bytes, b"DATA");
        assert_eq!(&second_tail_bytes, b"MORE");
        GuestIpcRuntime::cleanup_receive_scratch_buffer(&mut process, &mut scratch).unwrap();
        assert_eq!(scratch, None);

        let mut overflow = receive_list_request();
        overflow.pointer_count = 1;
        overflow.pointer_buffers[0] = short.pointer_buffers[0];
        overflow.receive_list_type = 1;
        overflow.raw_end_offset = HIPC_MESSAGE_SIZE - 8;
        let mut overflow_scratch = None;
        assert!(matches!(
            prepare_receive_list_pointer_buffers(
                &mut process, &mut overflow, &mut overflow_scratch,
            ),
            Err(HorizonIpcError::OutOfResource),
        ));
        GuestIpcRuntime::cleanup_receive_scratch_buffer(
            &mut process, &mut overflow_scratch,
        ).unwrap();
        assert_eq!(overflow_scratch, None);
    }

    #[test]
    fn ipc_map_aliases_are_temporary_shared_and_enforce_send_receive_permissions() {
        use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        memory.map(0x10_000, PAGE_SIZE, Permissions::READ, Some(b"SEND")).unwrap();
        memory.map(0x11_000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"RECV")).unwrap();
        memory.map(0x12_000, PAGE_SIZE, Permissions::READ_WRITE, Some(b"EXCH")).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x49).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut request = receive_list_request();
        request.send_count = 1;
        request.send_buffers[0] = GuestIpcMappedBuffer {
            address: 0x10_000,
            size: 4,
            attribute: 0,
        };
        request.receive_count = 1;
        request.receive_buffers[0] = GuestIpcMappedBuffer {
            address: 0x11_000,
            size: 4,
            attribute: 1,
        };
        request.exchange_count = 1;
        request.exchange_buffers[0] = GuestIpcMappedBuffer {
            address: 0x12_000,
            size: 4,
            attribute: 3,
        };

        let mut mappings =
            [GuestIpcMapAliasMapping::default(); MAXIMUM_IPC_MAP_ALIAS_DESCRIPTORS];
        let mut mapping_count = 0usize;
        GuestIpcRuntime::prepare_map_alias_buffers(&mut process, &mut request, &mut mappings, &mut mapping_count)
            .unwrap();
        assert_eq!(mapping_count, 3);

        let send_alias = request.send_buffers[0].address;
        let receive_alias = request.receive_buffers[0].address;
        let exchange_alias = request.exchange_buffers[0].address;
        {
            let memory = process.address_space().unwrap();
            assert!(memory.validate_read(send_alias, 4));
            assert!(!memory.validate_write(send_alias, 4));
            assert!(memory.validate_read(receive_alias, 4));
            assert!(memory.validate_write(receive_alias, 4));
            assert!(memory.validate_read(exchange_alias, 4));
            assert!(memory.validate_write(exchange_alias, 4));
        }

        process.address_space_mut().unwrap().write(receive_alias, b"SYNC").unwrap();
        let mut received = [0u8; 4];
        process.address_space().unwrap().read(0x11_000, &mut received).unwrap();
        assert_eq!(&received, b"SYNC");

        GuestIpcRuntime::cleanup_map_alias_buffers(&mut process, &mappings, &mut mapping_count).unwrap();
        assert_eq!(mapping_count, 0);
        assert!(!process.address_space().unwrap().validate_read(send_alias, 4));
        let mut source = [0u8; 4];
        process.address_space().unwrap().read(0x11_000, &mut source).unwrap();
        assert_eq!(&source, b"SYNC");
    }

    fn read_process_u32(process: &GuestProcessSession, address: u64) -> u32 {
        let mut bytes = [0u8; 4];
        process.address_space().unwrap().read(address, &mut bytes).unwrap();
        u32::from_le_bytes(bytes)
    }

    fn memory_write_bad_path(process: &mut GuestProcessSession, address: u64, bytes: &[u8]) {
        process.address_space_mut().unwrap().write(address, bytes).unwrap();
    }
}

fn is_valid_service_name(name: &[u8]) -> bool {
    name.len() == 8
        && name[0] != 0
        && name.iter().position(|byte| *byte == 0)
            .is_none_or(|end| name[end..].iter().all(|byte| *byte == 0))
}

fn parse_hipc_mapped_buffer(
    bytes: &[u8; HIPC_MESSAGE_SIZE],
    offset: usize,
) -> Option<GuestIpcMappedBuffer> {
    let size_low = u64::from(read_u32(bytes, offset)?);
    let address_low = u64::from(read_u32(bytes, offset.checked_add(4)?)?);
    let descriptor = read_u32(bytes, offset.checked_add(8)?)?;
    // MapAlias attribute[0:1], address[36:38] in bits[2:4],
    // size[32:35] in bits[24:27], address[32:35] in bits[28:31].
    // Atmosphère defines IPC=0, NonSecureIPC=1 and NonDeviceIPC=3.
    let attribute = (descriptor & 0x3) as u8;
    if descriptor & 0x00FF_FFE0 != 0 || attribute == 2 {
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
    Some(GuestIpcMappedBuffer { address, size, attribute })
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
    if request.send_count == 0 && request.pointer_count == 1 && request.receive_count == 0 {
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
    if request.pointer_count == 0 && request.send_count == 1 && request.receive_count == 0 {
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
    Err(HorizonIpcError::UnsupportedMessage)
}

fn select_nvdrv_output_buffer(
    request: &ParsedHipcMessage,
) -> Result<GuestIpcMappedBuffer, HorizonIpcError> {
    if request.send_count > 2 || request.receive_count != 1 {
        return Err(HorizonIpcError::UnsupportedMessage);
    }
    let output = request.receive_buffers[0];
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
    let mut response = [0u8; HIPC_MESSAGE_SIZE];
    let raw_padded = reply.raw_len.checked_add(3)
        .ok_or(HorizonIpcError::InvalidMessage)? & !3usize;
    let has_output_handle = reply.output_handle.is_some();
    let descriptor_end = if has_output_handle { 16usize } else { 8usize };
    let raw_start = if reply.is_tipc {
        descriptor_end
    } else {
        descriptor_end.checked_add(15)
            .ok_or(HorizonIpcError::InvalidMessage)? & !15usize
    };
    let raw_total = raw_start.checked_sub(descriptor_end)
        .and_then(|padding| padding.checked_add(raw_padded))
        .ok_or(HorizonIpcError::InvalidMessage)?;
    if raw_start > HIPC_MESSAGE_SIZE || reply.raw_len > HIPC_MESSAGE_SIZE - raw_start {
        return Err(HorizonIpcError::InvalidMessage);
    }
    let data_words = raw_total / 4;
    if data_words > 0x3FF {
        return Err(HorizonIpcError::InvalidMessage);
    }

    let mut word1 = data_words as u32;
    write_u32(&mut response, 0, u32::from(reply.message_type));
    if let Some((handle, is_copy)) = reply.output_handle {
        word1 |= 1 << 31;
        write_u32(&mut response, 8, if is_copy { 1 << 1 } else { 1 << 5 });
        write_u32(&mut response, 12, handle);
    }
    write_u32(&mut response, 4, word1);
    response[raw_start..raw_start + reply.raw_len]
        .copy_from_slice(&reply.raw[..reply.raw_len]);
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

/// Module-level core-initialization ABI guard.
pub fn abi_self_check() -> bool {
    GuestIpcRuntime::abi_self_check()
}
