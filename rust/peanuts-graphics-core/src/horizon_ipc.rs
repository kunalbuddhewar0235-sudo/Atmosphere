#![allow(clippy::items_after_test_module)] // Keep focused subsystem regression modules beside the state and ABI they verify.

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
use crate::horizon_am::{
    AmServiceState, AF_CMD_GET_DESIRED_LANGUAGE, AF_CMD_GET_PSEUDO_DEVICE_ID,
    AF_CMD_NOTIFY_RUNNING, APPLET_FOCUS_STATE_IN_FOCUS, APPLET_OE_CMD_OPEN_APPLICATION_PROXY,
    APPLET_OPERATION_MODE_HANDHELD, APPLET_PERFORMANCE_MODE_NORMAL, CSG_CMD_GET_CURRENT_FOCUS_STATE,
    CSG_CMD_GET_EVENT_HANDLE, CSG_CMD_GET_OPERATION_MODE, CSG_CMD_GET_PERFORMANCE_MODE,
    CSG_CMD_RECEIVE_MESSAGE, IAPP_PROXY_CMD_GET_APPLICATION_FUNCTIONS,
    IAPP_PROXY_CMD_GET_COMMON_STATE_GETTER, IAPP_PROXY_CMD_GET_SELF_CONTROLLER,
    IAPP_PROXY_CMD_GET_WINDOW_CONTROLLER, RESULT_AM_NO_MESSAGES, SC_CMD_CREATE_MANAGED_DISPLAY_LAYER,
    SC_CMD_EXIT, SC_CMD_LOCK_EXIT, SC_CMD_SET_FOCUS_HANDLING_MODE,
    SC_CMD_SET_OPERATION_MODE_CHANGED_NOTIFICATION, SC_CMD_SET_OUT_OF_FOCUS_SUSPENDING_ENABLED,
    SC_CMD_SET_PERFORMANCE_MODE_CHANGED_NOTIFICATION, SC_CMD_UNLOCK_EXIT,
    WC_CMD_ACQUIRE_FOREGROUND_RIGHTS, WC_CMD_GET_APPLET_RESOURCE_USER_ID,
};
use crate::horizon_audren::{
    AudioRendererParameter, AudrenServiceState, AUDREN_CMD_GET_STATE,
    AUDREN_CMD_QUERY_SYSTEM_EVENT, AUDREN_CMD_REQUEST_UPDATE_AUTO, AUDREN_CMD_REQUEST_UPDATE_OLD,
    AUDREN_CMD_SET_RENDERING_TIME_LIMIT, AUDREN_CMD_START, AUDREN_CMD_STOP,
    AUDREN_MGR_CMD_GET_WORK_BUFFER_SIZE, AUDREN_MGR_CMD_OPEN_AUDIO_RENDERER,
    AUDREN_PARAMETER_BYTES, AUDREN_UPDATE_HEADER_BYTES,
};
use crate::horizon_fsp::{
    FspServiceState, FSP_CMD_OPEN_DATA_STORAGE_BY_CURRENT_PROCESS, FSP_CMD_OPEN_DATA_STORAGE_BY_DATA_ID,
    FSP_CMD_SET_CURRENT_PROCESS,
    ISTORAGE_CMD_GET_SIZE, ISTORAGE_CMD_READ, RESULT_FS_OUT_OF_RANGE,
    RESULT_FS_TARGET_NOT_FOUND,
};
use crate::horizon_nvnflinger::{
    build_native_window_parcel, NvnFlingerState, BINDER_CMD_ADJUST_REFCOUNT,
    BINDER_CMD_GET_NATIVE_HANDLE, BINDER_CMD_TRANSACT_PARCEL, BINDER_CMD_TRANSACT_PARCEL_AUTO,
    IGBP_BINDER_ID, PARCEL_MAX_PAYLOAD,
};
use crate::horizon_svc::{
    GuestSvcContext, GuestSvcDisposition, GuestSvcResult, HorizonMemorySvcResult,
};
use crate::horizon_sys_services::{
    build_default_profile_base, build_device_nickname, build_firmware_version,
    current_unix_seconds, SysServicesState, ACC_CMD_GET_LAST_OPENED_USER, ACC_CMD_GET_PROFILE,
    ACC_CMD_GET_USER_COUNT, ACC_CMD_INIT_APP_INFO_NEW, ACC_CMD_INIT_APP_INFO_OLD,
    ACC_CMD_IS_USER_REG_PERMITTED, ACC_CMD_LIST_ALL_USERS, ACC_CMD_TRY_SELECT_USER_NO_UI,
    ACC_PROFILE_CMD_GET, ACC_PROFILE_CMD_GET_BASE, ACC_USER_DATA_BYTES, APM_CMD_GET_PERFORMANCE_MODE,
    APM_CMD_OPEN_SESSION, APM_PERF_MODE_NORMAL, APM_SESSION_CMD_GET_PERF_CONFIG,
    APM_SESSION_CMD_SET_PERF_CONFIG, COLOR_SET_ID_DARK, DEFAULT_LOCAL_USER_UID,
    SETSYS_CMD_GET_COLOR_SET_ID, SETSYS_CMD_GET_FIRMWARE_VERSION,
    SETSYS_CMD_GET_FIRMWARE_VERSION2, SETSYS_CMD_GET_PLATFORM_REGION,
    SETSYS_CMD_GET_PRODUCT_MODEL, SETSYS_PLATFORM_REGION_GLOBAL, SETSYS_PRODUCT_MODEL_NX,
    SET_CMD_GET_AVAILABLE_LANGUAGE_CODES_NEW, SET_CMD_GET_AVAILABLE_LANGUAGE_CODES_OLD,
    SET_CMD_GET_AVAILABLE_LANGUAGE_CODE_COUNT_NEW, SET_CMD_GET_AVAILABLE_LANGUAGE_CODE_COUNT_OLD,
    SET_CMD_GET_DEVICE_NICKNAME, SET_CMD_GET_LANGUAGE_CODE, SET_CMD_GET_QUEST_FLAG,
    SET_CMD_GET_REGION_CODE, SET_CMD_MAKE_LANGUAGE_CODE, SET_REGION_USA, STEADY_CLOCK_SOURCE_ID,
    SUPPORTED_LANGUAGE_CODES, TIME_CMD_GET_LOCAL_SYSTEM_CLOCK, TIME_CMD_GET_NETWORK_SYSTEM_CLOCK,
    TIME_CMD_GET_STEADY_CLOCK, TIME_CMD_GET_TIME_ZONE_SERVICE, TIME_CMD_GET_USER_SYSTEM_CLOCK,
    TIME_STEADY_CMD_GET_INTERNAL_OFFSET, TIME_STEADY_CMD_GET_TIME_POINT,
    TIME_SYSCLK_CMD_GET_CURRENT_TIME, TIME_TZ_CMD_GET_DEVICE_LOCATION_NAME,
};
use crate::horizon_boot_services::{
    BootServicesState, AOC_CMD_COUNT, AOC_CMD_COUNT_BY_APP_ID, AOC_CMD_GET_LIST_CHANGED_EVENT,
    AOC_CMD_LIST, AOC_CMD_LIST_BY_APP_ID, LM_CMD_OPEN_LOGGER, LM_LOGGER_CMD_LOG,
    LM_LOGGER_CMD_SET_DESTINATION, MAX_LM_PACKET_BYTES, NIFM_CLIENT_ID,
    NIFM_CMD_CREATE_GENERAL_SERVICE, NIFM_CMD_CREATE_GENERAL_SERVICE_OLD,
    NIFM_GEN_CMD_CREATE_REQUEST, NIFM_GEN_CMD_GET_CLIENT_ID, NIFM_GEN_CMD_GET_CURRENT_IP_ADDRESS,
    NIFM_GEN_CMD_GET_CURRENT_IP_CONFIG_INFO, NIFM_GEN_CMD_GET_INTERNET_CONNECTION_STATUS,
    NIFM_GEN_CMD_IS_ANY_INTERNET_REQUEST_ACCEPTED, NIFM_GEN_CMD_IS_WIRELESS_COMM_ENABLED,
    NIFM_IP_CONFIG_INFO_BYTES, NIFM_REQUEST_STATE_FREE, NIFM_REQUIREMENT_BYTES,
    NIFM_REQ_CMD_CANCEL, NIFM_REQ_CMD_GET_REQUEST_STATE, NIFM_REQ_CMD_GET_REQUIREMENT,
    NIFM_REQ_CMD_GET_RESULT, NIFM_REQ_CMD_GET_SYSTEM_EVENT_READABLE_HANDLES,
    NIFM_REQ_CMD_SET_CONNECTION_CONFIRMATION_OPTION, NIFM_REQ_CMD_SET_NETWORK_PROFILE_ID,
    NIFM_REQ_CMD_SET_PERSISTENT, NIFM_REQ_CMD_SET_REQUIREMENT, NIFM_REQ_CMD_SUBMIT,
    PCTL_CMD_CHECK_FREE_COMM_PERMISSION, PCTL_CMD_CONFIRM_LAUNCH_APP_PERMISSION,
    PCTL_CMD_CONFIRM_RESUME_APP_PERMISSION, PCTL_CMD_CONFIRM_SNS_POST_PERMISSION,
    PCTL_CMD_CONFIRM_STEREO_VISION_PERMISSION, PCTL_CMD_CONFIRM_SYSTEM_SETTINGS_PERMISSION,
    PCTL_CMD_GET_RESTRICTED_FEATURES, PCTL_CMD_GET_SAFETY_LEVEL, PCTL_CMD_INITIALIZE,
    PCTL_CMD_IS_ALL_FEATURES_DISABLED, PCTL_CMD_IS_PAIRING_ACTIVE,
    PCTL_CMD_IS_PLAY_TIMER_ENABLED, PCTL_CMD_IS_RESTRICTED_BY_PLAY_TIMER,
    PCTL_CMD_IS_RESTRICTED_SYS_SETTINGS_ENTERED, PCTL_CMD_IS_RESTRICTION_ENABLED,
    PCTL_CMD_IS_RESTRICTION_TEMP_UNLOCKED, PCTL_CMD_IS_STEREO_VISION_PERMITTED,
    PCTL_FACTORY_CMD_CREATE_SERVICE, PCTL_FACTORY_CMD_CREATE_SERVICE_WITHOUT_INIT,
    RESULT_NIFM_OFFLINE,
};
use crate::horizon_vi::{
    build_default_display_info, ViServiceState, DEFAULT_DISPLAY_ID, DEFAULT_HANDHELD_HEIGHT,
    DEFAULT_HANDHELD_WIDTH, VI_DISP_CMD_CLOSE_DISPLAY, VI_DISP_CMD_CLOSE_LAYER,
    VI_DISP_CMD_GET_DISPLAY_RESOLUTION, VI_DISP_CMD_GET_DISPLAY_VSYNC_EVENT,
    VI_DISP_CMD_GET_RELAY_SERVICE, VI_DISP_CMD_LIST_DISPLAYS, VI_DISP_CMD_OPEN_DEFAULT_DISPLAY,
    VI_DISP_CMD_OPEN_DISPLAY, VI_DISP_CMD_OPEN_LAYER, VI_DISP_CMD_SET_LAYER_SCALING_MODE,
    VI_MGR_ROOT_CMD_GET_DISPLAY_SERVICE, VI_ROOT_CMD_GET_DISPLAY_SERVICE_APP,
    VI_SYS_ROOT_CMD_GET_DISPLAY_SERVICE,
};
use crate::nvdrv::{
    NvDrvDevice, NvDrvError, NvDrvManager, NvDrvMemoryApi, NvDrvReply, NvResultCode,
    MAX_NVHOST_GPFIFO_INLINE_BYTES,
};
use crate::process_nvdrv_memory::ProcessNvDrvMemoryApi;
use crate::romfs::{RomFsError, RomFsSource, MAX_ROMFS_READ_BYTES};
use std::sync::Arc;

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

const MAXIMUM_SESSIONS: usize = 48;
const MAXIMUM_DOMAIN_OBJECTS: usize = 24;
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
    FspSrv = 4,
    FspStorage = 5,
    AppletOe = 6,
    ApplicationProxy = 7,
    CommonStateGetter = 8,
    SelfController = 9,
    WindowController = 10,
    ApplicationFunctions = 11,
    ViU = 12,
    ViAppDisplay = 13,
    ViBinderRelay = 14,
    AudrenMgr = 15,
    AudrenRenderer = 16,
    Set = 17,
    SetSys = 18,
    TimeU = 19,
    TimeSystemClock = 20,
    TimeSteadyClock = 21,
    TimeZoneService = 22,
    Apm = 23,
    ApmSession = 24,
    AccU0 = 25,
    AccProfile = 26,
    ViS = 27,
    ViM = 28,
    Lm = 29,
    LmLogger = 30,
    AocU = 31,
    PctlFactory = 32,
    PctlService = 33,
    NifmU = 34,
    NifmGeneral = 35,
    NifmRequest = 36,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DomainObject {
    id: u32,
    service: IpcServiceKind,
    fsp_storage_data_id: Option<u64>,
}

#[derive(Clone, Copy)]
struct IpcSession {
    object_id: u64,
    service: IpcServiceKind,
    domain: bool,
    next_domain_object_id: u32,
    domain_objects: [Option<DomainObject>; MAXIMUM_DOMAIN_OBJECTS],
    /// Present only on IStorage objects opened by FSP command 202.
    /// None denotes the current-process base RomFS storage (command 200).
    fsp_storage_data_id: Option<u64>,
}

impl IpcSession {
    fn new(object_id: u64, service: IpcServiceKind) -> Self {
        Self {
            object_id,
            service,
            domain: false,
            next_domain_object_id: 2,
            domain_objects: [None; MAXIMUM_DOMAIN_OBJECTS],
            fsp_storage_data_id: None,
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
        self.add_domain_object_with_fsp_storage_data_id(service, None)
    }

    fn add_domain_object_with_fsp_storage_data_id(
        &mut self,
        service: IpcServiceKind,
        fsp_storage_data_id: Option<u64>,
    ) -> Result<u32, HorizonIpcError> {
        let Some(slot) = self.domain_objects.iter_mut().find(|slot| slot.is_none()) else {
            return Err(HorizonIpcError::LimitReached);
        };
        let id = self.next_domain_object_id;
        if id == 0 {
            return Err(HorizonIpcError::OutOfResource);
        }
        self.next_domain_object_id = id.checked_add(1).unwrap_or(0);
        *slot = Some(DomainObject { id, service, fsp_storage_data_id });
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
    extra_copy_handle: Option<u32>,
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
    fsp: FspServiceState,
    am: AmServiceState,
    vi: ViServiceState,
    nvnflinger: NvnFlingerState,
    audren: AudrenServiceState,
    sys: SysServicesState,
    boot: BootServicesState,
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
            fsp: FspServiceState::new(),
            am: AmServiceState::new(),
            vi: ViServiceState::new(),
            nvnflinger: NvnFlingerState::new(),
            audren: AudrenServiceState::new(),
            sys: SysServicesState::new(),
            boot: BootServicesState::new(),
        }
    }

    pub fn set_installed_dlc_indices(&mut self, indices: Vec<u32>) {
        self.boot.set_installed_dlc_indices(indices);
    }

    pub fn installed_dlc_indices(&self) -> &[u32] {
        &self.boot.installed_dlc_indices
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
        self.insert_session_with_fsp_storage_data_id(process, service, None)
    }

    fn insert_session_with_fsp_storage_data_id(
        &mut self,
        process: &mut GuestProcessSession,
        service: IpcServiceKind,
        fsp_storage_data_id: Option<u64>,
    ) -> Result<(u64, u32), HorizonIpcError> {
        let Some(slot) = self.sessions.iter().position(Option::is_none) else {
            return Err(HorizonIpcError::LimitReached);
        };
        let object_id = self.allocate_object_id()?;
        let handle = process.insert_session_handle(object_id)
            .map_err(|_| HorizonIpcError::OutOfResource)?;
        let mut session = IpcSession::new(object_id, service);
        session.fsp_storage_data_id = fsp_storage_data_id;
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

    fn fsp_storage_data_id_for_object(
        &self,
        session_index: usize,
        domain_object_id: u32,
    ) -> Result<Option<u64>, HorizonIpcError> {
        let session = self.sessions.get(session_index)
            .and_then(Option::as_ref)
            .ok_or(HorizonIpcError::InvalidHandle)?;
        if session.domain {
            if domain_object_id == 1 {
                Ok(session.fsp_storage_data_id)
            } else {
                session.domain_objects.iter().flatten()
                    .find(|object| object.id == domain_object_id)
                    .map(|object| object.fsp_storage_data_id)
                    .ok_or(HorizonIpcError::InvalidHandle)
            }
        } else if domain_object_id == 0 {
            Ok(session.fsp_storage_data_id)
        } else {
            Err(HorizonIpcError::InvalidHandle)
        }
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

    pub fn attach_romfs(&mut self, source: Arc<dyn RomFsSource>) -> Result<(), RomFsError> {
        self.fsp.attach_romfs(source)
    }

    pub fn attach_mounted_title_filesystem(
        &mut self,
        filesystem: crate::mounted_title_fs::MountedTitleFileSystem,
    ) {
        self.fsp.attach_mounted_title_filesystem(filesystem);
    }

    /// Attach a single verified DLC Data RomFS to an already-mounted title.
    /// The guest-visible AOC index list is updated only after FSP accepts the
    /// new isolated namespace entry.
    pub fn attach_verified_dlc_reader(
        &mut self,
        base_title_id: u64,
        dlc_index: u32,
        reader: Arc<crate::romfs::RomFsReader>,
    ) -> Result<(), u64> {
        self.fsp.attach_verified_dlc_reader(base_title_id, dlc_index, reader)?;
        let mut indices = self.boot.installed_dlc_indices.clone();
        if !indices.contains(&dlc_index) {
            indices.push(dlc_index);
            indices.sort_unstable();
            self.boot.set_installed_dlc_indices(indices);
        }
        Ok(())
    }

    pub fn attach_layeredfs_mod(
        &mut self,
        base_title_id: u64,
        layer: Arc<dyn crate::layered_fs::ReadOnlyLayer>,
    ) -> Result<(), u64> {
        self.fsp.attach_layeredfs_mod(base_title_id, layer)
    }

    pub fn fsp_state(&self) -> &FspServiceState {
        &self.fsp
    }

    pub fn am_state(&self) -> &AmServiceState {
        &self.am
    }

    pub fn vi_state(&self) -> &ViServiceState {
        &self.vi
    }

    pub fn nvnflinger_state(&self) -> &NvnFlingerState {
        &self.nvnflinger
    }

    pub fn audren_state(&self) -> &AudrenServiceState {
        &self.audren
    }

    pub fn attach_audio_sink(
        &mut self,
        sink: Box<dyn crate::horizon_audren::AudrenAudioSink>,
    ) {
        self.audren.attach_audio_sink(sink);
    }

    pub fn detach_audio_sink(&mut self) {
        self.audren.detach_audio_sink();
    }

    pub fn signal_vi_vsync(
        &mut self,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
    ) -> Result<(), HorizonIpcError> {
        self.vi.vsync_count = self.vi.vsync_count.wrapping_add(1);
        if let Some((write_handle, _read_handle)) = self.vi.vsync_event {
            if process.handle_object(write_handle).is_ok() {
                let res = sync_runtime.signal_event(process, write_handle);
                if res != GuestSyncSvcResult::Success {
                    return Err(HorizonIpcError::Synchronization(res));
                }
            }
        }
        // Only release a queued BufferQueue slot on real present/vsync.
        if self.nvnflinger.on_frame_presented() {
            if let Some((write_handle, _read_handle)) = self.nvnflinger.buffer_release_event {
                if process.handle_object(write_handle).is_ok() {
                    let _ = sync_runtime.signal_event(process, write_handle);
                }
            }
        }
        // Wake guests waiting on audren:u's system event once rendering is active.
        if self.audren.running {
            if let Some((write_handle, _read_handle)) = self.audren.system_event {
                if process.handle_object(write_handle).is_ok() {
                    let _ = sync_runtime.signal_event(process, write_handle);
                }
            }
        }
        Ok(())
    }

    fn acquire_event_alias(
        slot: &mut Option<(u32, u32)>,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
    ) -> Result<u32, HorizonIpcError> {
        if let Some((write_handle, read_handle)) = *slot {
            if process.handle_object(read_handle).is_ok()
                && process.handle_object(write_handle).is_ok()
            {
                return sync_runtime
                    .duplicate_handle(process, read_handle)
                    .map_err(HorizonIpcError::Synchronization);
            }
            if process.handle_object(write_handle).is_ok() {
                let _ = sync_runtime.close_handle(process, write_handle);
            }
            *slot = None;
        }
        let (write_handle, anchor_read_handle) = sync_runtime
            .create_event_pair(process, true)
            .map_err(HorizonIpcError::Synchronization)?;
        *slot = Some((write_handle, anchor_read_handle));
        sync_runtime
            .duplicate_handle(process, anchor_read_handle)
            .map_err(HorizonIpcError::Synchronization)
    }

    #[allow(clippy::too_many_arguments)] // IPC service creation updates several independent HIPC response fields.
    fn issue_service_object(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        domain: bool,
        target: IpcServiceKind,
        output_domain_ids: &mut [u32; 1],
        output_domain_count: &mut usize,
        output_handle: &mut Option<(u32, bool)>,
    ) -> Result<(), HorizonIpcError> {
        if domain {
            let entry = self
                .sessions
                .get_mut(session_index)
                .and_then(Option::as_mut)
                .ok_or(HorizonIpcError::InvalidHandle)?;
            output_domain_ids[0] = entry.add_domain_object(target)?;
            *output_domain_count = 1;
        } else {
            let (_, handle) = self.insert_session(process, target)?;
            *output_handle = Some((handle, false));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn issue_fsp_dlc_storage_object(
        &mut self,
        process: &mut GuestProcessSession,
        session_index: usize,
        domain: bool,
        data_id: u64,
        output_domain_ids: &mut [u32; 1],
        output_domain_count: &mut usize,
        output_handle: &mut Option<(u32, bool)>,
    ) -> Result<(), HorizonIpcError> {
        if domain {
            let entry = self.sessions.get_mut(session_index)
                .and_then(Option::as_mut)
                .ok_or(HorizonIpcError::InvalidHandle)?;
            output_domain_ids[0] = entry.add_domain_object_with_fsp_storage_data_id(
                IpcServiceKind::FspStorage, Some(data_id),
            )?;
            *output_domain_count = 1;
        } else {
            let (_, handle) = self.insert_session_with_fsp_storage_data_id(
                process, IpcServiceKind::FspStorage, Some(data_id),
            )?;
            *output_handle = Some((handle, false));
        }
        Ok(())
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
        for event in [
            &mut self.am.message_event,
            &mut self.vi.vsync_event,
            &mut self.nvnflinger.buffer_release_event,
            &mut self.audren.system_event,
        ] {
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

    #[allow(clippy::too_many_arguments)] // SVC dispatch receives the process, thread and live runtime subsystems.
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
        context.x[0] = u64::from(result);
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
        // Atmosphere CreateTransferMemory64(out_handle, address, size, owner_perm).
        let output_address = context.x[0];
        let address = context.x[1];
        let size = context.x[2];
        let permission = match u32::try_from(context.x[3]) {
            Ok(value) => value,
            Err(_) => return HorizonMemorySvcResult::InvalidNewMemoryPermission as u32,
        };
        if output_address == 0
            || !process.address_space().is_some_and(|memory| memory.validate_write(output_address, 4))
        {
            return HorizonMemorySvcResult::InvalidPointer as u32;
        }
        if address == 0 || !address.is_multiple_of(PAGE_SIZE as u64) {
            return HorizonMemorySvcResult::InvalidAddress as u32;
        }
        if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64)
            || usize::try_from(size).is_err()
        {
            return HorizonMemorySvcResult::InvalidSize as u32;
        }
        if address.checked_add(size).is_none_or(|end| end <= address) {
            return HorizonMemorySvcResult::InvalidCurrentMemory as u32;
        }
        if !matches!(permission, 0 | 1 | 3) {
            return HorizonMemorySvcResult::InvalidNewMemoryPermission as u32;
        }

        let handle = match process.create_transfer_memory(address, size, permission) {
            Ok(handle) => handle,
            Err(GuestProcessError::InvalidTransferMemoryPermission) => {
                return HorizonMemorySvcResult::InvalidNewMemoryPermission as u32;
            }
            Err(GuestProcessError::InvalidTransferMemory) => {
                return HorizonMemorySvcResult::InvalidCurrentMemory as u32;
            }
            Err(GuestProcessError::Handle(crate::guest_handles::GuestHandleError::OutOfHandles)) => {
                return HorizonMemorySvcResult::LimitReached as u32;
            }
            Err(_) => return HorizonMemorySvcResult::OutOfResource as u32,
        };
        let write_result = process.address_space_mut()
            .ok_or(())
            .and_then(|memory| memory.write(output_address, &handle.to_le_bytes()).map_err(|_| ()));
        if write_result.is_err() {
            // Closing the last unmapped transfer handle restores the source range.
            let _ = process.close_handle(handle);
            return HorizonMemorySvcResult::InvalidPointer as u32;
        }
        HorizonMemorySvcResult::Success as u32
    }

    /// SVC 0x51 MapTransferMemory(handle, destination, size, permission).
    fn map_transfer_memory(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let Ok(handle) = u32::try_from(context.x[0]) else {
            return GuestSyncSvcResult::InvalidHandle as u32;
        };
        let destination = context.x[1];
        let size = context.x[2];
        let permission = match u32::try_from(context.x[3]) {
            Ok(value) => value,
            Err(_) => return GuestSyncSvcResult::InvalidState as u32,
        };
        if destination == 0 || !destination.is_multiple_of(PAGE_SIZE as u64) {
            return HorizonMemorySvcResult::InvalidAddress as u32;
        }
        if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64)
            || usize::try_from(size).is_err()
        {
            return HorizonMemorySvcResult::InvalidSize as u32;
        }
        if destination.checked_add(size).is_none_or(|end| end <= destination) {
            return HorizonMemorySvcResult::InvalidCurrentMemory as u32;
        }
        if !matches!(permission, 0 | 1 | 3) {
            return GuestSyncSvcResult::InvalidState as u32;
        }
        match process.map_transfer_memory(handle, destination, size, permission) {
            Ok(_) => HorizonMemorySvcResult::Success as u32,
            Err(GuestProcessError::InvalidTransferMemoryPermission) => {
                GuestSyncSvcResult::InvalidState as u32
            }
            Err(GuestProcessError::Handle(_)) => GuestSyncSvcResult::InvalidHandle as u32,
            Err(GuestProcessError::InvalidTransferMemory) => {
                HorizonMemorySvcResult::InvalidMemoryRegion as u32
            }
            Err(GuestProcessError::InvalidState) => GuestSyncSvcResult::InvalidState as u32,
            Err(_) => HorizonMemorySvcResult::OutOfResource as u32,
        }
    }

    /// SVC 0x52 UnmapTransferMemory(handle, destination, size).
    fn unmap_transfer_memory(
        &mut self,
        process: &mut GuestProcessSession,
        context: &GuestSvcContext,
    ) -> u32 {
        let Ok(handle) = u32::try_from(context.x[0]) else {
            return GuestSyncSvcResult::InvalidHandle as u32;
        };
        let destination = context.x[1];
        let size = context.x[2];
        if destination == 0 || !destination.is_multiple_of(PAGE_SIZE as u64) {
            return HorizonMemorySvcResult::InvalidAddress as u32;
        }
        if size == 0 || !size.is_multiple_of(PAGE_SIZE as u64)
            || usize::try_from(size).is_err()
        {
            return HorizonMemorySvcResult::InvalidSize as u32;
        }
        if destination.checked_add(size).is_none_or(|end| end <= destination) {
            return HorizonMemorySvcResult::InvalidCurrentMemory as u32;
        }
        match process.unmap_transfer_memory(handle, destination, size) {
            Ok(()) => HorizonMemorySvcResult::Success as u32,
            Err(GuestProcessError::Handle(_)) => GuestSyncSvcResult::InvalidHandle as u32,
            Err(GuestProcessError::InvalidTransferMemory) => {
                HorizonMemorySvcResult::InvalidMemoryRegion as u32
            }
            Err(GuestProcessError::InvalidState) => GuestSyncSvcResult::InvalidState as u32,
            Err(_) => HorizonMemorySvcResult::InvalidCurrentMemory as u32,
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
                self.dispatch_control(process, handle, session_index, &request)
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
            // Move handles are new ownership transfers. If the response could
            // not be written, retire the untransferred alias instead of leaking it.
            if let Some((output_handle, false)) = reply.output_handle {
                let _ = process.close_handle(output_handle);
                self.reconcile_closed_handles(process, sync_runtime);
            }
            return GuestSyncSvcResult::InvalidPointer as u32;
        }
        GuestSyncSvcResult::Success as u32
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
        let mut reply = CmifReply::empty();
        let body_len = match command_id {
            // ConvertSessionToDomain; the root service is domain object 1.
            0 => {
                let session = self.sessions.get_mut(session_index)
                    .and_then(Option::as_mut)
                    .ok_or(HorizonIpcError::InvalidHandle)?;
                let object = process.handle_object(session_handle)
                    .map_err(|_| HorizonIpcError::InvalidHandle)?;
                if !matches!(object, GuestHandleObject::Session { object_id } if object_id == session.object_id) {
                    return Err(HorizonIpcError::InvalidHandle);
                }
                session.domain = true;
                write_u32(&mut body, 0, 1);
                4
            }
            // DuplicateSession returns a new move-handle alias to the exact same
            // session object. It must not create a second IPC service object.
            1 => {
                let session = self.sessions.get(session_index)
                    .and_then(Option::as_ref)
                    .ok_or(HorizonIpcError::InvalidHandle)?;
                let object = process.handle_object(session_handle)
                    .map_err(|_| HorizonIpcError::InvalidHandle)?;
                if !matches!(object, GuestHandleObject::Session { object_id } if object_id == session.object_id) {
                    return Err(HorizonIpcError::InvalidHandle);
                }
                let duplicate = process.duplicate_handle(session_handle)
                    .map_err(|_| HorizonIpcError::InvalidHandle)?;
                reply.output_handle = Some((duplicate, false));
                0
            }
            // QueryPointerBufferSize
            3 => {
                write_u32(&mut body, 0, POINTER_BUFFER_SIZE);
                4
            }
            _ => return Err(HorizonIpcError::UnsupportedMessage),
        };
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
                    .is_none_or(|end| end > request.raw_len)
            {
                return Err(HorizonIpcError::InvalidMessage);
            }
            (true, object_id, DOMAIN_HEADER_SIZE, payload_size)
        } else {
            (false, 0, 0, request.raw_len)
        };

        let service = self.session_object_service(session_index, domain_object_id)?;
        let fsp_storage_data_id = if service == IpcServiceKind::FspStorage {
            self.fsp_storage_data_id_for_object(session_index, domain_object_id)?
        } else {
            None
        };
        let descriptors_allowed = match service {
            IpcServiceKind::NvDrv => true,
            IpcServiceKind::AppletOe => {
                request.send_count == 0
                    && request.receive_count == 0
                    && request.copy_count <= 1
                    && request.move_count == 0
            }
            IpcServiceKind::AudrenMgr => {
                request.send_count == 0
                    && request.receive_count == 0
                    && request.copy_count <= 2
                    && request.move_count == 0
            }
            IpcServiceKind::FspStorage | IpcServiceKind::ViAppDisplay => {
                request.send_count == 0
                    && request.receive_count <= 1
                    && request.copy_count == 0
                    && request.move_count == 0
            }
            IpcServiceKind::ViBinderRelay => {
                request.send_count <= 1
                    && request.receive_count <= 1
                    && request.copy_count == 0
                    && request.move_count == 0
            }
            IpcServiceKind::AudrenRenderer => {
                request.send_count <= 1
                    && request.receive_count <= 2
                    && request.copy_count == 0
                    && request.move_count == 0
            }
            IpcServiceKind::Set
            | IpcServiceKind::SetSys
            | IpcServiceKind::AccU0
            | IpcServiceKind::AccProfile
            | IpcServiceKind::AocU => {
                request.send_count == 0
                    && request.receive_count <= 1
                    && request.copy_count == 0
                    && request.move_count == 0
            }
            _ => {
                request.send_count == 0
                    && request.receive_count == 0
                    && request.copy_count == 0
                    && request.move_count == 0
            }
        };
        if !descriptors_allowed {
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

        let mut body = [0u8; 64];
        let mut body_len = 0usize;
        let mut output_domain_ids = [0u32; 1];
        let mut output_domain_count = 0usize;
        let mut output_handle = None;
        let mut extra_copy_handle = None;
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
                        "fsp-srv" => Some(IpcServiceKind::FspSrv),
                        "appletOE" => Some(IpcServiceKind::AppletOe),
                        "vi:u" => Some(IpcServiceKind::ViU),
                        "vi:s" => Some(IpcServiceKind::ViS),
                        "vi:m" => Some(IpcServiceKind::ViM),
                        "audren:u" => Some(IpcServiceKind::AudrenMgr),
                        "set" => Some(IpcServiceKind::Set),
                        "set:sys" => Some(IpcServiceKind::SetSys),
                        "time:u" => Some(IpcServiceKind::TimeU),
                        "apm" => Some(IpcServiceKind::Apm),
                        "acc:u0" => Some(IpcServiceKind::AccU0),
                        "lm" => Some(IpcServiceKind::Lm),
                        "aoc:u" => Some(IpcServiceKind::AocU),
                        "pctl" | "pctl:a" | "pctl:s" | "pctl:r" => Some(IpcServiceKind::PctlFactory),
                        "nifm:u" => Some(IpcServiceKind::NifmU),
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
                            || !pointer.size.is_multiple_of(4)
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
                                for raw in bytes[..size].as_chunks::<4>().0.iter() {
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
                let mut nv_body = [0u8; 16];
                self.dispatch_nvdrv_cmif(
                    process, request, command_id, payload,
                    gpu_memory_map, maxwell, &mut nv_body, &mut body_len,
                )?;
                body[..body_len].copy_from_slice(&nv_body[..body_len]);
            }
            IpcServiceKind::FspSrv => match command_id {
                FSP_CMD_SET_CURRENT_PROCESS => {
                    if request.has_pid {
                        self.fsp.process_initialized = true;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                FSP_CMD_OPEN_DATA_STORAGE_BY_CURRENT_PROCESS => {
                    if !self.fsp.has_romfs() {
                        result = RESULT_FS_TARGET_NOT_FOUND;
                    } else {
                        self.issue_service_object(
                            process, session_index, domain, IpcServiceKind::FspStorage,
                            &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                        )?;
                    }
                }
                FSP_CMD_OPEN_DATA_STORAGE_BY_DATA_ID => {
                    if payload.len() < 16 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        // libnx fsOpenDataStorageByDataId marshals
                        // { u8 storage_id; u64 data_id; } with natural padding.
                        let storage_id = payload[0];
                        let data_id = read_u64(payload, 8)
                            .ok_or(HorizonIpcError::InvalidMessage)?;
                        if self.fsp.can_open_data_storage_by_data_id(storage_id, data_id) {
                            self.issue_fsp_dlc_storage_object(
                                process, session_index, domain, data_id,
                                &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                            )?;
                        } else {
                            result = RESULT_FS_TARGET_NOT_FOUND;
                        }
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::FspStorage => match command_id {
                ISTORAGE_CMD_READ => {
                    if payload.len() < 16 || request.receive_count != 1 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let offset = read_u64(payload, 0)
                            .ok_or(HorizonIpcError::InvalidMessage)? as i64;
                        let read_size = read_u64(payload, 8)
                            .ok_or(HorizonIpcError::InvalidMessage)?;
                        let buf = request.receive_buffers[0];
                        if buf.address == 0
                            || read_size > buf.size
                            || read_size > MAX_ROMFS_READ_BYTES as u64
                        {
                            result = RESULT_FS_OUT_OF_RANGE;
                        } else {
                            let mut tmp = vec![0u8; read_size as usize];
                            match self.fsp.read_data_storage(fsp_storage_data_id, offset, &mut tmp) {
                                Ok(()) => {
                                    let wrote = process.address_space_mut().is_some_and(|memory| {
                                        memory.write(buf.address, &tmp).is_ok()
                                    });
                                    if !wrote {
                                        result = RESULT_FS_OUT_OF_RANGE;
                                    }
                                }
                                Err(rc) => result = rc,
                            }
                        }
                    }
                }
                ISTORAGE_CMD_GET_SIZE => match self.fsp.data_storage_size(fsp_storage_data_id) {
                    Some(sz) => {
                        write_u64(&mut body, 0, sz);
                        body_len = 8;
                    }
                    None => result = RESULT_FS_TARGET_NOT_FOUND,
                },
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::AppletOe => match command_id {
                APPLET_OE_CMD_OPEN_APPLICATION_PROXY => {
                    if request.has_pid && request.copy_count == 1 {
                        let h = request.copy_handles[0];
                        if h == CUR_PROCESS_HANDLE || process.handle_object(h).is_ok() {
                            self.issue_service_object(
                                process, session_index, domain, IpcServiceKind::ApplicationProxy,
                                &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                            )?;
                        } else {
                            result = RESULT_NOT_SUPPORTED;
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::ApplicationProxy => match command_id {
                IAPP_PROXY_CMD_GET_COMMON_STATE_GETTER => {
                    self.issue_service_object(
                        process, session_index, domain, IpcServiceKind::CommonStateGetter,
                        &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                    )?;
                }
                IAPP_PROXY_CMD_GET_SELF_CONTROLLER => {
                    self.issue_service_object(
                        process, session_index, domain, IpcServiceKind::SelfController,
                        &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                    )?;
                }
                IAPP_PROXY_CMD_GET_WINDOW_CONTROLLER => {
                    self.issue_service_object(
                        process, session_index, domain, IpcServiceKind::WindowController,
                        &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                    )?;
                }
                IAPP_PROXY_CMD_GET_APPLICATION_FUNCTIONS => {
                    self.issue_service_object(
                        process, session_index, domain, IpcServiceKind::ApplicationFunctions,
                        &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                    )?;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::CommonStateGetter => match command_id {
                CSG_CMD_GET_EVENT_HANDLE => {
                    let h = Self::acquire_event_alias(
                        &mut self.am.message_event,
                        process,
                        sync_runtime,
                    )?;
                    if self.am.has_messages() {
                        if let Some((wh, _)) = self.am.message_event {
                            let _ = sync_runtime.signal_event(process, wh);
                        }
                    }
                    output_handle = Some((h, true));
                }
                CSG_CMD_RECEIVE_MESSAGE => match self.am.pop_message() {
                    Some(msg) => {
                        write_u32(&mut body, 0, msg);
                        body_len = 4;
                    }
                    None => result = RESULT_AM_NO_MESSAGES,
                },
                CSG_CMD_GET_OPERATION_MODE => {
                    body[0] = APPLET_OPERATION_MODE_HANDHELD;
                    body_len = 1;
                }
                CSG_CMD_GET_PERFORMANCE_MODE => {
                    write_u32(&mut body, 0, APPLET_PERFORMANCE_MODE_NORMAL);
                    body_len = 4;
                }
                CSG_CMD_GET_CURRENT_FOCUS_STATE => {
                    body[0] = APPLET_FOCUS_STATE_IN_FOCUS;
                    body_len = 1;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::SelfController => match command_id {
                SC_CMD_EXIT => {
                    self.am.exit_requested = true;
                }
                SC_CMD_LOCK_EXIT => {
                    self.am.exit_lock_count = self.am.exit_lock_count.saturating_add(1);
                }
                SC_CMD_UNLOCK_EXIT => {
                    self.am.exit_lock_count = self.am.exit_lock_count.saturating_sub(1);
                }
                SC_CMD_SET_OPERATION_MODE_CHANGED_NOTIFICATION => {
                    if !payload.is_empty() {
                        self.am.operation_mode_notify = payload[0] != 0;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                SC_CMD_SET_PERFORMANCE_MODE_CHANGED_NOTIFICATION => {
                    if !payload.is_empty() {
                        self.am.performance_mode_notify = payload[0] != 0;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                SC_CMD_SET_FOCUS_HANDLING_MODE => {
                    if payload.len() >= 3 {
                        self.am.focus_handling_flags = [
                            payload[0] != 0,
                            payload[1] != 0,
                            payload[2] != 0,
                        ];
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                SC_CMD_SET_OUT_OF_FOCUS_SUSPENDING_ENABLED => {
                    if !payload.is_empty() {
                        self.am.out_of_focus_suspending = payload[0] != 0;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                SC_CMD_CREATE_MANAGED_DISPLAY_LAYER => {
                    write_u64(&mut body, 0, self.am.managed_layer_id);
                    body_len = 8;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::WindowController => match command_id {
                WC_CMD_GET_APPLET_RESOURCE_USER_ID => {
                    write_u64(&mut body, 0, self.am.aruid);
                    body_len = 8;
                }
                WC_CMD_ACQUIRE_FOREGROUND_RIGHTS => {
                    self.am.foreground_acquired = true;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::ApplicationFunctions => match command_id {
                AF_CMD_GET_DESIRED_LANGUAGE => {
                    write_u64(&mut body, 0, self.am.desired_language);
                    body_len = 8;
                }
                AF_CMD_NOTIFY_RUNNING => {
                    self.am.notified_running = true;
                    body[0] = 1;
                    body_len = 1;
                }
                AF_CMD_GET_PSEUDO_DEVICE_ID => {
                    body[..16].copy_from_slice(&self.am.pseudo_device_id);
                    body_len = 16;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::ViU => match command_id {
                VI_ROOT_CMD_GET_DISPLAY_SERVICE_APP => {
                    let policy = if payload.len() >= 4 {
                        read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?
                    } else {
                        0
                    };
                    if policy == 0 {
                        self.issue_service_object(
                            process, session_index, domain, IpcServiceKind::ViAppDisplay,
                            &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                        )?;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::ViS => match command_id {
                VI_SYS_ROOT_CMD_GET_DISPLAY_SERVICE => {
                    let policy = if payload.len() >= 4 {
                        read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?
                    } else {
                        0
                    };
                    if policy <= 1 {
                        self.issue_service_object(
                            process, session_index, domain, IpcServiceKind::ViAppDisplay,
                            &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                        )?;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::ViM => match command_id {
                VI_MGR_ROOT_CMD_GET_DISPLAY_SERVICE => {
                    let policy = if payload.len() >= 4 {
                        read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?
                    } else {
                        0
                    };
                    if policy <= 1 {
                        self.issue_service_object(
                            process, session_index, domain, IpcServiceKind::ViAppDisplay,
                            &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                        )?;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::ViAppDisplay => match command_id {
                VI_DISP_CMD_GET_RELAY_SERVICE => {
                    self.issue_service_object(
                        process, session_index, domain, IpcServiceKind::ViBinderRelay,
                        &mut output_domain_ids, &mut output_domain_count, &mut output_handle,
                    )?;
                }
                VI_DISP_CMD_LIST_DISPLAYS => {
                    let info = build_default_display_info();
                    let out_buf = request.receive_buffers[0];
                    if request.receive_count >= 1
                        && out_buf.address != 0
                        && out_buf.size >= info.len() as u64
                    {
                        let wrote = process
                            .address_space_mut()
                            .is_some_and(|memory| memory.write(out_buf.address, &info).is_ok());
                        if wrote {
                            write_u64(&mut body, 0, 1);
                            body_len = 8;
                        } else {
                            result = RESULT_NOT_SUPPORTED;
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                VI_DISP_CMD_OPEN_DEFAULT_DISPLAY => {
                    self.vi.display_open = true;
                    write_u64(&mut body, 0, DEFAULT_DISPLAY_ID);
                    body_len = 8;
                }
                VI_DISP_CMD_OPEN_DISPLAY => {
                    if payload.len() < 64 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        match self.vi.open_display(&payload[..64]) {
                            Ok(id) => {
                                write_u64(&mut body, 0, id);
                                body_len = 8;
                            }
                            Err(rc) => result = rc,
                        }
                    }
                }
                VI_DISP_CMD_CLOSE_DISPLAY => {
                    if payload.len() < 8 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let id = read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        if let Err(rc) = self.vi.close_display(id) {
                            result = rc;
                        }
                    }
                }
                VI_DISP_CMD_GET_DISPLAY_RESOLUTION => {
                    if payload.len() < 8 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let id = read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        if id == crate::horizon_vi::DEFAULT_DISPLAY_ID && self.vi.display_open {
                            write_u64(&mut body, 0, DEFAULT_HANDHELD_WIDTH as u64);
                            write_u64(&mut body, 8, DEFAULT_HANDHELD_HEIGHT as u64);
                            body_len = 16;
                        } else {
                            result = crate::horizon_vi::RESULT_VI_NOT_FOUND;
                        }
                    }
                }
                VI_DISP_CMD_OPEN_LAYER => {
                    if !request.has_pid || payload.len() < 80 || request.receive_count != 1 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let layer_id = read_u64(payload, 64).ok_or(HorizonIpcError::InvalidMessage)?;
                        match self.vi.open_layer(&payload[..64], layer_id) {
                            Ok(()) => {
                                let parcel = build_native_window_parcel(IGBP_BINDER_ID);
                                let out_buf = request.receive_buffers[0];
                                if out_buf.address == 0 || (parcel.len() as u64) > out_buf.size {
                                    result = RESULT_NOT_SUPPORTED;
                                } else {
                                    let wrote = process.address_space_mut().is_some_and(|memory| {
                                        memory.write(out_buf.address, &parcel).is_ok()
                                    });
                                    if wrote {
                                        write_u64(&mut body, 0, parcel.len() as u64);
                                        body_len = 8;
                                    } else {
                                        result = RESULT_NOT_SUPPORTED;
                                    }
                                }
                            }
                            Err(rc) => result = rc,
                        }
                    }
                }
                VI_DISP_CMD_CLOSE_LAYER => {
                    if payload.len() < 8 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let layer_id = read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        if let Err(rc) = self.vi.close_layer(layer_id) {
                            result = rc;
                        }
                    }
                }
                VI_DISP_CMD_SET_LAYER_SCALING_MODE => {
                    if payload.len() < 16 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let mode = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        self.vi.scaling_mode = mode;
                    }
                }
                VI_DISP_CMD_GET_DISPLAY_VSYNC_EVENT => {
                    if payload.len() < 8 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let id = read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        if id == crate::horizon_vi::DEFAULT_DISPLAY_ID && self.vi.display_open {
                            let h = Self::acquire_event_alias(
                                &mut self.vi.vsync_event,
                                process,
                                sync_runtime,
                            )?;
                            output_handle = Some((h, true));
                        } else {
                            result = crate::horizon_vi::RESULT_VI_NOT_FOUND;
                        }
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::ViBinderRelay => match command_id {
                BINDER_CMD_TRANSACT_PARCEL | BINDER_CMD_TRANSACT_PARCEL_AUTO => {
                    if payload.len() < 12 || request.send_count != 1 || request.receive_count != 1 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let session_id =
                            read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)? as i32;
                        let code = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                        let in_buf = request.send_buffers[0];
                        let out_buf = request.receive_buffers[0];
                        if in_buf.size > PARCEL_MAX_PAYLOAD as u64 {
                            result = RESULT_NOT_SUPPORTED;
                        } else {
                            let in_bytes =
                                read_guest_mapped_buffer(process, in_buf, PARCEL_MAX_PAYLOAD)?;
                            match self.nvnflinger.transact_parcel(session_id, code, &in_bytes) {
                                Ok(reply_parcel) => {
                                    if (reply_parcel.len() as u64) > out_buf.size {
                                        result = RESULT_NOT_SUPPORTED;
                                    } else {
                                        let wrote =
                                            process.address_space_mut().is_some_and(|memory| {
                                                memory
                                                    .write(out_buf.address, &reply_parcel)
                                                    .is_ok()
                                            });
                                        if !wrote {
                                            result = RESULT_NOT_SUPPORTED;
                                        }
                                    }
                                }
                                Err(_) => result = RESULT_NOT_SUPPORTED,
                            }
                        }
                    }
                }
                BINDER_CMD_ADJUST_REFCOUNT => {
                    if payload.len() < 12 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let sid =
                            read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)? as i32;
                        let add =
                            read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)? as i32;
                        let rtype =
                            read_u32(payload, 8).ok_or(HorizonIpcError::InvalidMessage)? as i32;
                        if self.nvnflinger.adjust_refcount(sid, add, rtype).is_err() {
                            result = RESULT_NOT_SUPPORTED;
                        }
                    }
                }
                BINDER_CMD_GET_NATIVE_HANDLE => {
                    if payload.len() < 8 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let sid =
                            read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)? as i32;
                        if sid == IGBP_BINDER_ID {
                            let h = Self::acquire_event_alias(
                                &mut self.nvnflinger.buffer_release_event,
                                process,
                                sync_runtime,
                            )?;
                            output_handle = Some((h, true));
                        } else {
                            result = RESULT_NOT_SUPPORTED;
                        }
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::AudrenMgr => match command_id {
                AUDREN_MGR_CMD_GET_WORK_BUFFER_SIZE => {
                    match AudioRendererParameter::parse(payload) {
                        Ok(param) => {
                            write_u64(&mut body, 0, param.work_buffer_size());
                            body_len = 8;
                        }
                        Err(rc) => result = rc,
                    }
                }
                AUDREN_MGR_CMD_OPEN_AUDIO_RENDERER => {
                    if !request.has_pid || request.copy_count != 2 || payload.len() < 64 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let work_sz =
                            read_u64(payload, 56).ok_or(HorizonIpcError::InvalidMessage)?;
                        match AudioRendererParameter::parse(&payload[..AUDREN_PARAMETER_BYTES])
                            .and_then(|p| self.audren.open_renderer(p, work_sz))
                        {
                            Ok(()) => {
                                self.issue_service_object(
                                    process,
                                    session_index,
                                    domain,
                                    IpcServiceKind::AudrenRenderer,
                                    &mut output_domain_ids,
                                    &mut output_domain_count,
                                    &mut output_handle,
                                )?;
                            }
                            Err(rc) => result = rc,
                        }
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::AudrenRenderer => match command_id {
                AUDREN_CMD_GET_STATE => {
                    write_u32(&mut body, 0, self.audren.state());
                    body_len = 4;
                }
                AUDREN_CMD_REQUEST_UPDATE_OLD | AUDREN_CMD_REQUEST_UPDATE_AUTO => {
                    if request.send_count != 1 || request.receive_count < 1 {
                        result = RESULT_NOT_SUPPORTED;
                    } else {
                        let in_buf = request.send_buffers[0];
                        let out_buf = request.receive_buffers[0];
                        let read_cap = (in_buf.size as usize).min(128 * 1024);
                        if read_cap < AUDREN_UPDATE_HEADER_BYTES {
                            result = RESULT_NOT_SUPPORTED;
                        } else {
                            let in_bytes = read_guest_mapped_buffer(process, in_buf, read_cap)?;
                            let update_res = {
                                let mem = process.address_space();
                                self.audren.process_request_update_with_memory(
                                    &in_bytes,
                                    out_buf.size as usize,
                                    mem,
                                )
                            };
                            match update_res {
                                Ok(out_hdr) => {
                                    let wrote =
                                        process.address_space_mut().is_some_and(|memory| {
                                            memory.write(out_buf.address, &out_hdr).is_ok()
                                        });
                                    if !wrote {
                                        result = RESULT_NOT_SUPPORTED;
                                    } else if self.audren.running {
                                        if let Some((write_handle, _read_handle)) =
                                            self.audren.system_event
                                        {
                                            if process.handle_object(write_handle).is_ok() {
                                                let _ = sync_runtime
                                                    .signal_event(process, write_handle);
                                            }
                                        }
                                    }
                                }
                                Err(rc) => result = rc,
                            }
                        }
                    }
                }
                AUDREN_CMD_START => {
                    self.audren.running = true;
                    if let Some((write_handle, _read_handle)) = self.audren.system_event {
                        if process.handle_object(write_handle).is_ok() {
                            let _ = sync_runtime.signal_event(process, write_handle);
                        }
                    }
                }
                AUDREN_CMD_STOP => {
                    self.audren.running = false;
                }
                AUDREN_CMD_QUERY_SYSTEM_EVENT => {
                    let h = Self::acquire_event_alias(
                        &mut self.audren.system_event,
                        process,
                        sync_runtime,
                    )?;
                    output_handle = Some((h, true));
                }
                AUDREN_CMD_SET_RENDERING_TIME_LIMIT => {
                    if payload.len() >= 4 {
                        self.audren.rendering_time_limit_percent =
                            read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)? as i32;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::Set => match command_id {
                SET_CMD_GET_LANGUAGE_CODE => {
                    write_u64(&mut body, 0, SUPPORTED_LANGUAGE_CODES[0]);
                    body_len = 8;
                }
                SET_CMD_GET_AVAILABLE_LANGUAGE_CODE_COUNT_OLD
                | SET_CMD_GET_AVAILABLE_LANGUAGE_CODE_COUNT_NEW => {
                    write_u32(&mut body, 0, SUPPORTED_LANGUAGE_CODES.len() as u32);
                    body_len = 4;
                }
                SET_CMD_GET_AVAILABLE_LANGUAGE_CODES_OLD
                | SET_CMD_GET_AVAILABLE_LANGUAGE_CODES_NEW => {
                    let dst = if command_id == SET_CMD_GET_AVAILABLE_LANGUAGE_CODES_NEW
                        && request.receive_count == 1
                    {
                        Some((
                            request.receive_buffers[0].address,
                            request.receive_buffers[0].size,
                        ))
                    } else if request.pointer_count == 1 {
                        Some((
                            request.pointer_buffers[0].address,
                            request.pointer_buffers[0].size,
                        ))
                    } else {
                        None
                    };
                    if let Some((addr, size)) = dst {
                        if addr != 0 && size >= 8 {
                            let bytes = SUPPORTED_LANGUAGE_CODES[0].to_le_bytes();
                            let wrote = process
                                .address_space_mut()
                                .is_some_and(|memory| memory.write(addr, &bytes).is_ok());
                            if wrote {
                                write_u32(&mut body, 0, 1);
                                body_len = 4;
                            } else {
                                result = RESULT_NOT_SUPPORTED;
                            }
                        } else {
                            result = RESULT_NOT_SUPPORTED;
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                SET_CMD_MAKE_LANGUAGE_CODE => {
                    if payload.len() >= 4
                        && read_u32(payload, 0) == Some(1)
                    // SetLanguage_ENUS
                    {
                        write_u64(&mut body, 0, SUPPORTED_LANGUAGE_CODES[0]);
                        body_len = 8;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                SET_CMD_GET_REGION_CODE => {
                    write_u32(&mut body, 0, SET_REGION_USA);
                    body_len = 4;
                }
                SET_CMD_GET_QUEST_FLAG => {
                    body[0] = 0;
                    body_len = 1;
                }
                SET_CMD_GET_DEVICE_NICKNAME => {
                    if request.receive_count == 1 {
                        let out_buf = request.receive_buffers[0];
                        let nick = build_device_nickname();
                        if out_buf.address != 0 && (nick.len() as u64) <= out_buf.size {
                            let wrote = process
                                .address_space_mut()
                                .is_some_and(|memory| memory.write(out_buf.address, &nick).is_ok());
                            if !wrote {
                                result = RESULT_NOT_SUPPORTED;
                            }
                        } else {
                            result = RESULT_NOT_SUPPORTED;
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::SetSys => match command_id {
                SETSYS_CMD_GET_FIRMWARE_VERSION | SETSYS_CMD_GET_FIRMWARE_VERSION2 => {
                    let dst = if request.pointer_count == 1 {
                        Some((
                            request.pointer_buffers[0].address,
                            request.pointer_buffers[0].size,
                        ))
                    } else if request.receive_count == 1 {
                        Some((
                            request.receive_buffers[0].address,
                            request.receive_buffers[0].size,
                        ))
                    } else {
                        None
                    };
                    if let Some((addr, size)) = dst {
                        let fw = build_firmware_version(
                            command_id == SETSYS_CMD_GET_FIRMWARE_VERSION,
                        );
                        if addr != 0 && size >= fw.len() as u64 {
                            let wrote = process
                                .address_space_mut()
                                .is_some_and(|memory| memory.write(addr, &fw).is_ok());
                            if !wrote {
                                result = RESULT_NOT_SUPPORTED;
                            }
                        } else {
                            result = RESULT_NOT_SUPPORTED;
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                SETSYS_CMD_GET_COLOR_SET_ID => {
                    write_u32(&mut body, 0, COLOR_SET_ID_DARK);
                    body_len = 4;
                }
                SETSYS_CMD_GET_PRODUCT_MODEL => {
                    write_u32(&mut body, 0, SETSYS_PRODUCT_MODEL_NX);
                    body_len = 4;
                }
                SETSYS_CMD_GET_PLATFORM_REGION => {
                    write_u32(&mut body, 0, SETSYS_PLATFORM_REGION_GLOBAL);
                    body_len = 4;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::TimeU => match command_id {
                TIME_CMD_GET_USER_SYSTEM_CLOCK
                | TIME_CMD_GET_NETWORK_SYSTEM_CLOCK
                | TIME_CMD_GET_LOCAL_SYSTEM_CLOCK => {
                    self.issue_service_object(
                        process,
                        session_index,
                        domain,
                        IpcServiceKind::TimeSystemClock,
                        &mut output_domain_ids,
                        &mut output_domain_count,
                        &mut output_handle,
                    )?;
                }
                TIME_CMD_GET_STEADY_CLOCK => {
                    self.issue_service_object(
                        process,
                        session_index,
                        domain,
                        IpcServiceKind::TimeSteadyClock,
                        &mut output_domain_ids,
                        &mut output_domain_count,
                        &mut output_handle,
                    )?;
                }
                TIME_CMD_GET_TIME_ZONE_SERVICE => {
                    self.issue_service_object(
                        process,
                        session_index,
                        domain,
                        IpcServiceKind::TimeZoneService,
                        &mut output_domain_ids,
                        &mut output_domain_count,
                        &mut output_handle,
                    )?;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::TimeSystemClock => match command_id {
                TIME_SYSCLK_CMD_GET_CURRENT_TIME => {
                    write_u64(&mut body, 0, current_unix_seconds());
                    body_len = 8;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::TimeSteadyClock => match command_id {
                TIME_STEADY_CMD_GET_TIME_POINT => {
                    write_u64(&mut body, 0, current_unix_seconds());
                    body[8..24].copy_from_slice(&STEADY_CLOCK_SOURCE_ID);
                    body_len = 24;
                }
                TIME_STEADY_CMD_GET_INTERNAL_OFFSET => {
                    write_u64(&mut body, 0, 0);
                    body_len = 8;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::TimeZoneService => match command_id {
                TIME_TZ_CMD_GET_DEVICE_LOCATION_NAME => {
                    body[..3].copy_from_slice(b"UTC");
                    body_len = 0x24;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::Apm => match command_id {
                APM_CMD_OPEN_SESSION => {
                    self.issue_service_object(
                        process,
                        session_index,
                        domain,
                        IpcServiceKind::ApmSession,
                        &mut output_domain_ids,
                        &mut output_domain_count,
                        &mut output_handle,
                    )?;
                }
                APM_CMD_GET_PERFORMANCE_MODE => {
                    write_u32(&mut body, 0, APM_PERF_MODE_NORMAL);
                    body_len = 4;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::ApmSession => match command_id {
                APM_SESSION_CMD_SET_PERF_CONFIG => {
                    if payload.len() >= 8 {
                        let mode = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        let cfg = read_u32(payload, 4).ok_or(HorizonIpcError::InvalidMessage)?;
                        if mode == 0 {
                            self.sys.apm_perf_config_normal = cfg;
                        } else {
                            self.sys.apm_perf_config_boost = cfg;
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                APM_SESSION_CMD_GET_PERF_CONFIG => {
                    if payload.len() >= 4 {
                        let mode = read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                        let val = if mode == 0 {
                            self.sys.apm_perf_config_normal
                        } else {
                            self.sys.apm_perf_config_boost
                        };
                        write_u32(&mut body, 0, val);
                        body_len = 4;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::AccU0 => match command_id {
                ACC_CMD_GET_USER_COUNT => {
                    write_u32(&mut body, 0, 1);
                    body_len = 4;
                }
                ACC_CMD_LIST_ALL_USERS => {
                    if request.pointer_count == 1
                        && request.pointer_buffers[0].address != 0
                        && request.pointer_buffers[0].size >= 16
                    {
                        let addr = request.pointer_buffers[0].address;
                        let wrote = process.address_space_mut().is_some_and(|memory| {
                            memory.write(addr, &DEFAULT_LOCAL_USER_UID).is_ok()
                        });
                        if !wrote {
                            result = RESULT_NOT_SUPPORTED;
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                ACC_CMD_GET_LAST_OPENED_USER | ACC_CMD_TRY_SELECT_USER_NO_UI => {
                    body[..16].copy_from_slice(&DEFAULT_LOCAL_USER_UID);
                    body_len = 16;
                }
                ACC_CMD_GET_PROFILE => {
                    if payload.len() >= 16 && payload[..16] == DEFAULT_LOCAL_USER_UID {
                        self.issue_service_object(
                            process,
                            session_index,
                            domain,
                            IpcServiceKind::AccProfile,
                            &mut output_domain_ids,
                            &mut output_domain_count,
                            &mut output_handle,
                        )?;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                ACC_CMD_IS_USER_REG_PERMITTED => {
                    if request.has_pid {
                        body[0] = 0;
                        body_len = 1;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                ACC_CMD_INIT_APP_INFO_OLD | ACC_CMD_INIT_APP_INFO_NEW => {
                    if request.has_pid {
                        self.sys.acc_app_initialized = true;
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::AccProfile => match command_id {
                ACC_PROFILE_CMD_GET => {
                    if request.pointer_count == 1
                        && request.pointer_buffers[0].address != 0
                        && request.pointer_buffers[0].size >= ACC_USER_DATA_BYTES as u64
                    {
                        let zeros = [0u8; ACC_USER_DATA_BYTES];
                        let addr = request.pointer_buffers[0].address;
                        let wrote = process
                            .address_space_mut()
                            .is_some_and(|memory| memory.write(addr, &zeros).is_ok());
                        if wrote {
                            let base = build_default_profile_base();
                            body[..base.len()].copy_from_slice(&base);
                            body_len = base.len();
                        } else {
                            result = RESULT_NOT_SUPPORTED;
                        }
                    } else {
                        result = RESULT_NOT_SUPPORTED;
                    }
                }
                ACC_PROFILE_CMD_GET_BASE => {
                    let base = build_default_profile_base();
                    body[..base.len()].copy_from_slice(&base);
                    body_len = base.len();
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::Lm => match command_id {
                LM_CMD_OPEN_LOGGER => {
                    if payload.len() >= 8 {
                        self.boot.lm_logger_pid =
                            read_u64(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                    }
                    self.issue_service_object(
                        process,
                        session_index,
                        domain,
                        IpcServiceKind::LmLogger,
                        &mut output_domain_ids,
                        &mut output_domain_count,
                        &mut output_handle,
                    )?;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::LmLogger => match command_id {
                LM_LOGGER_CMD_LOG => {
                    // Type-0x21 auto-select input buffer: arrives as either pointer (X) or send (A).
                    let pkt_opt = if request.pointer_count >= 1
                        && request.pointer_buffers[0].address != 0
                        && request.pointer_buffers[0].size > 0
                    {
                        let p = request.pointer_buffers[0];
                        let len = (p.size as usize).min(MAX_LM_PACKET_BYTES);
                        let mut buf = vec![0u8; len];
                        process
                            .address_space()
                            .and_then(|mem| mem.read(p.address, &mut buf).ok())
                            .map(|_| buf)
                    } else if request.send_count >= 1
                        && request.send_buffers[0].address != 0
                        && request.send_buffers[0].size > 0
                    {
                        read_guest_mapped_buffer(
                            process,
                            request.send_buffers[0],
                            MAX_LM_PACKET_BYTES,
                        )
                        .ok()
                    } else {
                        None
                    };
                    if let Some(pkt) = pkt_opt {
                        let _ = self.boot.record_lm_packet(&pkt);
                    }
                }
                LM_LOGGER_CMD_SET_DESTINATION => {
                    if payload.len() >= 4 {
                        self.boot.lm_destination_mask =
                            read_u32(payload, 0).ok_or(HorizonIpcError::InvalidMessage)?;
                    }
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::AocU => match command_id {
                AOC_CMD_COUNT_BY_APP_ID | AOC_CMD_COUNT => {
                    write_u32(&mut body, 0, self.boot.installed_dlc_indices.len() as u32);
                    body_len = 4;
                }
                AOC_CMD_LIST_BY_APP_ID | AOC_CMD_LIST => {
                    if self.boot.installed_dlc_indices.is_empty() {
                        write_u32(&mut body, 0, 0);
                        body_len = 4;
                    } else {
                        let start_index = read_u32(payload, 0).unwrap_or(0) as usize;
                        let max_count = read_u32(payload, 4).unwrap_or(0) as usize;
                        if request.receive_count == 0 {
                            result = RESULT_NOT_SUPPORTED;
                        } else {
                            let recv = request.receive_buffers[0];
                            let cap_elems = (recv.size as usize) / core::mem::size_of::<u32>();
                            let available = self
                                .boot
                                .installed_dlc_indices
                                .get(start_index..)
                                .unwrap_or(&[]);
                            let to_write = available.len().min(max_count).min(cap_elems);
                            let mut raw = Vec::with_capacity(to_write * 4);
                            for idx in &available[..to_write] {
                                raw.extend_from_slice(&idx.to_le_bytes());
                            }
                            let wrote = if raw.is_empty() {
                                true
                            } else {
                                recv.address != 0
                                    && process
                                        .address_space_mut()
                                        .is_some_and(|memory| memory.write(recv.address, &raw).is_ok())
                            };
                            if wrote {
                                write_u32(&mut body, 0, to_write as u32);
                                body_len = 4;
                            } else {
                                result = RESULT_NOT_SUPPORTED;
                            }
                        }
                    }
                }
                AOC_CMD_GET_LIST_CHANGED_EVENT => {
                    let h = Self::acquire_event_alias(
                        &mut self.boot.aoc_changed_event,
                        process,
                        sync_runtime,
                    )?;
                    output_handle = Some((h, true));
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::PctlFactory => match command_id {
                PCTL_FACTORY_CMD_CREATE_SERVICE
                | PCTL_FACTORY_CMD_CREATE_SERVICE_WITHOUT_INIT => {
                    self.issue_service_object(
                        process,
                        session_index,
                        domain,
                        IpcServiceKind::PctlService,
                        &mut output_domain_ids,
                        &mut output_domain_count,
                        &mut output_handle,
                    )?;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::PctlService => match command_id {
                PCTL_CMD_INITIALIZE => {
                    self.boot.pctl_initialized = true;
                }
                PCTL_CMD_CHECK_FREE_COMM_PERMISSION
                | PCTL_CMD_CONFIRM_LAUNCH_APP_PERMISSION
                | PCTL_CMD_CONFIRM_RESUME_APP_PERMISSION
                | PCTL_CMD_CONFIRM_SNS_POST_PERMISSION
                | PCTL_CMD_CONFIRM_SYSTEM_SETTINGS_PERMISSION
                | PCTL_CMD_CONFIRM_STEREO_VISION_PERMISSION => {}
                PCTL_CMD_IS_RESTRICTION_TEMP_UNLOCKED
                | PCTL_CMD_IS_RESTRICTED_SYS_SETTINGS_ENTERED
                | PCTL_CMD_IS_RESTRICTION_ENABLED
                | PCTL_CMD_IS_PAIRING_ACTIVE
                | PCTL_CMD_IS_PLAY_TIMER_ENABLED
                | PCTL_CMD_IS_RESTRICTED_BY_PLAY_TIMER
                | PCTL_CMD_IS_ALL_FEATURES_DISABLED => {
                    body[0] = 0;
                    body_len = 1;
                }
                PCTL_CMD_IS_STEREO_VISION_PERMITTED => {
                    body[0] = 1;
                    body_len = 1;
                }
                PCTL_CMD_GET_RESTRICTED_FEATURES | PCTL_CMD_GET_SAFETY_LEVEL => {
                    write_u32(&mut body, 0, 0);
                    body_len = 4;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::NifmU => match command_id {
                NIFM_CMD_CREATE_GENERAL_SERVICE_OLD | NIFM_CMD_CREATE_GENERAL_SERVICE => {
                    self.issue_service_object(
                        process,
                        session_index,
                        domain,
                        IpcServiceKind::NifmGeneral,
                        &mut output_domain_ids,
                        &mut output_domain_count,
                        &mut output_handle,
                    )?;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::NifmGeneral => match command_id {
                NIFM_GEN_CMD_GET_CLIENT_ID => {
                    if request.pointer_count >= 1
                        && request.pointer_buffers[0].address != 0
                        && request.pointer_buffers[0].size >= 4
                    {
                        let addr = request.pointer_buffers[0].address;
                        let bytes = NIFM_CLIENT_ID.to_le_bytes();
                        let _ = process
                            .address_space_mut()
                            .is_some_and(|mem| mem.write(addr, &bytes).is_ok());
                    }
                }
                NIFM_GEN_CMD_CREATE_REQUEST => {
                    self.boot.nifm_request_submitted = false;
                    self.issue_service_object(
                        process,
                        session_index,
                        domain,
                        IpcServiceKind::NifmRequest,
                        &mut output_domain_ids,
                        &mut output_domain_count,
                        &mut output_handle,
                    )?;
                }
                NIFM_GEN_CMD_GET_CURRENT_IP_ADDRESS => {
                    body[..4].fill(0);
                    body_len = 4;
                }
                NIFM_GEN_CMD_GET_CURRENT_IP_CONFIG_INFO => {
                    body[..NIFM_IP_CONFIG_INFO_BYTES].fill(0);
                    body_len = NIFM_IP_CONFIG_INFO_BYTES;
                }
                NIFM_GEN_CMD_IS_WIRELESS_COMM_ENABLED
                | NIFM_GEN_CMD_IS_ANY_INTERNET_REQUEST_ACCEPTED => {
                    body[0] = 0;
                    body_len = 1;
                }
                NIFM_GEN_CMD_GET_INTERNET_CONNECTION_STATUS => {
                    body[..3].fill(0); // NetworkInterfaceType=Invalid(0), wifiStrength=0, status=0
                    body_len = 3;
                }
                _ => result = RESULT_NOT_SUPPORTED,
            },
            IpcServiceKind::NifmRequest => match command_id {
                NIFM_REQ_CMD_GET_REQUEST_STATE => {
                    write_u32(&mut body, 0, NIFM_REQUEST_STATE_FREE);
                    body_len = 4;
                }
                NIFM_REQ_CMD_GET_RESULT => {
                    result = RESULT_NIFM_OFFLINE;
                }
                NIFM_REQ_CMD_GET_SYSTEM_EVENT_READABLE_HANDLES => {
                    let h0 = Self::acquire_event_alias(
                        &mut self.boot.nifm_request_events[0],
                        process,
                        sync_runtime,
                    )?;
                    let h1 = Self::acquire_event_alias(
                        &mut self.boot.nifm_request_events[1],
                        process,
                        sync_runtime,
                    )?;
                    output_handle = Some((h0, true));
                    extra_copy_handle = Some(h1);
                }
                NIFM_REQ_CMD_CANCEL => {
                    self.boot.nifm_request_submitted = false;
                }
                NIFM_REQ_CMD_SUBMIT => {
                    // Offline device: keep RequestState=Free and signal state-change event so waiters do not hang.
                    self.boot.nifm_request_submitted = true;
                    if let Some((wh, _)) = self.boot.nifm_request_events[0] {
                        let _ = sync_runtime.signal_event(process, wh);
                    }
                }
                NIFM_REQ_CMD_SET_REQUIREMENT => {
                    let n = payload.len().min(NIFM_REQUIREMENT_BYTES);
                    self.boot.nifm_requirement[..n].copy_from_slice(&payload[..n]);
                }
                NIFM_REQ_CMD_GET_REQUIREMENT => {
                    body[..NIFM_REQUIREMENT_BYTES].copy_from_slice(&self.boot.nifm_requirement);
                    body_len = NIFM_REQUIREMENT_BYTES;
                }
                NIFM_REQ_CMD_SET_PERSISTENT => {
                    if !payload.is_empty() {
                        self.boot.nifm_persistent = payload[0] != 0;
                    }
                }
                NIFM_REQ_CMD_SET_NETWORK_PROFILE_ID
                | NIFM_REQ_CMD_SET_CONNECTION_CONFIRMATION_OPTION => {}
                _ => result = RESULT_NOT_SUPPORTED,
            },
        }

        let mut reply = CmifReply::empty();
        reply.output_handle = output_handle;
        reply.extra_copy_handle = extra_copy_handle;
        reply.raw_len = build_cmif_response(
            domain,
            result,
            &body[..body_len],
            &output_domain_ids[..output_domain_count],
            &mut reply.raw,
        )?;
        Ok(reply)
    }

    // NvDrv CMIF routing receives the request, mapping state and Maxwell executor separately.
    #[allow(clippy::too_many_arguments)]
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
        if address == 0 || !address.is_multiple_of(PAGE_SIZE as u64) {
            return ((102 << 9) | 1) as u32;
        }
        if size != HID_SHARED_MEMORY_SIZE || !size.is_multiple_of(PAGE_SIZE) {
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
        if address == 0 || !address.is_multiple_of(PAGE_SIZE as u64) {
            return ((102 << 9) | 1) as u32;
        }
        if size != HID_SHARED_MEMORY_SIZE || !size.is_multiple_of(PAGE_SIZE) {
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
        MAXIMUM_SESSIONS == 48
            && MAXIMUM_DOMAIN_OBJECTS == 24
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
            extra_copy_handle: None,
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
        // Move-handle ownership transfer is not implemented yet. Reject such
        // requests instead of silently dropping the transferred handles.
        if move_count != 0 {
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
    }
    let mut pointer_buffers = [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS];
    for buffer in pointer_buffers.iter_mut().take(pointer_count) {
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
        let size = (word0 >> 16) & 0xFFFF;
        *buffer = GuestIpcPointerBuffer {
            address,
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
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 1,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
        };
        request.pointer_buffers[0] = GuestIpcPointerBuffer {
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

    #[allow(clippy::too_many_arguments)] // Test adapter explicitly models each HIPC descriptor category.
    fn call_cmif_raw(
        runtime: &mut GuestIpcRuntime,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
        session_handle: u32,
        cmd_id: u32,
        payload: &[u8],
        has_pid: bool,
        copy_handles: &[u32],
        receive_buffers: &[GuestIpcMappedBuffer],
    ) -> CmifReply {
        let mut raw = [0u8; HIPC_MESSAGE_SIZE];
        write_u32(&mut raw, 0, CMIF_SFCI);
        write_u32(&mut raw, 8, cmd_id);
        raw[CMIF_HEADER_SIZE..CMIF_HEADER_SIZE + payload.len()].copy_from_slice(payload);
        let mut req = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw,
            raw_len: CMIF_HEADER_SIZE + payload.len(),
            has_pid,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: copy_handles.len(),
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: receive_buffers.len(),
        };
        for (i, &h) in copy_handles.iter().enumerate() {
            req.copy_handles[i] = h;
        }
        for (i, &b) in receive_buffers.iter().enumerate() {
            req.receive_buffers[i] = b;
        }
        let session_obj = match process.handle_object(session_handle).unwrap() {
            GuestHandleObject::Session { object_id } => object_id,
            other => panic!("expected session handle, got {other:?}"),
        };
        let session_index = runtime
            .sessions
            .iter()
            .position(|slot| slot.is_some_and(|entry| entry.object_id == session_obj))
            .unwrap();
        runtime
            .dispatch_cmif(process, session_index, &req, sync_runtime, gpu_memory_map, maxwell)
            .unwrap()
    }

    fn cmif_result(reply: &CmifReply) -> u64 {
        read_u64(&reply.raw, 8).unwrap()
    }

    fn sm_get_service(
        runtime: &mut GuestIpcRuntime,
        process: &mut GuestProcessSession,
        sync_runtime: &mut GuestSyncRuntime,
        gpu_memory_map: &mut GuestGpuMemoryMap,
        maxwell: &mut MaxwellCommandProcessorState,
        sm_handle: u32,
        name: &str,
    ) -> u32 {
        let mut payload = [0u8; 8];
        payload[..name.len()].copy_from_slice(name.as_bytes());
        let reply = call_cmif_raw(
            runtime, process, sync_runtime, gpu_memory_map, maxwell,
            sm_handle, 1, &payload, false, &[], &[],
        );
        assert_eq!(cmif_result(&reply), RESULT_SUCCESS, "sm::GetService({name}) failed");
        reply.output_handle.expect("expected move handle").0
    }

    #[test]
    fn serves_fsp_srv_applet_oe_and_vi_u_over_cmif() {
        use crate::guest_memory::{GuestMemory, Permissions};
        use crate::horizon_am::{APPLET_MESSAGE_FOCUS_STATE_CHANGED, RESULT_AM_NO_MESSAGES};
        use crate::romfs::build_test_romfs;

        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x50_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x77).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut runtime = GuestIpcRuntime::new();

        let (_, sm) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();

        // 1. fsp-srv + RomFS IStorage
        let fsp = sm_get_service(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            sm, "fsp-srv",
        );
        // Fails closed before RomFS is attached.
        let missing = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            fsp, FSP_CMD_OPEN_DATA_STORAGE_BY_CURRENT_PROCESS, &[], false, &[], &[],
        );
        assert_eq!(cmif_result(&missing), RESULT_FS_TARGET_NOT_FOUND);

        let romfs_bytes = build_test_romfs(&[("boot.bin", b"SwitchRomFS!")]);
        runtime.attach_romfs(Arc::new(romfs_bytes.clone())).unwrap();
        let init_fs = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            fsp, FSP_CMD_SET_CURRENT_PROCESS, &[0; 8], true, &[], &[],
        );
        assert_eq!(cmif_result(&init_fs), RESULT_SUCCESS);
        let open_storage = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            fsp, FSP_CMD_OPEN_DATA_STORAGE_BY_CURRENT_PROCESS, &[], false, &[], &[],
        );
        assert_eq!(cmif_result(&open_storage), RESULT_SUCCESS);
        let storage = open_storage.output_handle.unwrap().0;

        let get_sz = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            storage, ISTORAGE_CMD_GET_SIZE, &[], false, &[], &[],
        );
        assert_eq!(cmif_result(&get_sz), RESULT_SUCCESS);
        assert_eq!(read_u64(&get_sz.raw, 16), Some(romfs_bytes.len() as u64));

        let mut read_payload = [0u8; 16];
        write_u64(&mut read_payload, 0, 0);
        write_u64(&mut read_payload, 8, 8);
        let rx_buf = [GuestIpcMappedBuffer { address: 0x50_000, size: 64 }];
        let read_reply = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            storage, ISTORAGE_CMD_READ, &read_payload, false, &[], &rx_buf,
        );
        assert_eq!(cmif_result(&read_reply), RESULT_SUCCESS);
        let mut out = [0u8; 8];
        process.address_space().unwrap().read(0x50_000, &mut out).unwrap();
        assert_eq!(u64::from_le_bytes(out), 0x50);

        // FSP command 202 exposes the authenticated DLC RomFS as a distinct
        // IStorage object keyed by the CNMT-derived DLC Title ID.
        let base_title_id = 0x0100_0000_0000_0000;
        let dlc_index = 7u32;
        let dlc_title_id = base_title_id
            + crate::title_catalog::TITLE_ID_DLC_BASE_OFFSET
            + dlc_index as u64;
        let dlc_romfs = build_test_romfs(&[("dlc.bin", b"guest-visible-dlc")]);
        let dlc_reader = Arc::new(
            crate::romfs::RomFsReader::open(Arc::new(dlc_romfs.clone())).unwrap()
        );
        runtime.attach_verified_dlc_reader(base_title_id, dlc_index, dlc_reader).unwrap();

        let mut dlc_open_payload = [0u8; 16];
        dlc_open_payload[0] = 4; // NcmStorageId_BuiltInUser; imported content is virtualized.
        write_u64(&mut dlc_open_payload, 8, dlc_title_id);
        let dlc_storage_reply = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            fsp, FSP_CMD_OPEN_DATA_STORAGE_BY_DATA_ID, &dlc_open_payload, false, &[], &[],
        );
        assert_eq!(cmif_result(&dlc_storage_reply), RESULT_SUCCESS);
        let dlc_storage = dlc_storage_reply.output_handle.expect("DLC IStorage handle").0;

        let dlc_size_reply = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            dlc_storage, ISTORAGE_CMD_GET_SIZE, &[], false, &[], &[],
        );
        assert_eq!(cmif_result(&dlc_size_reply), RESULT_SUCCESS);
        assert_eq!(read_u64(&dlc_size_reply.raw, 16), Some(dlc_romfs.len() as u64));

        let mut dlc_read_payload = [0u8; 16];
        write_u64(&mut dlc_read_payload, 0, 0);
        write_u64(&mut dlc_read_payload, 8, 16);
        let dlc_rx = [GuestIpcMappedBuffer { address: 0x50_000, size: 64 }];
        let dlc_read_reply = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            dlc_storage, ISTORAGE_CMD_READ, &dlc_read_payload, false, &[], &dlc_rx,
        );
        assert_eq!(cmif_result(&dlc_read_reply), RESULT_SUCCESS);
        let mut dlc_header = [0u8; 16];
        process.address_space().unwrap().read(0x50_000, &mut dlc_header).unwrap();
        assert_eq!(&dlc_header, &dlc_romfs[..16]);

        // 2. appletOE + IApplicationProxy + sub-interfaces
        let am = sm_get_service(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            sm, "appletOE",
        );
        let proxy_reply = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            am, APPLET_OE_CMD_OPEN_APPLICATION_PROXY, &[0; 8], true, &[CUR_PROCESS_HANDLE], &[],
        );
        assert_eq!(cmif_result(&proxy_reply), RESULT_SUCCESS);
        let proxy = proxy_reply.output_handle.unwrap().0;

        let csg = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            proxy, IAPP_PROXY_CMD_GET_COMMON_STATE_GETTER, &[], false, &[], &[],
        ).output_handle.unwrap().0;
        let op = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            csg, CSG_CMD_GET_OPERATION_MODE, &[], false, &[], &[],
        );
        assert_eq!(op.raw[16], APPLET_OPERATION_MODE_HANDHELD);
        let focus = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            csg, CSG_CMD_GET_CURRENT_FOCUS_STATE, &[], false, &[], &[],
        );
        assert_eq!(focus.raw[16], APPLET_FOCUS_STATE_IN_FOCUS);
        let msg_evt = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            csg, CSG_CMD_GET_EVENT_HANDLE, &[], false, &[], &[],
        );
        assert!(msg_evt.output_handle.unwrap().1);
        let msg1 = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            csg, CSG_CMD_RECEIVE_MESSAGE, &[], false, &[], &[],
        );
        assert_eq!(read_u32(&msg1.raw, 16), Some(APPLET_MESSAGE_FOCUS_STATE_CHANGED));
        let msg2 = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            csg, CSG_CMD_RECEIVE_MESSAGE, &[], false, &[], &[],
        );
        assert_eq!(cmif_result(&msg2), RESULT_AM_NO_MESSAGES);

        let sc = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            proxy, IAPP_PROXY_CMD_GET_SELF_CONTROLLER, &[], false, &[], &[],
        ).output_handle.unwrap().0;
        call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sc, SC_CMD_LOCK_EXIT, &[], false, &[], &[]);
        assert_eq!(runtime.am_state().exit_lock_count, 1);
        call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sc, SC_CMD_UNLOCK_EXIT, &[], false, &[], &[]);
        assert_eq!(runtime.am_state().exit_lock_count, 0);
        let layer = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            sc, SC_CMD_CREATE_MANAGED_DISPLAY_LAYER, &[], false, &[], &[],
        );
        assert_eq!(read_u64(&layer.raw, 16), Some(1));

        let wc = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            proxy, IAPP_PROXY_CMD_GET_WINDOW_CONTROLLER, &[], false, &[], &[],
        ).output_handle.unwrap().0;
        let aruid = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            wc, WC_CMD_GET_APPLET_RESOURCE_USER_ID, &[], false, &[], &[],
        );
        assert_eq!(read_u64(&aruid.raw, 16), Some(1));

        let af = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            proxy, IAPP_PROXY_CMD_GET_APPLICATION_FUNCTIONS, &[], false, &[], &[],
        ).output_handle.unwrap().0;
        let lang = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            af, AF_CMD_GET_DESIRED_LANGUAGE, &[], false, &[], &[],
        );
        assert_eq!(read_u64(&lang.raw, 16), Some(u64::from_le_bytes(*b"en-US\0\0\0")));
        let running = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            af, AF_CMD_NOTIFY_RUNNING, &[], false, &[], &[],
        );
        assert_eq!(running.raw[16], 1);
        assert!(runtime.am_state().notified_running);

        // 3. vi:u + IApplicationDisplayService + vsync event + honest OpenLayer fail-closed
        let vi = sm_get_service(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            sm, "vi:u",
        );
        let disp_srv = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            vi, VI_ROOT_CMD_GET_DISPLAY_SERVICE_APP, &0u32.to_le_bytes(), false, &[], &[],
        ).output_handle.unwrap().0;
        let mut disp_name = [0u8; 64];
        disp_name[..7].copy_from_slice(b"Default");
        let open_disp = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            disp_srv, VI_DISP_CMD_OPEN_DISPLAY, &disp_name, false, &[], &[],
        );
        assert_eq!(cmif_result(&open_disp), RESULT_SUCCESS);
        let disp_id = read_u64(&open_disp.raw, 16).unwrap();
        assert_eq!(disp_id, 1);

        let res_reply = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            disp_srv, VI_DISP_CMD_GET_DISPLAY_RESOLUTION, &disp_id.to_le_bytes(), false, &[], &[],
        );
        assert_eq!(read_u64(&res_reply.raw, 16), Some(1280));
        assert_eq!(read_u64(&res_reply.raw, 24), Some(720));

        let vsync = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            disp_srv, VI_DISP_CMD_GET_DISPLAY_VSYNC_EVENT, &disp_id.to_le_bytes(), false, &[], &[],
        );
        assert_eq!(cmif_result(&vsync), RESULT_SUCCESS);
        assert!(vsync.output_handle.unwrap().1);
        runtime.signal_vi_vsync(&mut process, &mut sync_runtime).unwrap();
        assert_eq!(runtime.vi_state().vsync_count, 1);

        let mut open_layer_in = [0u8; 80];
        open_layer_in[..7].copy_from_slice(b"Default");
        write_u64(&mut open_layer_in, 64, 1); // layer_id = 1
        write_u64(&mut open_layer_in, 72, 1); // aruid = 1
        let open_layer = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            disp_srv, VI_DISP_CMD_OPEN_LAYER, &open_layer_in, true, &[], &rx_buf,
        );
        assert_eq!(cmif_result(&open_layer), RESULT_SUCCESS);
        let parcel_len = read_u64(&open_layer.raw, 16).unwrap() as usize;
        assert!(parcel_len >= 28);
        let mut nw = [0u8; 64];
        process.address_space().unwrap().read(0x50_000, &mut nw[..parcel_len]).unwrap();
        let payload_off = read_u32(&nw, 4).unwrap() as usize;
        assert_eq!(read_u32(&nw, payload_off + 8), Some(IGBP_BINDER_ID as u32));

        let close_disp = call_cmif_raw(
            &mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell,
            disp_srv, VI_DISP_CMD_CLOSE_DISPLAY, &disp_id.to_le_bytes(), false, &[], &[],
        );
        assert_eq!(cmif_result(&close_disp), RESULT_SUCCESS);
        assert!(!runtime.vi_state().display_open);
    }

    #[test]
    fn serves_nvnflinger_audren_set_time_apm_and_acc_over_cmif() {
        use crate::guest_memory::{GuestMemory, Permissions};
        use crate::horizon_nvnflinger::IGBP_TX_QUERY;

        let mut memory = GuestMemory::new((PAGE_SIZE * 6) as u64).unwrap();
        memory.map(0x60_000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x88).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut runtime = GuestIpcRuntime::new();
        let (_, sm) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();

        // 1. vi:u -> GetRelayService -> IHOSBinderDriver::TransactParcelAuto(QUERY WIDTH)
        let vi = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "vi:u");
        let disp = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, vi, VI_ROOT_CMD_GET_DISPLAY_SERVICE_APP, &0u32.to_le_bytes(), false, &[], &[]).output_handle.unwrap().0;
        let relay = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, disp, VI_DISP_CMD_GET_RELAY_SERVICE, &[], false, &[], &[]).output_handle.unwrap().0;
        let ref_ok = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, relay, BINDER_CMD_ADJUST_REFCOUNT, &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0], false, &[], &[]);
        assert_eq!(cmif_result(&ref_ok), RESULT_SUCCESS);
        let rel_evt = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, relay, BINDER_CMD_GET_NATIVE_HANDLE, &[1, 0, 0, 0, 0, 0, 0, 0], false, &[], &[]);
        assert_eq!(cmif_result(&rel_evt), RESULT_SUCCESS);
        assert!(rel_evt.output_handle.unwrap().1);

        // Build parcel for IGBP_TX_QUERY(NATIVE_WINDOW_WIDTH = 0)
        let token = "android.gui.IGraphicBufferProducer";
        let mut p_payload = Vec::new();
        p_payload.extend_from_slice(&0x100u32.to_le_bytes());
        p_payload.extend_from_slice(&(token.len() as u32).to_le_bytes());
        for b in token.bytes() {
            p_payload.extend_from_slice(&u16::from(b).to_le_bytes());
        }
        p_payload.extend_from_slice(&0u16.to_le_bytes());
        while p_payload.len() % 4 != 0 { p_payload.push(0); }
        p_payload.extend_from_slice(&0u32.to_le_bytes()); // NATIVE_WINDOW_WIDTH
        let mut p_pkt = Vec::new();
        p_pkt.extend_from_slice(&(p_payload.len() as u32).to_le_bytes());
        p_pkt.extend_from_slice(&16u32.to_le_bytes());
        p_pkt.extend_from_slice(&0u32.to_le_bytes());
        p_pkt.extend_from_slice(&((16 + p_payload.len()) as u32).to_le_bytes());
        p_pkt.extend_from_slice(&p_payload);
        process.address_space_mut().unwrap().write(0x60_000, &p_pkt).unwrap();

        let mut tx_in = [0u8; 12];
        write_u32(&mut tx_in, 0, IGBP_BINDER_ID as u32);
        write_u32(&mut tx_in, 4, IGBP_TX_QUERY);
        let mut tx_req = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE + 12,
            has_pid: false,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 1,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 1,
        };
        write_u32(&mut tx_req.raw, 0, CMIF_SFCI);
        write_u32(&mut tx_req.raw, 8, BINDER_CMD_TRANSACT_PARCEL_AUTO);
        tx_req.raw[CMIF_HEADER_SIZE..CMIF_HEADER_SIZE + 12].copy_from_slice(&tx_in);
        tx_req.send_buffers[0] = GuestIpcMappedBuffer { address: 0x60_000, size: p_pkt.len() as u64 };
        tx_req.receive_buffers[0] = GuestIpcMappedBuffer { address: 0x60_400, size: 0x200 };
        let relay_obj = match process.handle_object(relay).unwrap() {
            GuestHandleObject::Session { object_id } => object_id,
            _ => panic!("expected session"),
        };
        let relay_idx = runtime.sessions.iter().position(|s| s.is_some_and(|e| e.object_id == relay_obj)).unwrap();
        let tx_reply = runtime.dispatch_cmif(&mut process, relay_idx, &tx_req, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell).unwrap();
        assert_eq!(cmif_result(&tx_reply), RESULT_SUCCESS);
        let mut out_p = [0u8; 24];
        process.address_space().unwrap().read(0x60_400, &mut out_p).unwrap();
        assert_eq!(read_u32(&out_p, 16), Some(1280));
        assert_eq!(read_u32(&out_p, 20), Some(0));

        // 2. audren:u -> GetWorkBufferSize -> OpenAudioRenderer -> Start/GetState/QuerySystemEvent
        let audren = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "audren:u");
        let mut param = [0u8; AUDREN_PARAMETER_BYTES];
        write_u32(&mut param, 0, 48_000);
        write_u32(&mut param, 4, 240);
        write_u32(&mut param, 8, 24);
        write_u32(&mut param, 16, 16);
        write_u32(&mut param, 20, 1);
        write_u32(&mut param, 48, 0x3156_4552); // REV1
        let ws = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, audren, AUDREN_MGR_CMD_GET_WORK_BUFFER_SIZE, &param, false, &[], &[]);
        assert_eq!(cmif_result(&ws), RESULT_SUCCESS);
        let work_sz = read_u64(&ws.raw, 16).unwrap();
        let mut open_aud = [0u8; 72];
        open_aud[..AUDREN_PARAMETER_BYTES].copy_from_slice(&param);
        write_u64(&mut open_aud, 56, work_sz);
        let renderer = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, audren, AUDREN_MGR_CMD_OPEN_AUDIO_RENDERER, &open_aud, true, &[CUR_PROCESS_HANDLE, CUR_PROCESS_HANDLE], &[]).output_handle.unwrap().0;
        let st0 = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, renderer, AUDREN_CMD_GET_STATE, &[], false, &[], &[]);
        assert_eq!(read_u32(&st0.raw, 16), Some(1)); // Stopped
        assert_eq!(cmif_result(&call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, renderer, AUDREN_CMD_START, &[], false, &[], &[])), RESULT_SUCCESS);
        let st1 = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, renderer, AUDREN_CMD_GET_STATE, &[], false, &[], &[]);
        assert_eq!(read_u32(&st1.raw, 16), Some(0)); // Started
        assert!(call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, renderer, AUDREN_CMD_QUERY_SYSTEM_EVENT, &[], false, &[], &[]).output_handle.unwrap().1);

        // 3. set & set:sys
        let set_h = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "set");
        let lang = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, set_h, SET_CMD_GET_LANGUAGE_CODE, &[], false, &[], &[]);
        assert_eq!(read_u64(&lang.raw, 16), Some(SUPPORTED_LANGUAGE_CODES[0]));
        let region = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, set_h, SET_CMD_GET_REGION_CODE, &[], false, &[], &[]);
        assert_eq!(read_u32(&region.raw, 16), Some(SET_REGION_USA));
        let setsys = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "set:sys");
        let fw_rx = [GuestIpcMappedBuffer { address: 0x61_000, size: 0x100 }];
        assert_eq!(cmif_result(&call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, setsys, SETSYS_CMD_GET_FIRMWARE_VERSION2, &[], false, &[], &fw_rx)), RESULT_SUCCESS);
        let mut fw = [0u8; 0x100];
        process.address_space().unwrap().read(0x61_000, &mut fw).unwrap();
        assert_eq!(fw[0], 17);
        assert_eq!(&fw[0x68..0x6E], b"17.0.0");

        // 4. time:u
        let time_h = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "time:u");
        let clk = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, time_h, TIME_CMD_GET_USER_SYSTEM_CLOCK, &[], false, &[], &[]).output_handle.unwrap().0;
        let now_reply = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, clk, TIME_SYSCLK_CMD_GET_CURRENT_TIME, &[], false, &[], &[]);
        assert!(read_u64(&now_reply.raw, 16).unwrap() > 1_700_000_000);
        let tz = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, time_h, TIME_CMD_GET_TIME_ZONE_SERVICE, &[], false, &[], &[]).output_handle.unwrap().0;
        let tz_name = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, tz, TIME_TZ_CMD_GET_DEVICE_LOCATION_NAME, &[], false, &[], &[]);
        assert_eq!(&tz_name.raw[16..19], b"UTC");

        // 5. apm & acc:u0
        let apm = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "apm");
        let apm_mode = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, apm, APM_CMD_GET_PERFORMANCE_MODE, &[], false, &[], &[]);
        assert_eq!(read_u32(&apm_mode.raw, 16), Some(APM_PERF_MODE_NORMAL));
        let apm_sess = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, apm, APM_CMD_OPEN_SESSION, &[], false, &[], &[]).output_handle.unwrap().0;
        assert_eq!(cmif_result(&call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, apm_sess, APM_SESSION_CMD_SET_PERF_CONFIG, &[0, 0, 0, 0, 0x34, 0x12, 0, 0], false, &[], &[])), RESULT_SUCCESS);
        let pcfg = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, apm_sess, APM_SESSION_CMD_GET_PERF_CONFIG, &[0, 0, 0, 0], false, &[], &[]);
        assert_eq!(read_u32(&pcfg.raw, 16), Some(0x1234));

        let acc = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "acc:u0");
        assert_eq!(cmif_result(&call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, acc, ACC_CMD_INIT_APP_INFO_NEW, &[0; 8], true, &[], &[])), RESULT_SUCCESS);
        let cnt = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, acc, ACC_CMD_GET_USER_COUNT, &[], false, &[], &[]);
        assert_eq!(read_u32(&cnt.raw, 16), Some(1));
        let prof = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, acc, ACC_CMD_GET_PROFILE, &DEFAULT_LOCAL_USER_UID, false, &[], &[]).output_handle.unwrap().0;
        let pbase = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, prof, ACC_PROFILE_CMD_GET_BASE, &[], false, &[], &[]);
        assert_eq!(cmif_result(&pbase), RESULT_SUCCESS);
        assert_eq!(&pbase.raw[16..32], &DEFAULT_LOCAL_USER_UID);
        assert_eq!(&pbase.raw[16 + 0x18..16 + 0x1E], b"Player");
    }

    #[test]
    fn step13_boot_services_dispatch_and_two_handle_reply() {
        use crate::guest_memory::{GuestMemory, Permissions};

        let scratch_addr = 0x60_000u64;
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(scratch_addr, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x89).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let mut sync_runtime = GuestSyncRuntime::new();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        let mut maxwell = MaxwellCommandProcessorState::new();
        let mut runtime = GuestIpcRuntime::new();
        let (_, sm) = runtime.insert_session(&mut process, IpcServiceKind::Sm).unwrap();
        let session_idx = |rt: &GuestIpcRuntime, proc_ref: &GuestProcessSession, handle: u32| -> usize {
            let oid = match proc_ref.handle_object(handle).unwrap() {
                GuestHandleObject::Session { object_id } => object_id,
                _ => panic!("expected session"),
            };
            rt.sessions.iter().position(|s| s.is_some_and(|e| e.object_id == oid)).unwrap()
        };

        // 1. lm -> OpenLogger -> SetDestination + Log (LEB128 TextLog packet via pointer buffer)
        let lm = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "lm");
        let logger = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, lm, LM_CMD_OPEN_LOGGER, &99u64.to_le_bytes(), true, &[], &[]).output_handle.unwrap().0;
        assert_eq!(cmif_result(&call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, logger, LM_LOGGER_CMD_SET_DESTINATION, &0xFFFFu32.to_le_bytes(), false, &[], &[])), RESULT_SUCCESS);
        assert_eq!(runtime.boot.lm_destination_mask, 0xFFFF);
        let mut lm_pkt = vec![0u8; 0x18];
        lm_pkt[0x10] = 7;
        lm_pkt[0x12] = 1;
        lm_pkt[0x14..0x18].copy_from_slice(&6u32.to_le_bytes());
        lm_pkt.extend_from_slice(&[2, 4, b'b', b'o', b'o', b't']);
        process.address_space_mut().unwrap().write(scratch_addr, &lm_pkt).unwrap();
        let mut log_req = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0u8; HIPC_MESSAGE_SIZE],
            raw_len: 16,
            has_pid: false,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_count: 0,
            pointer_buffers: [
                GuestIpcPointerBuffer { address: scratch_addr, size: lm_pkt.len() as u64 },
                GuestIpcPointerBuffer::default(),
                GuestIpcPointerBuffer::default(),
                GuestIpcPointerBuffer::default(),
            ],
            pointer_count: 1,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
        };
        write_u32(&mut log_req.raw, 0, CMIF_SFCI);
        write_u32(&mut log_req.raw, 8, LM_LOGGER_CMD_LOG);
        let logger_idx = session_idx(&runtime, &process, logger);
        let log_reply = runtime.dispatch_cmif(&mut process, logger_idx, &log_req, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell).unwrap();
        assert_eq!(cmif_result(&log_reply), RESULT_SUCCESS);
        assert_eq!(runtime.boot.lm_records.len(), 1);
        assert_eq!(runtime.boot.lm_records[0].text, "boot");

        // 2. aoc:u -> honest 0 DLC default + event handle + dynamic DLC list
        let aoc = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "aoc:u");
        let aoc_cnt = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, aoc, AOC_CMD_COUNT, &[], true, &[], &[]);
        assert_eq!(read_u32(&aoc_cnt.raw, 16), Some(0));
        let aoc_lst = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, aoc, AOC_CMD_LIST, &[0; 8], true, &[], &[]);
        assert_eq!(read_u32(&aoc_lst.raw, 16), Some(0));
        assert!(call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, aoc, AOC_CMD_GET_LIST_CHANGED_EVENT, &[], false, &[], &[]).output_handle.unwrap().1);
        runtime.set_installed_dlc_indices(vec![5, 1, 2, 1]);
        let aoc_cnt2 = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, aoc, AOC_CMD_COUNT, &[], true, &[], &[]);
        assert_eq!(read_u32(&aoc_cnt2.raw, 16), Some(3));
        let mut aoc_payload = [0u8; 8];
        aoc_payload[0..4].copy_from_slice(&1u32.to_le_bytes()); // start_index = 1
        aoc_payload[4..8].copy_from_slice(&2u32.to_le_bytes()); // count = 2
        let aoc_recv = [GuestIpcMappedBuffer { address: scratch_addr, size: 16 }];
        let aoc_lst2 = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, aoc, AOC_CMD_LIST, &aoc_payload, true, &[], &aoc_recv);
        assert_eq!(read_u32(&aoc_lst2.raw, 16), Some(2));
        let mut out_dlc = [0u8; 8];
        process.address_space().unwrap().read(scratch_addr, &mut out_dlc).unwrap();
        assert_eq!(read_u32(&out_dlc, 0), Some(2));
        assert_eq!(read_u32(&out_dlc, 4), Some(5));
        runtime.set_installed_dlc_indices(Vec::new());

        // 3. pctl -> unrestricted
        let pctl_f = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "pctl");
        let pctl = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, pctl_f, PCTL_FACTORY_CMD_CREATE_SERVICE_WITHOUT_INIT, &[0; 8], true, &[], &[]).output_handle.unwrap().0;
        assert_eq!(cmif_result(&call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, pctl, PCTL_CMD_INITIALIZE, &[], false, &[], &[])), RESULT_SUCCESS);
        let restr = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, pctl, PCTL_CMD_IS_RESTRICTION_ENABLED, &[], false, &[], &[]);
        assert_eq!(restr.raw[16], 0);
        let vr = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, pctl, PCTL_CMD_IS_STEREO_VISION_PERMITTED, &[], false, &[], &[]);
        assert_eq!(vr.raw[16], 1);

        // 4. nifm:u -> offline + 2-copy-handle HIPC response serialization
        let nifm = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "nifm:u");
        let gen = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, nifm, NIFM_CMD_CREATE_GENERAL_SERVICE, &[0; 8], true, &[], &[]).output_handle.unwrap().0;
        let ip = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, gen, NIFM_GEN_CMD_GET_CURRENT_IP_ADDRESS, &[], false, &[], &[]);
        assert_eq!(&ip.raw[16..20], &[0, 0, 0, 0]);
        let wifi = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, gen, NIFM_GEN_CMD_IS_WIRELESS_COMM_ENABLED, &[], false, &[], &[]);
        assert_eq!(wifi.raw[16], 0);
        let req = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, gen, NIFM_GEN_CMD_CREATE_REQUEST, &2u32.to_le_bytes(), false, &[], &[]).output_handle.unwrap().0;
        let evts = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, req, NIFM_REQ_CMD_GET_SYSTEM_EVENT_READABLE_HANDLES, &[], false, &[], &[]);
        let h0 = evts.output_handle.unwrap().0;
        let h1 = evts.extra_copy_handle.expect("second copy handle");
        assert_ne!(h0, h1);
        write_hipc_response(&mut process, scratch_addr, &evts).unwrap();
        let mut resp_bytes = [0u8; 32];
        process.address_space().unwrap().read(scratch_addr, &mut resp_bytes).unwrap();
        assert_eq!(read_u32(&resp_bytes, 8), Some(2 << 1)); // copy_count = 2
        assert_eq!(read_u32(&resp_bytes, 12), Some(h0));
        assert_eq!(read_u32(&resp_bytes, 16), Some(h1));
        let st = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, req, NIFM_REQ_CMD_GET_REQUEST_STATE, &[], false, &[], &[]);
        assert_eq!(read_u32(&st.raw, 16), Some(NIFM_REQUEST_STATE_FREE));
        assert_eq!(cmif_result(&call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, req, NIFM_REQ_CMD_SUBMIT, &[], false, &[], &[])), RESULT_SUCCESS);
        assert_eq!(cmif_result(&call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, req, NIFM_REQ_CMD_GET_RESULT, &[], false, &[], &[])), RESULT_NIFM_OFFLINE);

        // 5. vi:s (cmd 1) & vi:m (cmd 2) + ListDisplays + OpenDefaultDisplay
        let vis = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "vi:s");
        let disp_s = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, vis, VI_SYS_ROOT_CMD_GET_DISPLAY_SERVICE, &1u32.to_le_bytes(), false, &[], &[]).output_handle.unwrap().0;
        let open_def = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, disp_s, VI_DISP_CMD_OPEN_DEFAULT_DISPLAY, &[], false, &[], &[]);
        assert_eq!(read_u64(&open_def.raw, 16), Some(DEFAULT_DISPLAY_ID));
        let vim = sm_get_service(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, sm, "vi:m");
        let disp_m = call_cmif_raw(&mut runtime, &mut process, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell, vim, VI_MGR_ROOT_CMD_GET_DISPLAY_SERVICE, &1u32.to_le_bytes(), false, &[], &[]).output_handle.unwrap().0;
        let mut list_req = ParsedHipcMessage {
            message_type: HIPC_CMIF_REQUEST,
            raw: [0u8; HIPC_MESSAGE_SIZE],
            raw_len: 16,
            has_pid: false,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [
                GuestIpcMappedBuffer { address: scratch_addr, size: 0x60 },
                GuestIpcMappedBuffer::default(),
                GuestIpcMappedBuffer::default(),
                GuestIpcMappedBuffer::default(),
            ],
            receive_count: 1,
        };
        write_u32(&mut list_req.raw, 0, CMIF_SFCI);
        write_u32(&mut list_req.raw, 8, VI_DISP_CMD_LIST_DISPLAYS);
        let disp_m_idx = session_idx(&runtime, &process, disp_m);
        let list_reply = runtime.dispatch_cmif(&mut process, disp_m_idx, &list_req, &mut sync_runtime, &mut gpu_memory_map, &mut maxwell).unwrap();
        assert_eq!(read_u64(&list_reply.raw, 16), Some(1));
        let mut disp_info = [0u8; 0x60];
        process.address_space().unwrap().read(scratch_addr, &mut disp_info).unwrap();
        assert_eq!(&disp_info[..7], b"Default");
        assert_eq!(read_u64(&disp_info, 0x50), Some(1920));
        assert_eq!(read_u64(&disp_info, 0x58), Some(1080));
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
    let extra_handle_bytes = if matches!(reply.output_handle, Some((_, true)))
        && reply.extra_copy_handle.is_some()
    {
        4usize
    } else {
        0usize
    };
    let cmif_offset = 16 + extra_handle_bytes;
    if reply.raw_len > HIPC_MESSAGE_SIZE - cmif_offset {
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
        if is_copy {
            if let Some(extra) = reply.extra_copy_handle {
                write_u32(&mut response, 8, 2 << 1);
                write_u32(&mut response, 12, handle);
                write_u32(&mut response, 16, extra);
            } else {
                write_u32(&mut response, 8, 1 << 1);
                write_u32(&mut response, 12, handle);
            }
        } else {
            write_u32(&mut response, 8, 1 << 5);
            write_u32(&mut response, 12, handle);
        }
    }
    write_u32(&mut response, 4, word1);
    response[cmif_offset..cmif_offset + reply.raw_len].copy_from_slice(&reply.raw[..reply.raw_len]);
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


#[cfg(test)]
mod duplicate_session_control_tests {
    use super::*;
    use crate::guest_memory::{GuestMemory, Permissions};

    #[test]
    fn duplicate_session_control_returns_a_move_alias_to_the_same_object() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut runtime = GuestIpcRuntime::new();
        let (_object_id, original_handle) = runtime.insert_session(
            &mut process,
            IpcServiceKind::Sm,
        ).unwrap();
        let session_index = runtime.session_index_for_handle(&process, original_handle).unwrap();
        let original_object = process.handle_object(original_handle).unwrap();

        let mut request = ParsedHipcMessage {
            message_type: HIPC_CMIF_CONTROL,
            raw: [0; HIPC_MESSAGE_SIZE],
            raw_len: CMIF_HEADER_SIZE,
            has_pid: false,
            copy_handles: [0; MAXIMUM_COPY_HANDLES],
            copy_count: 0,
            move_count: 0,
            pointer_buffers: [GuestIpcPointerBuffer::default(); MAXIMUM_POINTER_BUFFERS],
            pointer_count: 0,
            send_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            send_count: 0,
            receive_buffers: [GuestIpcMappedBuffer::default(); MAXIMUM_MAPPED_BUFFERS],
            receive_count: 0,
        };
        write_u32(&mut request.raw, 0, CMIF_SFCI);
        write_u32(&mut request.raw, 8, 1); // DuplicateSession

        let reply = runtime.dispatch_control(
            &mut process,
            original_handle,
            session_index,
            &request,
        ).unwrap();
        let (duplicate_handle, is_copy) = reply.output_handle.unwrap();
        assert!(!is_copy, "DuplicateSession transfers one newly owned alias");
        assert_eq!(process.handle_object(duplicate_handle).unwrap(), original_object);
        assert_eq!(process.handle_object_reference_count(original_object), 2);

        // Closing one alias leaves the original session and its peer alive.
        process.close_handle(duplicate_handle).unwrap();
        assert_eq!(process.handle_object(original_handle).unwrap(), original_object);
        assert_eq!(process.handle_object_reference_count(original_object), 1);
    }
}
