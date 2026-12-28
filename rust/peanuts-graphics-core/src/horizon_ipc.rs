//! Bounded Horizon SM/HID/NvDrv IPC for an authenticated guest process.
//!
//! Synchronous HIPC/CMIF supports SM service lookup, the controller/touch HID
//! surface, and the implemented NvDrv device Open/Ioctl/Close/Ioctl2 subset.
//! Per-process NvDrv descriptors are owned by this same IPC runtime and share
//! the same memory/GPU command-state backend as Android's NativeActivity API.
//!
//! TIPC, async IPC, domain input-object transfer, receive-list descriptors,
//! Ioctl3 and unsupported NvDrv device ioctls remain explicitly unsupported.
//! Transfer-memory SVC 0x51/0x52 aliases are backed by shared Rust-owned pages.

use crate::guest_handles::GuestHandleObject;
use crate::guest_gpu_memory_map::GuestGpuMemoryMap;
use crate::guest_memory::{MemoryError, PAGE_SIZE};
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

const SVC_MAP_SHARED_MEMORY: u32 = 0x13;
const SVC_UNMAP_SHARED_MEMORY: u32 = 0x14;
const SVC_CREATE_TRANSFER_MEMORY: u32 = 0x15;
const SVC_MAP_TRANSFER_MEMORY: u32 = 0x51;
const SVC_UNMAP_TRANSFER_MEMORY: u32 = 0x52;
const CUR_PROCESS_HANDLE: u32 = 0xFFFF_8001;
const SVC_CONNECT_TO_NAMED_PORT: u32 = 0x1F;
const SVC_SEND_SYNC_REQUEST: u32 = 0x21;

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
const MAXIMUM_POINTER_BUFFERS: usize = 4;
const MAXIMUM_MAPPED_BUFFERS: usize = 4;
const MAXIMUM_COPY_HANDLES: usize = 4;
const MAXIMUM_MOVE_HANDLES: usize = 4;
const MAXIMUM_SUPPORTED_NPAD_IDS: usize = 9;
const MAXIMUM_NVDRV_IOCTL_BYTES: usize = 64;
const HIPC_MESSAGE_SIZE: usize = 0x100;
const TLS_IPC_BUFFER_OFFSET: u64 = 0x80;
const CMIF_HEADER_SIZE: usize = 0x10;
const DOMAIN_HEADER_SIZE: usize = 0x10;
const POINTER_BUFFER_SIZE: u32 = 0x8000;

const RESULT_SUCCESS: u64 = 0;
const RESULT_NOT_SUPPORTED: u64 = GuestSyncSvcResult::InvalidState as u64;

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
    service: IpcServiceKind,
    domain: bool,
    next_domain_object_id: u32,
    domain_objects: [Option<DomainObject>; MAXIMUM_DOMAIN_OBJECTS],
}

impl IpcSession {
    fn new(object_id: u64, service: IpcServiceKind) -> Self {
        Self {
            object_id,
            service,
            domain: false,
            next_domain_object_id: 2,
            domain_objects: [None; MAXIMUM_DOMAIN_OBJECTS],
        }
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

#[derive(Clone, Copy)]
struct ParsedHipcMessage {
    message_type: u16,
    raw: [u8; HIPC_MESSAGE_SIZE],
    raw_len: usize,
    has_pid: bool,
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
}

#[derive(Clone, Copy)]
struct CmifReply {
    raw: [u8; HIPC_MESSAGE_SIZE],
    raw_len: usize,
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
    /// Hidden writable/readable endpoints for NvDrv's GPU error notifier event.
    /// The readable endpoint is duplicated to the guest by QueryEvent.
    nvdrv_gpu_error_event_handles: Option<(u32, u32)>,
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
            nvdrv_gpu_error_event_handles: None,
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
        let handle = process.insert_session_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        self.sessions[slot] = Some(IpcSession::new(object_id, service));
        Ok((object_id, handle))
    }

    /// Clone a service session for CMIF control commands 2/4. The cloned
    /// session receives a distinct typed guest handle but continues to address
    /// the same process-owned service state (including the shared NvDrv FD table).
    fn clone_session(
        &mut self,
        process: &mut GuestProcessSession,
        source: IpcSession,
    ) -> Result<u32, HorizonIpcError> {
        let Some(slot) = self.sessions.iter().position(Option::is_none) else {
            return Err(HorizonIpcError::LimitReached);
        };
        let object_id = self.allocate_object_id()?;
        let handle = process.insert_session_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        self.sessions[slot] = Some(IpcSession { object_id, ..source });
        Ok(handle)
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

    /// Close NvDrv and its hidden GPU error-event endpoints before the process
    /// handle table is destroyed. The plain close_all entry point remains for
    /// callers that do not own the process synchronization runtime.
    pub fn nvdrv_close_all_with_runtime<M: NvDrvMemoryApi>(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
        memory: &mut M,
    ) -> Result<(), NvDrvError> {
        self.nvdrv.close_all(memory)?;
        self.nvdrv_release_gpu_error_event_handles(process, sync_runtime)
            .map_err(|_| NvDrvError::InvalidHandle)
    }

    pub(crate) fn nvdrv_release_gpu_error_event_handles(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
    ) -> Result<(), HorizonIpcError> {
        if let Some((write_handle, read_handle)) = self.nvdrv_gpu_error_event_handles {
            let write_result = sync_runtime.close_handle(process, write_handle);
            let read_result = sync_runtime.close_handle(process, read_handle);
            let write_closed = matches!(
                write_result,
                GuestSyncSvcResult::Success | GuestSyncSvcResult::InvalidHandle
            );
            let read_closed = matches!(
                read_result,
                GuestSyncSvcResult::Success | GuestSyncSvcResult::InvalidHandle
            );
            if !write_closed || !read_closed {
                return Err(HorizonIpcError::InvalidHandle);
            }
            self.nvdrv_gpu_error_event_handles = None;
        }
        Ok(())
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
            let Some(session) = slot.as_ref() else { continue; };
            let object = GuestHandleObject::Session { object_id: session.object_id };
            if process.handle_object_reference_count(object) == 0 {
                *slot = None;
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
        let request = match parse_hipc_request(command_buffer_address, &request_bytes) {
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
        let reply = match request.message_type {
            HIPC_CMIF_CONTROL | HIPC_CMIF_CONTROL_WITH_CONTEXT => {
                if request.pointer_count != 0 || request.send_count != 0
                    || request.receive_count != 0 || request.copy_count != 0
                    || request.move_count != 0
                {
                    return GuestSyncSvcResult::InvalidState as u32;
                }
                self.dispatch_control(process, session_index, &request)
            }
            HIPC_CMIF_REQUEST | HIPC_CMIF_REQUEST_WITH_CONTEXT => {
                self.dispatch_cmif(
                    process, session_index, &request, sync_runtime, gpu_memory_map, maxwell,
                )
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

    fn dispatch_control(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        request: &ParsedHipcMessage,
    ) -> Result<CmifReply, HorizonIpcError> {
        if request.raw_len < CMIF_HEADER_SIZE
            || read_u32(&request.raw, 0) != Some(CMIF_SFCI)
            || request.pointer_count != 0
            || request.send_count != 0
            || request.receive_count != 0
            || request.copy_count != 0
            || request.move_count != 0
        {
            return Err(HorizonIpcError::InvalidMessage);
        }
        let command_id = read_u32(&request.raw, 8).ok_or(HorizonIpcError::InvalidMessage)?;
        let expected_len = match command_id {
            2 | 0 | 3 => CMIF_HEADER_SIZE,
            4 => CMIF_HEADER_SIZE + 4,
            _ => return Err(HorizonIpcError::UnsupportedMessage),
        };
        if request.raw_len != expected_len {
            return Err(HorizonIpcError::InvalidMessage);
        }
        let source = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .copied()
            .ok_or(HorizonIpcError::InvalidHandle)?;
        let mut body = [0u8; 8];
        let mut output_handle = None;
        let body_len = match command_id {
            // ConvertSessionToDomain; the root service is domain object 1.
            0 => {
                let session = self.sessions.get_mut(session_index)
                    .and_then(Option::as_mut)
                    .ok_or(HorizonIpcError::InvalidHandle)?;
                session.domain = true;
                write_u32(&mut body, 0, 1);
                4
            }
            // CloneCurrentObject. libnx uses this to obtain independent
            // service handles while keeping the same process-owned service.
            2 => {
                let handle = self.clone_session(process, source)?;
                output_handle = Some((handle, false));
                0
            }
            // CloneCurrentObjectEx(tag). Current Switch service implementations
            // do not use the tag for routing; preserve the accepted ABI value.
            4 => {
                let _tag = read_u32(&request.raw, CMIF_HEADER_SIZE)
                    .ok_or(HorizonIpcError::InvalidMessage)?;
                let handle = self.clone_session(process, source)?;
                output_handle = Some((handle, false));
                0
            }
            // QueryPointerBufferSize
            3 => {
                write_u32(&mut body, 0, POINTER_BUFFER_SIZE);
                4
            }
            _ => return Err(HorizonIpcError::UnsupportedMessage),
        };
        let mut reply = CmifReply::empty();
        reply.output_handle = output_handle;
        reply.raw_len = build_cmif_response(false, RESULT_SUCCESS, &body[..body_len], &[], &mut reply.raw)?;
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
            if request.raw_len < DOMAIN_HEADER_SIZE + CMIF_HEADER_SIZE {
                return Err(HorizonIpcError::InvalidMessage);
            }
            let domain_word = read_u32(&request.raw, 0).ok_or(HorizonIpcError::InvalidMessage)?;
            let domain_command = (domain_word & 0xFF) as u8;
            let input_object_count = ((domain_word >> 8) & 0xFF) as usize;
            let payload_size = ((domain_word >> 16) & 0xFFFF) as usize;
            let object_id = read_u32(&request.raw, 4).ok_or(HorizonIpcError::InvalidMessage)?;
            if input_object_count != 0 {
                return Err(HorizonIpcError::UnsupportedMessage);
            }
            if domain_command == 2 {
                if object_id == 1 {
                    return Err(HorizonIpcError::InvalidMessage);
                }
                if request.pointer_count != 0 || request.send_count != 0
                    || request.receive_count != 0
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
            if domain_command != 1 || payload_size < CMIF_HEADER_SIZE
                || DOMAIN_HEADER_SIZE.checked_add(payload_size)
                    .map_or(true, |end| end > request.raw_len)
            {
                return Err(HorizonIpcError::InvalidMessage);
            }
            (true, object_id, DOMAIN_HEADER_SIZE, payload_size)
        } else {
            (false, 0, 0, request.raw_len)
        };

        let service = self.session_object_service(session_index, domain_object_id)?;
        if service != IpcServiceKind::NvDrv
            && (request.send_count != 0 || request.receive_count != 0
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
                self.dispatch_nvdrv_cmif_with_runtime(
                    process, request, command_id, payload,
                    gpu_memory_map, maxwell, sync_runtime, &mut output_handle,
                    &mut body, &mut body_len,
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
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut output_handle = None;
        self.dispatch_nvdrv_cmif_with_runtime(
            process, request, command_id, payload, gpu_memory_map, maxwell,
            &mut sync_runtime, &mut output_handle, body, body_len,
        )
    }

    fn dispatch_nvdrv_cmif_with_runtime(
        &mut self,
        process: &mut GuestProcessSession,
        request: &ParsedHipcMessage,
        command_id: u32,
        payload: &[u8],
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
        sync_runtime: &mut GuestSyncRuntime,
        output_handle: &mut Option<(u32, bool)>,
        body: &mut [u8; 16],
        body_len: &mut usize,
    ) -> Result<(), HorizonIpcError> {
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
                let was_gpu_channel = self.nvdrv.is_nvhost_gpu_fd(fd);
                let result = {
                    let mut memory = ProcessNvDrvMemoryApi::new(
                        process, gpu_memory_map, maxwell,
                    );
                    self.nvdrv.close(fd, &mut memory)
                };
                if result.is_ok()
                    && was_gpu_channel
                    && self.nvdrv.open_nvhost_gpu_fd_count() == 0
                {
                    self.nvdrv_release_gpu_error_event_handles(process, sync_runtime)?;
                }
                let code = result.map_or_else(|error| error.result(), |_| NvResultCode::Success);
                write_u32(body, 0, code as u32);
                *body_len = 4;
            }
            // INvDrvServices::QueryEvent(fd, event_id) -> copy event handle + nv_result.
            // libnx requests NvEventId_Gpu_ErrorNotifier (3) during GPU channel creation.
            4 => {
                validate_nvdrv_payload(payload, 8)?;
                if request.has_pid
                    || request.send_count != 0
                    || request.receive_count != 0
                    || request.pointer_count != 0
                    || request.copy_count != 0
                    || request.move_count != 0
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                let fd = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let event_id = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                let result = if event_id != 3 {
                    NvResultCode::NotSupported
                } else if !self.nvdrv.is_nvhost_gpu_fd(fd) {
                    NvResultCode::InvalidState
                } else {
                    let read_handle = match self.nvdrv_gpu_error_event_handles {
                        Some((_, read_handle)) => read_handle,
                        None => {
                            let (write_handle, read_handle) = sync_runtime
                                .create_event_pair(process, false)
                                .map_err(|_| HorizonIpcError::OutOfResource)?;
                            self.nvdrv_gpu_error_event_handles = Some((write_handle, read_handle));
                            read_handle
                        }
                    };
                    let guest_handle = sync_runtime.duplicate_handle(process, read_handle)
                        .map_err(|_| HorizonIpcError::OutOfResource)?;
                    *output_handle = Some((guest_handle, true));
                    NvResultCode::Success
                };
                write_u32(body, 0, result as u32);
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
                if reply.result != NvResultCode::Success
                    && self.nvdrv.nvhost_gpu_error_notifier_enabled(fd)
                {
                    if let Some((write_handle, _)) = self.nvdrv_gpu_error_event_handles {
                        let _ = sync_runtime.signal_event(process, write_handle);
                    }
                }
                if !reply.output.is_empty() {
                    if reply.output.len() > 24 || reply.output.len() as u64 > output_buffer.size {
                        return Err(HorizonIpcError::InvalidMessage);
                    }
                    write_nvdrv_output(process, output_buffer, &reply.output)?;
                }
                write_u32(body, 0, reply.result as u32);
                *body_len = 4;
            }
            // INvDrvServices::SetClientPID(appletResourceUserId), used by libnx.
            8 => {
                if !request.has_pid
                    || request.pointer_count != 0
                    || request.send_count != 0
                    || request.receive_count != 0
                    || request.copy_count != 0
                    || request.move_count != 0
                {
                    return Err(HorizonIpcError::UnsupportedMessage);
                }
                validate_nvdrv_payload(payload, 8)?;
                let aruid = read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                let result = self.nvdrv.set_client_aruid(aruid)
                    .map_or_else(|error| error.result(), |_| NvResultCode::Success);
                write_u32(body, 0, result as u32);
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
            && SVC_MAP_SHARED_MEMORY == 0x13
            && SVC_UNMAP_SHARED_MEMORY == 0x14
            && SVC_CREATE_TRANSFER_MEMORY == 0x15
            && SVC_MAP_TRANSFER_MEMORY == 0x51
            && SVC_UNMAP_TRANSFER_MEMORY == 0x52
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
    let receive_list_count = ((word1 >> 10) & 0xF) as usize;
    let has_handle_desc = (word1 & (1 << 31)) != 0;
    if pointer_count > MAXIMUM_POINTER_BUFFERS
        || send_count > MAXIMUM_MAPPED_BUFFERS
        || receive_count > MAXIMUM_MAPPED_BUFFERS
        || exchange_count != 0
        || receive_list_count != 0
        || (word1 & 0x7FFF_C000) != 0
    {
        return None;
    }

    let mut cursor = 8usize;
    let mut has_pid = false;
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
            cursor = cursor.checked_add(8)?;
        }
        for handle in copy_handles.iter_mut().take(copy_count) {
            *handle = read_u32(bytes, cursor)?;
            if *handle == 0 { return None; }
            cursor = cursor.checked_add(4)?;
        }
        for handle in move_handles.iter_mut().take(move_count) {
            *handle = read_u32(bytes, cursor)?;
            if *handle == 0 { return None; }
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
    if cursor > HIPC_MESSAGE_SIZE {
        return None;
    }

    // CloseSession requests are allowed to carry no raw CMIF payload.
    // The CMIF parser only strips alignment padding when DataWordsCount > 0.
    let (raw_start, raw_len) = if raw_total == 0 {
        (cursor, 0)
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
    })
}

#[cfg(test)]
mod copy_handle_descriptor_tests {
    use super::*;

    fn ready_test_process() -> GuestProcessSession {
        use crate::guest_memory::{GuestMemory, Permissions};
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x66).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process
    }

    fn control_request(command_id: u32, tag: Option<u32>) -> ParsedHipcMessage {
        let mut raw = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut raw, 0, CMIF_SFCI);
        write_u32(&mut raw, 8, command_id);
        if let Some(tag) = tag {
            write_u32(&mut raw, CMIF_HEADER_SIZE, tag);
        }
        ParsedHipcMessage {
            message_type: HIPC_CMIF_CONTROL,
            raw,
            raw_len: CMIF_HEADER_SIZE + if tag.is_some() { 4 } else { 0 },
            has_pid: false,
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
        }
    }

    #[test]
    fn libnx_control_clone_ex_returns_a_move_handle_and_shares_nvdrv_service_state() {
        let mut process = ready_test_process();
        let mut runtime = GuestIpcRuntime::new();
        let (original_object_id, original_handle) =
            runtime.insert_session(&mut process, IpcServiceKind::NvDrv).unwrap();
        let original_index = runtime.session_index_for_handle(&process, original_handle).unwrap();
        let request = control_request(4, Some(1));

        let reply = runtime.dispatch_control(&mut process, original_index, &request).unwrap();
        let (cloned_handle, is_copy) = reply.output_handle.expect("clone returns a handle");
        assert!(!is_copy, "CMIF CloneCurrentObjectEx returns a move handle");
        assert_eq!(reply.raw_len, CMIF_HEADER_SIZE);
        assert_eq!(read_u32(&reply.raw, 0), Some(CMIF_SFCO));

        let cloned_index = runtime.session_index_for_handle(&process, cloned_handle).unwrap();
        let cloned = runtime.sessions[cloned_index].expect("cloned session remains live");
        assert_ne!(cloned.object_id, original_object_id);
        assert_eq!(cloned.service as u8, IpcServiceKind::NvDrv as u8);

        let fd = runtime.nvdrv.open(NvDrvDevice::NvMap).unwrap();
        assert_eq!(runtime.nvdrv.open_file_count(), 1);
        assert_eq!(runtime.nvdrv.open_file_count(), 1, "both sessions share one NvDrv manager");
        process.close_handle(cloned_handle).unwrap();
        runtime.prune_orphaned_sessions(&process);
        assert!(runtime.session_index_for_handle(&process, cloned_handle).is_err());
        assert_eq!(runtime.nvdrv.open_file_count(), 1, "closing the cloned service handle does not close device FDs");
        assert!(fd > 0);
    }

    #[test]
    fn libnx_control_clone_current_object_returns_a_move_handle() {
        let mut process = ready_test_process();
        let mut runtime = GuestIpcRuntime::new();
        let (_, original_handle) =
            runtime.insert_session(&mut process, IpcServiceKind::NvDrv).unwrap();
        let index = runtime.session_index_for_handle(&process, original_handle).unwrap();
        let request = control_request(2, None);
        let reply = runtime.dispatch_control(&mut process, index, &request).unwrap();
        assert!(matches!(reply.output_handle, Some((_, false))));
    }

    #[test]
    fn libnx_set_client_pid_binds_aruid_only_with_pid_descriptor() {
        let mut process = ready_test_process();
        let mut runtime = GuestIpcRuntime::new();
        let mut request = control_request(8, None);
        request.message_type = HIPC_CMIF_REQUEST;
        request.has_pid = true;
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 16];
        let mut body_len = 0usize;
        let aruid = 0x1122_3344_5566_7788u64;
        runtime.dispatch_nvdrv_cmif(
            &mut process, &request, 8, &aruid.to_le_bytes(),
            &mut gpu_memory_map, &mut maxwell, &mut body, &mut body_len,
        ).unwrap();
        assert_eq!(body_len, 4);
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        assert_eq!(runtime.nvdrv.client_aruid(), Some(aruid));

        request.has_pid = false;
        let mut rejected_body = [0u8; 16];
        let mut rejected_len = 0usize;
        assert_eq!(
            runtime.dispatch_nvdrv_cmif(
                &mut process, &request, 8, &aruid.to_le_bytes(),
                &mut gpu_memory_map, &mut maxwell, &mut rejected_body, &mut rejected_len,
            ),
            Err(HorizonIpcError::UnsupportedMessage),
        );
        assert_eq!(runtime.nvdrv.client_aruid(), Some(aruid));
    }

    #[test]
    fn libnx_query_event_returns_copyable_gpu_error_event() {
        let mut process = ready_test_process();
        let mut runtime = GuestIpcRuntime::new();
        let fd = runtime.nvdrv.open(NvDrvDevice::NvHostGpu).unwrap();
        let request = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE,
            has_pid: false,
            copy_handles: [0; 4],
            copy_count: 0,
            move_handles: [0; MAXIMUM_MOVE_HANDLES],
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
        };
        let payload = [fd.to_le_bytes(), 3u32.to_le_bytes()].concat();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut body = [0u8; 16];
        let mut body_len = 0usize;
        let mut output_handle = None;

        runtime.dispatch_nvdrv_cmif_with_runtime(
            &mut process,
            &request,
            4,
            &payload,
            &mut gpu_memory_map,
            &mut maxwell,
            &mut sync_runtime,
            &mut output_handle,
            &mut body,
            &mut body_len,
        ).unwrap();

        assert_eq!(body_len, 4);
        assert_eq!(read_u32(&body, 0), Some(NvResultCode::Success as u32));
        let (first_read_handle, is_copy) = output_handle.expect("QueryEvent returns a copy handle");
        assert!(is_copy);
        let (write_handle, hidden_read_handle) = runtime.nvdrv_gpu_error_event_handles.unwrap();
        assert_ne!(first_read_handle, hidden_read_handle);
        assert_eq!(sync_runtime.is_signaled(&process, first_read_handle), Ok(false));

        // Repeated QueryEvent calls return additional aliases to the same event.
        output_handle = None;
        runtime.dispatch_nvdrv_cmif_with_runtime(
            &mut process,
            &request,
            4,
            &payload,
            &mut gpu_memory_map,
            &mut maxwell,
            &mut sync_runtime,
            &mut output_handle,
            &mut body,
            &mut body_len,
        ).unwrap();
        let (second_read_handle, is_copy) = output_handle.expect("second copy handle");
        assert!(is_copy);
        assert_ne!(first_read_handle, second_read_handle);

        assert_eq!(sync_runtime.signal_event(&process, write_handle), GuestSyncSvcResult::Success);
        assert_eq!(sync_runtime.is_signaled(&process, first_read_handle), Ok(true));
        assert_eq!(sync_runtime.is_signaled(&process, second_read_handle), Ok(true));

        assert!(runtime.nvdrv_release_gpu_error_event_handles(
            &mut process,
            &mut sync_runtime,
        ).is_ok());
        assert!(runtime.nvdrv_gpu_error_event_handles.is_none());
        assert_eq!(sync_runtime.close_handle(&mut process, first_read_handle), GuestSyncSvcResult::Success);
        assert_eq!(sync_runtime.close_handle(&mut process, second_read_handle), GuestSyncSvcResult::Success);
    }

    #[test]
    fn guest_send_sync_request_svc_routes_nvdrv_ioctl2_gpfifo_submission_from_tls() {
        use crate::guest_memory::{GuestMemory, MEMORY_ATTRIBUTE_UNCACHED, Permissions};
        use crate::guest_process::GuestThreadState;
        use crate::maxwell_vulkan_graphics_pipeline::MaxwellBringupTriangleFixture;
        use crate::nvdrv::{
            NVGPU_AS_FLAG_FIXED_OFFSET, NVGPU_AS_IOCTL_ALLOC_AS_EX,
            NVGPU_AS_IOCTL_BIND_CHANNEL, NVGPU_AS_IOCTL_MAP_BUFFER_EX,
            NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO, NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD,
            NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, NVMAP_ALLOC_FLAG_READ_WRITE,
            NVMAP_ALLOC_FLAG_WAS_UNCACHED, NVMAP_IOC_ALLOC, NVMAP_IOC_CREATE,
        };
        use crate::nvhost_syncpoint::NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET;

        let fixture = MaxwellBringupTriangleFixture::new();
        let vertex_cpu_va = 0x10_000u64;
        let index_cpu_va = 0x11_000u64;
        let push_cpu_va = 0x12_000u64;
        let push_gpu_va = 0x22_0000u64;
        let push_bytes: Vec<u8> = fixture.pushbuffer_words.iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();

        let mut memory = GuestMemory::new(8 * 1024 * 1024).unwrap();
        const NOP: u32 = 0xD503_201F;
        let code: Vec<u8> = [NOP].into_iter().flat_map(u32::to_le_bytes).collect();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code)).unwrap();
        for address in [0x40_000u64, 0x50_000, 0x51_000, 0x52_000] {
            memory.map(address, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        }

        let mut vertex_page = vec![0u8; PAGE_SIZE];
        vertex_page[..fixture.vertex_bytes.len()].copy_from_slice(&fixture.vertex_bytes);
        memory.map(vertex_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&vertex_page)).unwrap();
        memory.set_memory_attribute(
            vertex_cpu_va, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_UNCACHED,
        ).unwrap();

        let mut index_page = vec![0u8; PAGE_SIZE];
        index_page[..fixture.index_bytes.len()].copy_from_slice(&fixture.index_bytes);
        memory.map(index_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&index_page)).unwrap();
        memory.set_memory_attribute(
            index_cpu_va, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_UNCACHED,
        ).unwrap();

        let mut push_page = vec![0u8; PAGE_SIZE];
        push_page[..push_bytes.len()].copy_from_slice(&push_bytes);
        memory.map(push_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&push_page)).unwrap();
        memory.set_memory_attribute(
            push_cpu_va, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_UNCACHED,
        ).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x77).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let tls_address = process.address_space_mut().unwrap()
            .allocate_thread_local_region().unwrap();
        process.add_thread(
            1, Default::default(), GuestThreadState::Ready, 20, 0,
        ).unwrap();
        process.set_thread_resource_lease(1, Some(0), Some(tls_address)).unwrap();
        let ipc_buffer = tls_address.checked_add(TLS_IPC_BUFFER_OFFSET).unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let (_, session_handle) =
            runtime.insert_session(&mut process, IpcServiceKind::NvDrv).unwrap();
        let nvmap_fd = runtime.nvdrv_open(NvDrvDevice::NvMap).unwrap();
        let as_fd = runtime.nvdrv_open(NvDrvDevice::NvHostAsGpu).unwrap();
        let gpu_fd = runtime.nvdrv_open(NvDrvDevice::NvHostGpu).unwrap();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();

        {
            let mut memory_api = ProcessNvDrvMemoryApi::new(
                &process, &mut gpu_memory_map, &mut maxwell,
            );
            // Configure the same guest address space and mapped pushbuffer,
            // vertex and index resources used by the NvDrv decoder regression.
            let mut as_ex = [0u8; 40];
            write_u32(&mut as_ex, 0, 0x1_0000);
            write_u64(&mut as_ex, 16, 0x10_0000);
            write_u64(&mut as_ex, 24, 0x40_0000);
            write_u64(&mut as_ex, 32, 0x30_0000);
            assert_eq!(
                runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX, &as_ex, &mut memory_api).result,
                NvResultCode::Success,
            );

            let mut map_page = |cpu_va: u64, gpu_va: u64| {
                let mut create = [0u8; 8];
                write_u32(&mut create, 0, PAGE_SIZE as u32);
                let created = runtime.nvdrv_ioctl(nvmap_fd, NVMAP_IOC_CREATE, &create, &mut memory_api);
                assert_eq!(created.result, NvResultCode::Success);
                let handle = read_u32(&created.output, 4).unwrap();

                let mut alloc = [0u8; 32];
                write_u32(&mut alloc, 0, handle);
                write_u32(
                    &mut alloc, 8,
                    NVMAP_ALLOC_FLAG_READ_WRITE | NVMAP_ALLOC_FLAG_WAS_UNCACHED,
                );
                write_u32(&mut alloc, 12, PAGE_SIZE as u32);
                write_u64(&mut alloc, 24, cpu_va);
                assert_eq!(
                    runtime.nvdrv_ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &alloc, &mut memory_api).result,
                    NvResultCode::Success,
                );

                let mut map = [0u8; 40];
                write_u32(&mut map, 0, NVGPU_AS_FLAG_FIXED_OFFSET);
                write_u32(&mut map, 4, u32::MAX);
                write_u32(&mut map, 8, handle);
                write_u64(&mut map, 24, PAGE_SIZE as u64);
                write_u64(&mut map, 32, gpu_va);
                assert_eq!(
                    runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map, &mut memory_api).result,
                    NvResultCode::Success,
                );
            };
            map_page(vertex_cpu_va, fixture.vertex_gpu_va);
            map_page(index_cpu_va, fixture.index_gpu_va);
            map_page(push_cpu_va, push_gpu_va);

            assert_eq!(
                runtime.nvdrv_ioctl(
                    gpu_fd, NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD,
                    &nvmap_fd.to_le_bytes(), &mut memory_api,
                ).result,
                NvResultCode::Success,
            );
            assert_eq!(
                runtime.nvdrv_ioctl(
                    as_fd, NVGPU_AS_IOCTL_BIND_CHANNEL,
                    &gpu_fd.to_le_bytes(), &mut memory_api,
                ).result,
                NvResultCode::Success,
            );
            let mut alloc_gpfifo = [0u8; 8];
            write_u32(&mut alloc_gpfifo, 0, 16);
            assert_eq!(
                runtime.nvdrv_ioctl(
                    gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO,
                    &alloc_gpfifo, &mut memory_api,
                ).result,
                NvResultCode::Success,
            );
        }

        let mut ioctl_header = [0u8; 24];
        write_u32(&mut ioctl_header, 8, 1);
        write_u32(&mut ioctl_header, 12, NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET);
        let mut gpfifo_entry = [0u8; 8];
        write_u32(&mut gpfifo_entry, 0, push_gpu_va as u32);
        write_u32(
            &mut gpfifo_entry,
            4,
            (((push_gpu_va >> 32) as u32) & 0xff)
                | ((fixture.pushbuffer_words.len() as u32) << crate::nvdrv::NVGPU_GPFIFO_ENTRY_SIZE_SHIFT),
        );
        process.address_space_mut().unwrap().write(0x50_000, &ioctl_header).unwrap();
        process.address_space_mut().unwrap().write(0x51_000, &gpfifo_entry).unwrap();
        process.address_space_mut().unwrap().write(0x52_000, &[0u8; 24]).unwrap();

        // Build a real guest HIPC message: two send Map2 descriptors (ioctl
        // header and inline GPFIFO entries), one receive Map2 descriptor, then
        // the NvDrv CMIF Ioctl2(fd, 0xC018481B) request in the TLS payload.
        let mut request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(
            &mut request,
            0,
            HIPC_CMIF_REQUEST as u32 | (2 << 20) | (1 << 24),
        );
        let descriptor_end = 8 + 3 * 12;
        let raw_start = (((ipc_buffer as usize) + descriptor_end + 15) & !15usize)
            - ipc_buffer as usize;
        let raw_padding = raw_start - descriptor_end;
        let raw_size = raw_padding + CMIF_HEADER_SIZE + 8;
        assert_eq!(raw_size % 4, 0);
        write_u32(&mut request, 4, (raw_size / 4) as u32);

        // Map2 entries are {size_low, address_low, attribute/address/size high}.
        for (offset, address, size) in [
            (8usize, 0x50_000u64, 24u32),
            (20usize, 0x51_000u64, 8u32),
            (32usize, 0x52_000u64, 24u32),
        ] {
            write_u32(&mut request, offset, size);
            write_u32(&mut request, offset + 4, address as u32);
            write_u32(&mut request, offset + 8, 0);
        }
        write_u32(&mut request, raw_start, CMIF_SFCI);
        write_u32(&mut request, raw_start + 8, 11);
        write_u32(&mut request, raw_start + CMIF_HEADER_SIZE, gpu_fd);
        write_u32(
            &mut request,
            raw_start + CMIF_HEADER_SIZE + 4,
            NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2,
        );
        process.address_space_mut().unwrap().write(ipc_buffer, &request).unwrap();

        let mut sync_runtime = GuestSyncRuntime::new();
        let mut context = GuestSvcContext {
            thread_id: 1,
            x: [u64::from(session_handle), 0, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let dispatch = runtime.dispatch_svc(
            &mut process,
            1,
            SVC_SEND_SYNC_REQUEST,
            &mut context,
            &mut sync_runtime,
            &mut gpu_memory_map,
            &mut maxwell,
        );
        assert_eq!(
            dispatch.map(|result| result.disposition),
            Some(GuestSvcDisposition::Handled),
        );
        assert_eq!(context.x[0], GuestSyncSvcResult::Success as u32 as u64);

        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        process.address_space().unwrap().read(ipc_buffer, &mut response).unwrap();
        assert_eq!(read_u32(&response, 0), Some(HIPC_CMIF_RESPONSE as u32));
        assert_eq!(read_u32(&response, 16), Some(CMIF_SFCO));
        assert_eq!(read_u32(&response, 24), Some(0));
        assert_eq!(read_u32(&response, 32), Some(NvResultCode::Success as u32));

        let mut ioctl_output = [0u8; 24];
        process.address_space().unwrap().read(0x52_000, &mut ioctl_output).unwrap();
        assert_eq!(read_u32(&ioctl_output, 16), Some(0));
        assert_eq!(read_u32(&ioctl_output, 20), Some(1));
        assert_eq!(runtime.nvdrv_pending_gpu_submission_count(), 1);
        assert_eq!(runtime.nvdrv_syncpoint_read_max(0), Ok(1));
        assert_eq!(runtime.nvdrv_syncpoint_read(0), Ok(0));

        let submission_ids = runtime.nvdrv_take_pending_gpu_submission_ids();
        assert_eq!(submission_ids.len(), 1);
        let retired = runtime.nvdrv_complete_gpu_submission(submission_ids[0]).unwrap();
        assert_eq!(retired, vec![crate::nvhost_syncpoint::NvHostFence { id: 0, value: 1 }]);
        assert_eq!(runtime.nvdrv_syncpoint_read(0), Ok(1));
    }

    #[test]
    fn guest_send_sync_request_svc_clones_nvdrv_and_sets_client_aruid() {
        use crate::guest_memory::{GuestMemory, Permissions};
        use crate::guest_process::GuestThreadState;

        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x66).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let tls_address = process.address_space_mut().unwrap()
            .allocate_thread_local_region().unwrap();
        process.add_thread(1, Default::default(), GuestThreadState::Ready, 20, 0).unwrap();
        process.set_thread_resource_lease(1, Some(0), Some(tls_address)).unwrap();
        let ipc_buffer = tls_address.checked_add(TLS_IPC_BUFFER_OFFSET).unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let (_, root_handle) = runtime.insert_session(&mut process, IpcServiceKind::NvDrv).unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut context = GuestSvcContext {
            thread_id: 1,
            x: [u64::from(root_handle), 0, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };

        // Guest TLS HIPC control request: CloneCurrentObjectEx(tag=1).
        let mut clone_request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut clone_request, 0, HIPC_CMIF_CONTROL as u32);
        // TLS-relative alignment adds eight bytes before the CMIF header.
        write_u32(&mut clone_request, 4, 7);
        write_u32(&mut clone_request, 16, CMIF_SFCI);
        write_u32(&mut clone_request, 24, 4);
        write_u32(&mut clone_request, 32, 1);
        process.address_space_mut().unwrap().write(ipc_buffer, &clone_request).unwrap();

        let dispatch = runtime.dispatch_svc(
            &mut process, 1, SVC_SEND_SYNC_REQUEST, &mut context,
            &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
        );
        assert_eq!(dispatch.map(|result| result.disposition), Some(GuestSvcDisposition::Handled));
        assert_eq!(context.x[0], GuestSyncSvcResult::Success as u32 as u64);

        let mut response = [0u8; HIPC_MESSAGE_SIZE];
        process.address_space().unwrap().read(ipc_buffer, &mut response).unwrap();
        assert_eq!(read_u32(&response, 0), Some(HIPC_CMIF_RESPONSE as u32));
        assert_eq!(read_u32(&response, 8), Some(1 << 5), "clone must return one HIPC move handle");
        let cloned_handle = read_u32(&response, 12).unwrap();
        let cloned_index = runtime.session_index_for_handle(&process, cloned_handle).unwrap();
        assert_eq!(
            runtime.session_object_service(cloned_index, 0),
            Ok(IpcServiceKind::NvDrv),
        );

        // libnx SetClientPID request: PID handle descriptor plus ARUID payload.
        let aruid = 0x1122_3344_5566_7788u64;
        let mut set_pid_request = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut set_pid_request, 0, HIPC_CMIF_REQUEST as u32);
        write_u32(&mut set_pid_request, 4, (1 << 31) | 9);
        write_u32(&mut set_pid_request, 8, 1); // has PID descriptor
        write_u64(&mut set_pid_request, 12, 0x66); // guest process ID
        // Twelve bytes of descriptor/alignment padding place CMIF at offset 32.
        write_u32(&mut set_pid_request, 32, CMIF_SFCI);
        write_u32(&mut set_pid_request, 40, 8);
        write_u64(&mut set_pid_request, 48, aruid);
        process.address_space_mut().unwrap().write(ipc_buffer, &set_pid_request).unwrap();
        context.x[0] = u64::from(cloned_handle);

        let dispatch = runtime.dispatch_svc(
            &mut process, 1, SVC_SEND_SYNC_REQUEST, &mut context,
            &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
        );
        assert_eq!(dispatch.map(|result| result.disposition), Some(GuestSvcDisposition::Handled));
        assert_eq!(context.x[0], GuestSyncSvcResult::Success as u32 as u64);
        process.address_space().unwrap().read(ipc_buffer, &mut response).unwrap();
        assert_eq!(read_u32(&response, 16), Some(CMIF_SFCO));
        assert_eq!(read_u32(&response, 32), Some(NvResultCode::Success as u32));
        assert_eq!(runtime.nvdrv.client_aruid(), Some(aruid));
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
            has_pid: false,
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
            has_pid: false,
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
    if reply.raw_len > HIPC_MESSAGE_SIZE - 16 {
        return Err(HorizonIpcError::InvalidMessage);
    }
    let mut response = [0u8; HIPC_MESSAGE_SIZE];
    let raw_padded = reply.raw_len.checked_add(3)
        .ok_or(HorizonIpcError::InvalidMessage)? & !3usize;
    let data_words = (raw_padded + 16) / 4;
    if data_words > 0x3FF {
        return Err(HorizonIpcError::InvalidMessage);
    }
    let mut word1 = data_words as u32 | (2 << 10);
    write_u32(&mut response, 0, HIPC_CMIF_RESPONSE as u32);
    if let Some((handle, is_copy)) = reply.output_handle {
        word1 |= 1 << 31;
        write_u32(&mut response, 8, if is_copy { 1 << 1 } else { 1 << 5 });
        write_u32(&mut response, 12, handle);
    }
    write_u32(&mut response, 4, word1);
    response[16..16 + reply.raw_len].copy_from_slice(&reply.raw[..reply.raw_len]);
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
