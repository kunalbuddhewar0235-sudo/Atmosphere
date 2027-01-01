//! Bounded Rust implementation of Switch nvmap, nvhost-as-gpu, nvhost-gpu, and
//! nvhost-ctrl ioctl subsets. GPFIFO2 entries are copied through generation-checked guest
//! GPU mappings into the process-owned transactional Maxwell command decoder.
//!
//! This is the device ioctl backend, not the HIPC/TIPC service transport. The
//! caller must already have authenticated the title and selected the correct
//! process-owned fd/device instance. Unsupported ioctl families fail closed.

use crate::authenticated_title_runtime::AuthenticatedTitleRuntime;
use crate::guest_process::GuestTransferMemoryInfo;
use crate::guest_memory::PAGE_SIZE;
use crate::guest_gpu_memory_map::GuestGpuMemoryObjectIdentity;
use crate::maxwell_command_processor::MaxwellCommandProcessorReport;
use crate::maxwell_pushbuffer::MAX_PUSHBUFFER_WORDS;
use crate::nvhost_syncpoint::{
    NvHostFence, NvHostSyncpointError, NvHostSyncpointTable,
    NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET, NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_WAIT,
    NVGPU_SUBMIT_GPFIFO_SUPPORTED_FLAGS, MAX_NVHOST_USER_EVENTS,
    NVHOST_IOCTL_CTRL_EVENT_KILL, NVHOST_IOCTL_CTRL_EVENT_REGISTER,
    NVHOST_IOCTL_CTRL_EVENT_SIGNAL, NVHOST_IOCTL_CTRL_EVENT_UNREGISTER,
    NVHOST_IOCTL_CTRL_EVENT_WAIT, NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC,
    NVHOST_IOCTL_CTRL_GET_MAX_EVENT_FIFO_CHANNEL, NVHOST_IOCTL_CTRL_SYNCPT_INCR,
    NVHOST_IOCTL_CTRL_SYNCPT_READ, NVHOST_IOCTL_CTRL_SYNCPT_READ_MAX,
    NVHOST_IOCTL_CTRL_SYNCPT_WAIT, NVHOST_IOCTL_CTRL_SYNCPT_WAITEX,
};
use crate::parallel_runtime_contracts::ResourceAccess;
use core::convert::TryFrom;

pub const DEFAULT_SMALL_PAGE_SIZE: u32 = 0x1000;
/// GM20B prefers 128 KiB; 64 KiB and 128 KiB are reported as available.
pub const DEFAULT_BIG_PAGE_SIZE: u32 = 0x2_0000;
pub const GM20B_AVAILABLE_BIG_PAGE_SIZES: u32 = 0x3_0000;
pub const MAX_NV_MAP_OBJECTS: usize = 65_536;
pub const MAX_NV_GPU_MAPPINGS: usize = 65_536;
pub const MAX_NVDRV_OPEN_FILES: usize = 256;
/// Bounded lock IDs modelled for the legacy NvHost control module-mutex ioctl.
pub const MAX_NVHOST_MODULE_MUTEXES: usize = 64;
pub const NVHOST_IOCTL_CTRL_MODULE_MUTEX: u32 = 0x4008_0017;
pub const NVHOST_IOCTL_CTRL_MODULE_REGRDWR: u32 = 0xC018_0018;

pub const NVMAP_IOC_CREATE: u32 = 0xC008_0101;
pub const NVMAP_IOC_FROM_ID: u32 = 0xC008_0103;
pub const NVMAP_IOC_ALLOC: u32 = 0xC020_0104;
pub const NVMAP_IOC_FREE: u32 = 0xC018_0105;
pub const NVMAP_IOC_PARAM: u32 = 0xC00C_0109;
pub const NVMAP_IOC_GET_ID: u32 = 0xC008_010E;

pub const NVGPU_AS_IOCTL_BIND_CHANNEL: u32 = 0x4004_4101;
pub const NVGPU_AS_IOCTL_ALLOC_SPACE: u32 = 0xC018_4102;
pub const NVGPU_AS_IOCTL_FREE_SPACE: u32 = 0xC010_4103;
pub const NVGPU_AS_IOCTL_UNMAP_BUFFER: u32 = 0xC008_4105;
pub const NVGPU_AS_IOCTL_MAP_BUFFER: u32 = 0xC018_4104;
pub const NVGPU_AS_IOCTL_MODIFY: u32 = 0xC028_4106;
pub const NVGPU_AS_IOCTL_MAP_BUFFER_EX: u32 = 0xC038_410A;
pub const NVGPU_AS_IOCTL_GET_VA_REGIONS: u32 = 0xC040_4108;
pub const NVGPU_AS_IOCTL_ALLOC_AS_EX: u32 = 0x4028_4109;

/// Switch GM20B /dev/nvhost-ctrl-gpu discovery ioctls.
pub const NVHOST_CTRL_GPU_ZCULL_GET_CTX_SIZE: u32 = 0x8004_4701;
pub const NVHOST_CTRL_GPU_ZCULL_GET_INFO: u32 = 0x8028_4702;
pub const NVHOST_CTRL_GPU_GET_ACTIVE_SLOT_MASK: u32 = 0x8008_4714;
pub const NVHOST_CTRL_GPU_PMU_GET_LOAD: u32 = 0x8004_4715;
pub const NVHOST_CTRL_GPU_GET_GPU_TIME: u32 = 0xC010_471C;
pub const NVHOST_CTRL_GPU_GET_CHARACTERISTICS: u32 = 0xC0B0_4705;
pub const NVHOST_CTRL_GPU_GET_TPC_MASKS: u32 = 0xC018_4706;
pub const GM20B_GPU_CHARACTERISTICS_SIZE: usize = 0xA0;
pub const GM20B_GPU_TPC_MASKS: u32 = 0x3;

/// Switch /dev/nvhost-gpu channel ioctls.
pub const NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD: u32 = 0x4004_4801;
pub const NVGPU_IOCTL_CHANNEL_ENABLE: u32 = 0x0000_480E;
pub const NVGPU_IOCTL_CHANNEL_DISABLE: u32 = 0x0000_480F;
pub const NVGPU_IOCTL_CHANNEL_PREEMPT: u32 = 0x0000_4810;
pub const NVGPU_IOCTL_CHANNEL_FORCE_RESET: u32 = 0x0000_4811;
pub const NVGPU_IOCTL_CHANNEL_SET_TIMEOUT: u32 = 0x4004_4803;
pub const NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO: u32 = 0x4008_4805;
pub const NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO_EX2: u32 = 0xC020_481A;
pub const NVGPU_IOCTL_CHANNEL_ALLOC_OBJ_CTX: u32 = 0xC010_4809;
pub const NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO: u32 = 0xC018_4808;
pub const NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO_RETRY: u32 = 0xC000_4819;
pub const NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER: u32 = 0xC018_480C;
pub const NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL: u32 = 0x4008_4812;
pub const NVGPU_IOCTL_CHANNEL_SET_PRIORITY: u32 = 0x4004_480D;
pub const NVGPU_IOCTL_CHANNEL_SET_SUBMIT_TIMEOUT: u32 = 0x4004_0007;
pub const NVGPU_IOCTL_CHANNEL_ZCULL_BIND: u32 = 0xC010_480B;
pub const NVGPU_IOCTL_CHANNEL_SET_TIMESLICE: u32 = 0xC004_481D;
pub const NVGPU_IOCTL_CHANNEL_GET_SYNCPOINT: u32 = 0xC008_0002;
pub const NVGPU_IOCTL_CHANNEL_GET_WAITBASE: u32 = 0xC008_0003;
pub const NVGPU_IOCTL_CHANNEL_GET_MODMUTEX: u32 = 0xC008_0004;
pub const NVGPU_IOCTL_CHANNEL_SET_USER_DATA: u32 = 0x4008_4714;
pub const NVGPU_IOCTL_CHANNEL_GET_USER_DATA: u32 = 0x8008_4715;
pub const NVGPU_IOCTL_CHANNEL_GET_ERROR_INFO: u32 = 0x8080_4816;
pub const NVGPU_IOCTL_CHANNEL_GET_ERROR_NOTIFICATION: u32 = 0xC010_4817;
pub const NVGPU_CHANNEL_ERROR_INFO_SIZE: usize = 128;
pub const NVGPU_CHANNEL_ERROR_NOTIFICATION_SIZE: usize = 16;
pub const NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2: u32 = 0xC018_481B;
pub const NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2_RETRY: u32 = 0xC018_481C;
pub const NVGPU_CHANNEL_PRIORITY_LOW: u32 = 50;
pub const NVGPU_CHANNEL_PRIORITY_MEDIUM: u32 = 100;
pub const NVGPU_CHANNEL_PRIORITY_HIGH: u32 = 150;
pub const MAX_NVHOST_GPFIFO_ENTRIES: usize = 1024;
pub const MAX_NVHOST_GPFIFO_INLINE_BYTES: usize = MAX_NVHOST_GPFIFO_ENTRIES * 8;
pub const MAX_NVHOST_SUBMISSION_WORDS: usize = MAX_PUSHBUFFER_WORDS;
pub const NVGPU_GPFIFO_ENTRY_PUSHBUFFER: u32 = 1 << 9;
pub const NVGPU_GPFIFO_ENTRY_SIZE_SHIFT: u32 = 10;
pub const NVGPU_GPFIFO_ENTRY_SIZE_MASK: u32 = 0x001F_FFFF;

pub const NVMAP_ALLOC_FLAG_READ_WRITE: u32 = 1;
pub const NVMAP_ALLOC_SUPPORTED_FLAGS: u32 =
    NVMAP_ALLOC_FLAG_READ_WRITE | NVMAP_ALLOC_FLAG_WAS_UNCACHED;
pub const NVMAP_ALLOC_FLAG_WAS_UNCACHED: u32 = 1 << 1;
pub const NVMAP_FREE_FLAG_WAS_UNCACHED: u32 = 1;

pub const NVGPU_AS_FLAG_FIXED_OFFSET: u32 = 1;
pub const NVGPU_AS_FLAG_CACHEABLE: u32 = 1 << 2;
pub const NVGPU_AS_FLAG_MODIFY: u32 = 1 << 8;
pub const NVGPU_AS_MAP_SUPPORTED_FLAGS: u32 =
    NVGPU_AS_FLAG_FIXED_OFFSET | NVGPU_AS_FLAG_CACHEABLE;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum NvResultCode {
    Success = 0,
    NotImplemented = 1,
    NotSupported = 2,
    NotInitialized = 3,
    Timeout = 5,
    InsufficientMemory = 6,
    ReadOnlyAttribute = 7,
    InvalidState = 8,
    InvalidAddress = 9,
    InvalidSize = 10,
    BadValue = 11,
    AlreadyAllocated = 13,
    Busy = 14,
    ResourceError = 15,
    IoctlFailed = 0x3000F,
    AccessDenied = 0x30010,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NvDrvDevice {
    NvMap,
    NvHostAsGpu,
    NvHostGpu,
    NvHostCtrl,
    NvHostCtrlGpu,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NvDrvReply {
    pub result: NvResultCode,
    pub output: Vec<u8>,
}

impl NvDrvReply {
    fn success(output: Vec<u8>) -> Self {
        Self { result: NvResultCode::Success, output }
    }

    fn failure(result: NvResultCode) -> Self {
        Self { result, output: Vec::new() }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NvDrvError {
    InvalidArgument,
    InvalidIoctl,
    InvalidInputLength,
    InvalidPadding,
    InvalidHandle,
    InvalidState,
    InvalidSize,
    InvalidAddress,
    InvalidFlags,
    Unsupported,
    NotSupported,
    Busy,
    Timeout,
    UncachedRequired,
    AllocationFailure,
    AddressSpace,
    IdentityMismatch,
    AlreadyAllocated,
    CounterExhausted,
    NotInitialized,
}

impl NvDrvError {
    pub const fn result(self) -> NvResultCode {
        match self {
            Self::InvalidArgument
            | Self::InvalidIoctl
            | Self::InvalidInputLength
            | Self::InvalidPadding
            | Self::InvalidFlags => NvResultCode::BadValue,
            Self::InvalidHandle => NvResultCode::BadValue,
            Self::InvalidState | Self::IdentityMismatch => NvResultCode::InvalidState,
            Self::AlreadyAllocated => NvResultCode::AlreadyAllocated,
            Self::InvalidSize => NvResultCode::InvalidSize,
            Self::InvalidAddress => NvResultCode::InvalidAddress,
            Self::Unsupported => NvResultCode::NotImplemented,
            Self::NotSupported => NvResultCode::NotSupported,
            Self::NotInitialized => NvResultCode::NotInitialized,
            Self::Busy => NvResultCode::Busy,
            Self::Timeout => NvResultCode::Timeout,
            Self::UncachedRequired => NvResultCode::AccessDenied,
            Self::AllocationFailure | Self::CounterExhausted => NvResultCode::InsufficientMemory,
            Self::AddressSpace => NvResultCode::InvalidAddress,
        }
    }
}

pub trait NvDrvMemoryApi {
    fn is_uncached_guest_range(&self, address: u64, length: usize)
        -> Result<bool, NvDrvError>;
    fn register_gpu_memory(
        &mut self,
        memory_handle: u32,
        address: u64,
        length: u64,
        access: ResourceAccess,
    ) -> Result<GuestGpuMemoryObjectIdentity, NvDrvError>;
    fn unregister_gpu_memory(
        &mut self,
        identity: GuestGpuMemoryObjectIdentity,
    ) -> Result<(), NvDrvError>;
    fn add_gpu_va_regions(&mut self, regions: &[(u64, u32, u64)])
        -> Result<(), NvDrvError>;
    fn reserve_gpu_va(
        &self,
        pages: u64,
        page_size: u32,
        alignment: u64,
    ) -> Result<u64, NvDrvError>;
    fn reserve_gpu_va_at(
        &self,
        address: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<u64, NvDrvError>;
    fn gpu_va_reservation_contains(
        &self,
        address: u64,
        byte_len: u64,
        page_size: u32,
    ) -> Result<bool, NvDrvError>;
    fn free_gpu_va(
        &self,
        address: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<(), NvDrvError>;
    fn free_gpu_va_batch(
        &mut self,
        spaces: &[(u64, u64, u32)],
    ) -> Result<(), NvDrvError>;
    fn remove_gpu_va_regions(
        &mut self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), NvDrvError>;
    fn map_gpu_buffer(
        &mut self,
        identity: GuestGpuMemoryObjectIdentity,
        buffer_offset: u64,
        mapping_size: u64,
        gpu_va: u64,
    ) -> Result<(), NvDrvError>;
    fn unmap_gpu_buffer(&mut self, gpu_va: u64) -> Result<(), NvDrvError>;
    fn read_guest_gpu_memory(&self, gpu_va: u64, output: &mut [u8])
        -> Result<(), NvDrvError>;
    fn process_maxwell_pushbuffer_segments(
        &mut self,
        segments: &[&[u32]],
    ) -> Result<MaxwellCommandProcessorReport, NvDrvError>;

    /// Retain physical pages for every active guest GPU mapping before the
    /// submission ID becomes visible to the frame coordinator.
    fn retain_gpu_submission(&mut self, _submission_id: u64) -> Result<(), NvDrvError> {
        Ok(())
    }

    /// Roll back a retained submission when queue submission was not accepted.
    fn release_gpu_submission(&mut self, _submission_id: u64) -> Result<(), NvDrvError> {
        Ok(())
    }
}

impl NvDrvMemoryApi for AuthenticatedTitleRuntime {
    fn is_uncached_guest_range(
        &self,
        address: u64,
        length: usize,
    ) -> Result<bool, NvDrvError> {
        AuthenticatedTitleRuntime::guest_memory_is_uncached(self, address, length)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn register_gpu_memory(
        &mut self,
        memory_handle: u32,
        address: u64,
        length: u64,
        access: ResourceAccess,
    ) -> Result<GuestGpuMemoryObjectIdentity, NvDrvError> {
        AuthenticatedTitleRuntime::register_gpu_memory(self, memory_handle, address, length, access)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn unregister_gpu_memory(
        &mut self,
        identity: GuestGpuMemoryObjectIdentity,
    ) -> Result<(), NvDrvError> {
        AuthenticatedTitleRuntime::unregister_gpu_memory(self, identity).map_err(|_| NvDrvError::Busy)
    }

    fn add_gpu_va_regions(&mut self, regions: &[(u64, u32, u64)])
        -> Result<(), NvDrvError> {
        AuthenticatedTitleRuntime::add_gpu_va_regions(self, regions).map_err(|_| NvDrvError::AddressSpace)
    }

    fn reserve_gpu_va(
        &self,
        pages: u64,
        page_size: u32,
        alignment: u64,
    ) -> Result<u64, NvDrvError> {
        AuthenticatedTitleRuntime::reserve_gpu_va(self, pages, page_size, alignment)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn reserve_gpu_va_at(
        &self,
        address: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<u64, NvDrvError> {
        AuthenticatedTitleRuntime::reserve_gpu_va_at(self, address, pages, page_size)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn gpu_va_reservation_contains(
        &self,
        address: u64,
        byte_len: u64,
        page_size: u32,
    ) -> Result<bool, NvDrvError> {
        AuthenticatedTitleRuntime::guest_gpu_va_reservation_contains(self, address, byte_len, page_size)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn free_gpu_va(
        &self,
        address: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<(), NvDrvError> {
        AuthenticatedTitleRuntime::free_gpu_va(self, address, pages, page_size).map_err(|_| NvDrvError::Busy)
    }

    fn free_gpu_va_batch(
        &mut self,
        spaces: &[(u64, u64, u32)],
    ) -> Result<(), NvDrvError> {
        AuthenticatedTitleRuntime::free_gpu_va_batch(self, spaces)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn remove_gpu_va_regions(
        &mut self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), NvDrvError> {
        AuthenticatedTitleRuntime::remove_gpu_va_regions(self, regions)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn map_gpu_buffer(
        &mut self,
        identity: GuestGpuMemoryObjectIdentity,
        buffer_offset: u64,
        mapping_size: u64,
        gpu_va: u64,
    ) -> Result<(), NvDrvError> {
        AuthenticatedTitleRuntime::map_gpu_buffer(self, identity, buffer_offset, mapping_size, gpu_va)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn unmap_gpu_buffer(&mut self, gpu_va: u64) -> Result<(), NvDrvError> {
        AuthenticatedTitleRuntime::unmap_gpu_buffer(self, gpu_va).map_err(|_| NvDrvError::Busy)
    }

    fn read_guest_gpu_memory(&self, gpu_va: u64, output: &mut [u8])
        -> Result<(), NvDrvError> {
        if output.is_empty() {
            return Err(NvDrvError::InvalidSize);
        }
        AuthenticatedTitleRuntime::read_guest_gpu_memory_with_revision(self, gpu_va, output)
            .map(|_| ())
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn process_maxwell_pushbuffer_segments(
        &mut self,
        segments: &[&[u32]],
    ) -> Result<MaxwellCommandProcessorReport, NvDrvError> {
        let batch = AuthenticatedTitleRuntime::process_maxwell_pushbuffer_segments(self, segments)
            .map_err(|error| match error {
                crate::authenticated_title_runtime::AuthenticatedTitleRuntimeError::Released =>
                    NvDrvError::InvalidState,
                _ => NvDrvError::InvalidArgument,
            })?;
        let report = batch.report();
        drop(batch);
        Ok(report)
    }

    fn retain_gpu_submission(&mut self, submission_id: u64) -> Result<(), NvDrvError> {
        AuthenticatedTitleRuntime::retain_gpu_submission(self, submission_id)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn release_gpu_submission(&mut self, submission_id: u64) -> Result<(), NvDrvError> {
        AuthenticatedTitleRuntime::retire_gpu_submission(self, submission_id)
            .map_err(|_| NvDrvError::AddressSpace)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NvMapObject {
    id: u32,
    handle: u32,
    size: u32,
    align: u32,
    flags: u32,
    kind: u8,
    address: u64,
    ref_count: u32,
    mapping_count: u32,
    identity: Option<GuestGpuMemoryObjectIdentity>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NvGpuMapping {
    gpu_va: u64,
    pages: u64,
    page_size: u32,
    memory_handle: u32,
    owns_reservation: bool,
    mapped: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct VaRegion {
    base: u64,
    page_size: u32,
    pages: u64,
}

#[derive(Default)]
struct NvMapDevice {
    next_handle: u32,
    next_id: u32,
    objects: Vec<NvMapObject>,
}

impl NvMapDevice {
    fn next_counter(counter: &mut u32) -> Result<u32, NvDrvError> {
        let current = *counter;
        if current == 0 || current == u32::MAX {
            return Err(NvDrvError::CounterExhausted);
        }
        *counter = current + 1;
        Ok(current)
    }

    fn create(&mut self, size: u32) -> Result<u32, NvDrvError> {
        if size == 0 { return Err(NvDrvError::InvalidSize); }
        if self.objects.len() >= MAX_NV_MAP_OBJECTS {
            return Err(NvDrvError::AllocationFailure);
        }
        self.objects.try_reserve(1).map_err(|_| NvDrvError::AllocationFailure)?;
        let handle = if self.next_handle == 0 { self.next_handle = 1; Self::next_counter(&mut self.next_handle)? }
                     else { Self::next_counter(&mut self.next_handle)? };
        let id = if self.next_id == 0 { self.next_id = 1; Self::next_counter(&mut self.next_id)? }
                 else { Self::next_counter(&mut self.next_id)? };
        self.objects.push(NvMapObject {
            id, handle, size, align: DEFAULT_SMALL_PAGE_SIZE,
            flags: 0, kind: 0, address: 0, ref_count: 1,
            mapping_count: 0, identity: None,
        });
        Ok(handle)
    }

    fn object_index_by_handle(&self, handle: u32) -> Result<usize, NvDrvError> {
        if handle == 0 { return Err(NvDrvError::InvalidHandle); }
        self.objects.iter().position(|object| object.handle == handle)
            .ok_or(NvDrvError::InvalidHandle)
    }

    fn object_index_by_id(&self, id: u32) -> Result<usize, NvDrvError> {
        self.objects.iter().position(|object| object.id == id)
            .ok_or(NvDrvError::InvalidHandle)
    }

    fn alloc<M: NvDrvMemoryApi>(
        &mut self,
        input: &[u8],
        memory: &mut M,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 32)?;
        let handle = read_u32(input, 0)?;
        let heapmask = read_u32(input, 4)?;
        let flags = read_u32(input, 8)?;
        let mut align = read_u32(input, 12)?;
        let kind = input[16];
        let address = read_u64(input, 24)?;
        if input[17..24].iter().any(|byte| *byte != 0) {
            return Err(NvDrvError::InvalidPadding);
        }
        // The backend binds caller-owned guest virtual memory. Only the
        // default heap is implemented. WAS_UNCACHED (bit 1) is retained for
        // the documented FREE response; the CPU range itself is independently
        // required to have SVC 0x03 Uncached attributes.
        if heapmask != 0 {
            return Err(NvDrvError::NotSupported);
        }
        if flags & !NVMAP_ALLOC_SUPPORTED_FLAGS != 0 {
            return Err(NvDrvError::InvalidFlags);
        }
        if align != 0 && !align.is_power_of_two() {
            return Err(NvDrvError::InvalidArgument);
        }
        align = align.max(DEFAULT_SMALL_PAGE_SIZE);
        if address == 0 || address % u64::from(DEFAULT_SMALL_PAGE_SIZE) != 0
            || address % u64::from(align) != 0
        {
            // The NVMAP_IOC_ALLOC addr==0 transfer-memory variant is not
            // implemented. INvDrvServices::MapSharedMem uses its separate,
            // explicit transfer-memory handle path for shared NvMap backing.
            return Err(NvDrvError::InvalidAddress);
        }
        let index = self.object_index_by_handle(handle)?;
        let object = self.objects[index];
        if object.identity.is_some() {
            return Err(NvDrvError::AlreadyAllocated);
        }
        let attribute_len = align_up_u64(u64::from(object.size), u64::from(DEFAULT_SMALL_PAGE_SIZE))
            .ok_or(NvDrvError::InvalidSize)?;
        let attribute_len_usize = usize::try_from(attribute_len).map_err(|_| NvDrvError::InvalidSize)?;
        if !memory.is_uncached_guest_range(address, attribute_len_usize)? {
            return Err(NvDrvError::UncachedRequired);
        }
        let access = if flags & NVMAP_ALLOC_FLAG_READ_WRITE != 0 {
            ResourceAccess::ReadWrite
        } else {
            ResourceAccess::ReadOnly
        };
        let identity = memory.register_gpu_memory(handle, address, u64::from(object.size), access)?;
        self.objects[index].align = align;
        self.objects[index].flags = flags;
        self.objects[index].kind = kind;
        self.objects[index].address = address;
        self.objects[index].identity = Some(identity);

        let mut output = try_clone_input(input)?;
        write_u32(&mut output, 12, align)?;
        Ok(output)
    }

    fn map_shared_memory<M: NvDrvMemoryApi>(
        &mut self,
        handle: u32,
        transfer_memory: GuestTransferMemoryInfo,
        memory: &mut M,
    ) -> Result<(), NvDrvError> {
        let index = self.object_index_by_handle(handle)?;
        let object = self.objects[index];
        if object.identity.is_some() {
            return Err(NvDrvError::AlreadyAllocated);
        }
        let address = transfer_memory.address;
        let object_size = u64::from(object.size);
        let attribute_len = align_up_u64(object_size, u64::from(DEFAULT_SMALL_PAGE_SIZE))
            .ok_or(NvDrvError::InvalidSize)?;
        let attribute_len_usize = usize::try_from(attribute_len)
            .map_err(|_| NvDrvError::InvalidSize)?;
        if address == 0 || address % u64::from(DEFAULT_SMALL_PAGE_SIZE) != 0
            || transfer_memory.size < attribute_len
        {
            return Err(NvDrvError::InvalidSize);
        }
        if !memory.is_uncached_guest_range(address, attribute_len_usize)? {
            return Err(NvDrvError::UncachedRequired);
        }
        // TransferMemory is the explicit capability authorizing this alias.
        // Register the same generation-checked guest range for GPU access;
        // no host-side byte copy or fabricated allocation is performed.
        let identity = memory.register_gpu_memory(
            handle, address, object_size, ResourceAccess::ReadWrite,
        )?;
        self.objects[index].align = DEFAULT_SMALL_PAGE_SIZE;
        self.objects[index].flags = NVMAP_ALLOC_FLAG_READ_WRITE;
        self.objects[index].kind = 0;
        self.objects[index].address = address;
        self.objects[index].identity = Some(identity);
        Ok(())
    }

    fn free<M: NvDrvMemoryApi>(
        &mut self,
        input: &[u8],
        memory: &mut M,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 24)?;
        let handle = read_u32(input, 0)?;
        if read_u32(input, 4)? != 0 {
            return Err(NvDrvError::InvalidPadding);
        }
        let index = self.object_index_by_handle(handle)?;
        let object = self.objects[index];
        let mut output = try_clone_input(input)?;
        write_u64(&mut output, 8, 0)?;
        write_u32(&mut output, 16, object.size)?;
        write_u32(&mut output, 20, 0)?;

        if object.ref_count > 1 {
            self.objects[index].ref_count -= 1;
            // Duplicate references remain, so the allocation address is not
            // released and WAS_UNCACHED is not reported yet.
            return Ok(output);
        }
        if object.mapping_count != 0 {
            return Err(NvDrvError::Busy);
        }

        if let Some(identity) = object.identity {
            memory.unregister_gpu_memory(identity)?;
        }
        write_u64(&mut output, 8, object.address)?;
        let free_flags = if object.flags & NVMAP_ALLOC_FLAG_WAS_UNCACHED != 0 {
            NVMAP_FREE_FLAG_WAS_UNCACHED
        } else {
            0
        };
        write_u32(&mut output, 20, free_flags)?;
        self.objects.remove(index);
        Ok(output)
    }

    fn param(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 12)?;
        let index = self.object_index_by_handle(read_u32(input, 0)?)?;
        let object = self.objects[index];
        if object.identity.is_none() {
            return Err(NvDrvError::InvalidState);
        }
        let param = read_u32(input, 4)?;
        let value = match param {
            1 => object.size,
            2 => object.align,
            3 => return Err(NvDrvError::Unsupported), // Switchbrew: BASE returns error.
            4 => 0x4000_0000,                         // Switchbrew documents fixed NvMap heap.
            5 => u32::from(object.kind),
            6 => 0,                                   // Compression parameter is unused.
            _ => return Err(NvDrvError::InvalidArgument),
        };
        let mut output = try_clone_input(input)?;
        write_u32(&mut output, 8, value)?;
        Ok(output)
    }

    fn map_count_delta(&mut self, handle: u32, increment: bool) -> Result<(), NvDrvError> {
        let index = self.object_index_by_handle(handle)?;
        if increment {
            self.objects[index].mapping_count = self.objects[index].mapping_count
                .checked_add(1).ok_or(NvDrvError::CounterExhausted)?;
        } else {
            self.objects[index].mapping_count = self.objects[index].mapping_count
                .checked_sub(1).ok_or(NvDrvError::InvalidState)?;
        }
        Ok(())
    }

    fn identity_and_size(
        &self,
        handle: u32,
    ) -> Result<(GuestGpuMemoryObjectIdentity, u32, u32, u8, u64), NvDrvError> {
        let object = self.objects.get(self.object_index_by_handle(handle)?)
            .ok_or(NvDrvError::InvalidHandle)?;
        if object.address == 0 {
            return Err(NvDrvError::InvalidState);
        }
        let identity = object.identity.ok_or(NvDrvError::InvalidState)?;
        Ok((identity, object.size, object.align, object.kind, object.address))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NvGpuReservation {
    base: u64,
    pages: u64,
    page_size: u32,
}

struct NvHostAsGpuDevice {
    initialized: bool,
    big_page_size: u32,
    small_region: Option<VaRegion>,
    big_region: Option<VaRegion>,
    channel_fd: Option<i32>,
    reservations: Vec<NvGpuReservation>,
    mappings: Vec<NvGpuMapping>,
}

impl Default for NvHostAsGpuDevice {
    fn default() -> Self {
        Self {
            initialized: false,
            big_page_size: DEFAULT_BIG_PAGE_SIZE,
            small_region: None,
            big_region: None,
            channel_fd: None,
            reservations: Vec::new(),
            mappings: Vec::new(),
        }
    }
}

impl NvHostAsGpuDevice {
    fn page_size_for_fixed_range(
        &self,
        gpu_va: u64,
        mapping_size: u64,
    ) -> Option<u32> {
        fn contains(
            base: u64,
            pages: u64,
            page_size: u32,
            gpu_va: u64,
            mapping_size: u64,
        ) -> bool {
            let Some(region_bytes) = pages.checked_mul(u64::from(page_size)) else {
                return false;
            };
            let Some(region_end) = base.checked_add(region_bytes) else {
                return false;
            };
            let Some(mapping_end) = gpu_va.checked_add(mapping_size) else {
                return false;
            };
            gpu_va >= base && mapping_end <= region_end
        }

        self.reservations.iter().find_map(|reservation| {
            contains(
                reservation.base,
                reservation.pages,
                reservation.page_size,
                gpu_va,
                mapping_size,
            ).then_some(reservation.page_size)
        }).or_else(|| {
            [self.small_region, self.big_region].into_iter().flatten().find_map(|region| {
                contains(
                    region.base,
                    region.pages,
                    region.page_size,
                    gpu_va,
                    mapping_size,
                ).then_some(region.page_size)
            })
        })
    }

    fn alloc_as_ex<M: NvDrvMemoryApi>(&mut self, input: &[u8], memory: &mut M)
        -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 40)?;
        if self.initialized || !self.mappings.is_empty() {
            return Err(NvDrvError::Busy);
        }
        // Nintendo Switch NVGPU_AS_IOCTL_ALLOC_AS_EX wire layout:
        // big_page_size, as_fd, flags, reserved, va_range_start/end/split.
        // The previous implementation transposed big_page_size and flags,
        // causing valid Switch payloads to fail before the VA space existed.
        let mut big_page_size = read_u32(input, 0)?;
        let as_fd = read_u32(input, 4)? as i32;
        let flags = read_u32(input, 8)?;
        let reserved = read_u32(input, 12)?;
        let start = read_u64(input, 16)?;
        let end = read_u64(input, 24)?;
        let split = read_u64(input, 32)?;
        if flags != 0 || as_fd != 0 || reserved != 0 {
            return Err(NvDrvError::InvalidArgument);
        }
        if big_page_size == 0 { big_page_size = DEFAULT_BIG_PAGE_SIZE; }
        if !matches!(big_page_size, 0x1_0000 | 0x2_0000)
            || GM20B_AVAILABLE_BIG_PAGE_SIZES & big_page_size == 0
        {
            return Err(NvDrvError::InvalidSize);
        }
        if start == 0 || start >= split || split >= end
            || start % u64::from(DEFAULT_SMALL_PAGE_SIZE) != 0
            || split % u64::from(big_page_size) != 0
            || end % u64::from(big_page_size) != 0
        {
            return Err(NvDrvError::InvalidAddress);
        }
        let small_bytes = split - start;
        let big_bytes = end - split;
        let small_pages = small_bytes / u64::from(DEFAULT_SMALL_PAGE_SIZE);
        let big_pages = big_bytes / u64::from(big_page_size);
        if small_pages == 0 || big_pages == 0 {
            return Err(NvDrvError::InvalidSize);
        }
        memory.add_gpu_va_regions(&[
            (start, DEFAULT_SMALL_PAGE_SIZE, small_pages),
            (split, big_page_size, big_pages),
        ])?;
        self.big_page_size = big_page_size;
        self.small_region = Some(VaRegion {
            base: start, page_size: DEFAULT_SMALL_PAGE_SIZE, pages: small_pages,
        });
        self.big_region = Some(VaRegion {
            base: split, page_size: big_page_size, pages: big_pages,
        });
        self.initialized = true;
        try_clone_input(input)
    }

    fn get_va_regions(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 64)?;
        let small = self.small_region.ok_or(NvDrvError::InvalidState)?;
        let big = self.big_region.ok_or(NvDrvError::InvalidState)?;
        let mut output = try_clone_input(input)?;
        write_u32(&mut output, 8, 0x30)?;
        write_u32(&mut output, 12, 0)?;
        encode_va_region(&mut output, 16, small)?;
        encode_va_region(&mut output, 40, big)?;
        Ok(output)
    }

    fn alloc_space<M: NvDrvMemoryApi>(&mut self, input: &[u8], memory: &M)
        -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 24)?;
        let pages = u64::from(read_u32(input, 0)?);
        let page_size = read_u32(input, 4)?;
        let flags = read_u32(input, 8)?;
        let reserved = read_u32(input, 12)?;
        let union_value = read_u64(input, 16)?;
        if reserved != 0 {
            return Err(NvDrvError::InvalidPadding);
        }
        if flags & !NVGPU_AS_FLAG_FIXED_OFFSET != 0 {
            return Err(NvDrvError::InvalidFlags);
        }
        if pages == 0 || page_size == 0 {
            return Err(NvDrvError::InvalidSize);
        }
        if self.reservations.len() >= MAX_NV_GPU_MAPPINGS
            || self.reservations.try_reserve(1).is_err()
        {
            return Err(NvDrvError::AllocationFailure);
        }
        let gpu_va = if flags & NVGPU_AS_FLAG_FIXED_OFFSET != 0 {
            memory.reserve_gpu_va_at(union_value, pages, page_size)?
        } else {
            let alignment = if union_value == 0 { u64::from(page_size) } else { union_value };
            if alignment < u64::from(page_size)
                || alignment % u64::from(page_size) != 0
                || !alignment.is_power_of_two()
            {
                return Err(NvDrvError::InvalidAddress);
            }
            memory.reserve_gpu_va(pages, page_size, alignment)?
        };
        self.reservations.push(NvGpuReservation { base: gpu_va, pages, page_size });
        let mut output = try_clone_input(input)?;
        write_u64(&mut output, 16, gpu_va)?;
        Ok(output)
    }

    fn free_space<M: NvDrvMemoryApi>(&mut self, input: &[u8], memory: &M)
        -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 16)?;
        let gpu_va = read_u64(input, 0)?;
        let pages = u64::from(read_u32(input, 8)?);
        let page_size = read_u32(input, 12)?;
        let index = self.reservations.iter().position(|reservation| {
            reservation.base == gpu_va
                && reservation.pages == pages
                && reservation.page_size == page_size
        }).ok_or(NvDrvError::InvalidAddress)?;
        memory.free_gpu_va(gpu_va, pages, page_size)?;
        self.reservations.remove(index);
        try_clone_input(input)
    }

    /// Legacy Switch MAP_BUFFER maps the complete NvMap allocation. Its
    /// 24-byte layout has one reserved word, an in/out page-size field, and
    /// an offset/alignment union.
    /// Reuse the checked EX mapping path so both ioctl variants share mapping
    /// lifetime, bounds validation and rollback behavior.
    fn map_buffer<M: NvDrvMemoryApi>(
        &mut self,
        input: &[u8],
        nvmap: &mut NvMapDevice,
        memory: &mut M,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 24)?;
        let flags = read_u32(input, 0)?;
        let reserved0 = read_u32(input, 4)?;
        let memory_handle = read_u32(input, 8)?;
        let requested_page_size = read_u32(input, 12)?;
        let align_or_offset = read_u64(input, 16)?;
        if reserved0 != 0 {
            return Err(NvDrvError::InvalidPadding);
        }
        // MAP_BUFFER's page-size word is a GPU address-space page size, not
        // the NvMap CPU allocation alignment. Let the common mapper validate
        // the requested page size against this address space.
        let mut extended = [0u8; 40];
        write_u32(&mut extended, 0, flags)?;
        write_u32(&mut extended, 4, u32::MAX)?;
        write_u32(&mut extended, 8, memory_handle)?;
        write_u32(&mut extended, 12, requested_page_size)?;
        write_u64(&mut extended, 16, 0)?;
        write_u64(&mut extended, 24, 0)?;
        write_u64(&mut extended, 32, align_or_offset)?;

        let mapped = self.map_buffer_ex(&extended, nvmap, memory)?;
        let gpu_va = read_u64(&mapped, 32)?;
        let page_size = read_u32(&mapped, 12)?;
        let mut output = try_clone_input(input)?;
        write_u32(&mut output, 12, page_size)?;
        write_u64(&mut output, 16, gpu_va)?;
        Ok(output)
    }

    fn map_buffer_ex2<M: NvDrvMemoryApi>(
        &mut self,
        input: &[u8],
        nvmap: &mut NvMapDevice,
        memory: &mut M,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 56)?;
        let unknown0 = read_u64(input, 40)?;
        let unknown1 = read_u32(input, 48)?;
        let reserved = read_u32(input, 52)?;
        if reserved != 0 {
            return Err(NvDrvError::InvalidPadding);
        }
        // The three trailing fields are not characterized by the Switch
        // ABI reference. Accept only zero values; nonzero variants remain
        // fail-closed rather than being dropped during translation.
        if unknown0 != 0 || unknown1 != 0 {
            return Err(NvDrvError::NotSupported);
        }
        let mapped = self.map_buffer_ex(&input[..40], nvmap, memory)?;
        let mut output = try_clone_input(input)?;
        output[..40].copy_from_slice(&mapped);
        Ok(output)
    }

    /// Switch NVGPU_AS_IOCTL_MODIFY uses the distinct 0x100 MODIFY flag and
    /// changes the compression kind of an already-mapped VA range. The
    /// current guest-memory/Vulkan mapping model has no Tegra kind/comptag
    /// representation, so validate the wire layout and fail closed instead
    /// of treating this command as a second MAP_BUFFER request.
    fn modify_buffer(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 40)?;
        let flags = read_u32(input, 0)?;
        let _kind = read_u32(input, 4)?;
        let memory_handle = read_u32(input, 8)?;
        let page_size = read_u32(input, 12)?;
        let buffer_offset = read_u64(input, 16)?;
        let mapping_size = read_u64(input, 24)?;
        let gpu_va = read_u64(input, 32)?;
        if flags != NVGPU_AS_FLAG_MODIFY {
            return Err(NvDrvError::InvalidFlags);
        }
        if memory_handle != 0 || page_size != 0 {
            return Err(NvDrvError::InvalidArgument);
        }
        if mapping_size == 0
            || buffer_offset % u64::from(DEFAULT_SMALL_PAGE_SIZE) != 0
            || mapping_size % u64::from(DEFAULT_SMALL_PAGE_SIZE) != 0
        {
            return Err(NvDrvError::InvalidSize);
        }
        if gpu_va == 0 || gpu_va % u64::from(DEFAULT_SMALL_PAGE_SIZE) != 0 {
            return Err(NvDrvError::InvalidAddress);
        }
        let requested_end = gpu_va.checked_add(mapping_size)
            .ok_or(NvDrvError::InvalidAddress)?;
        let mapped = self.mappings.iter().any(|mapping| {
            let Some(mapped_bytes) = mapping.pages.checked_mul(u64::from(mapping.page_size)) else {
                return false;
            };
            let Some(mapped_end) = mapping.gpu_va.checked_add(mapped_bytes) else {
                return false;
            };
            gpu_va >= mapping.gpu_va && requested_end <= mapped_end
        });
        if !mapped {
            return Err(NvDrvError::InvalidAddress);
        }
        Err(NvDrvError::NotSupported)
    }

    fn map_buffer_ex<M: NvDrvMemoryApi>(
        &mut self,
        input: &[u8],
        nvmap: &mut NvMapDevice,
        memory: &mut M,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 40)?;
        // NVGPU_AS_IOCTL_MAP_BUFFER_EX carries an in/out GPU page_size at
        // offset 0x0C. Zero lets the driver choose the small-page region.
        if !self.initialized {
            return Err(NvDrvError::InvalidState);
        }
        let flags = read_u32(input, 0)?;
        let kind = read_u32(input, 4)?;
        let memory_handle = read_u32(input, 8)?;
        let requested_page_size = read_u32(input, 12)?;
        let buffer_offset_signed = read_i64(input, 16)?;
        let mapping_size_in = read_u64(input, 24)?;
        let fixed_offset_signed = read_i64(input, 32)?;
        if flags & !NVGPU_AS_MAP_SUPPORTED_FLAGS != 0 {
            return Err(NvDrvError::InvalidFlags);
        }
        if flags & NVGPU_AS_FLAG_CACHEABLE != 0 {
            // Guest/GPU cache coherency is not implemented. Never silently
            // treat a cacheable mapping as equivalent to an uncached one.
            return Err(NvDrvError::NotSupported);
        }
        let buffer_offset = u64::try_from(buffer_offset_signed)
            .map_err(|_| NvDrvError::InvalidAddress)?;
        let fixed_offset = u64::try_from(fixed_offset_signed)
            .map_err(|_| NvDrvError::InvalidAddress)?;
        let (identity, object_size, _object_alignment, object_kind, object_address) =
            nvmap.identity_and_size(memory_handle)?;
        if kind != u32::MAX && kind != u32::from(object_kind) {
            return Err(NvDrvError::InvalidArgument);
        }
        let mapping_size = if mapping_size_in == 0 {
            u64::from(object_size)
        } else {
            mapping_size_in
        };
        let fixed = flags & NVGPU_AS_FLAG_FIXED_OFFSET != 0;
        // Zero means "don't care": for a fixed VA, infer the page size from
        // the containing guest VA region/reservation. For automatic placement
        // retain the conservative small-page default.
        let page_size = if requested_page_size == 0 {
            if fixed {
                self.page_size_for_fixed_range(fixed_offset, mapping_size)
                    .unwrap_or(DEFAULT_SMALL_PAGE_SIZE)
            } else {
                DEFAULT_SMALL_PAGE_SIZE
            }
        } else if requested_page_size == DEFAULT_SMALL_PAGE_SIZE
            || requested_page_size == self.big_page_size
        {
            requested_page_size
        } else {
            return Err(NvDrvError::InvalidSize);
        };
        let guest_backing_address = object_address.checked_add(buffer_offset)
            .ok_or(NvDrvError::InvalidAddress)?;
        if page_size < DEFAULT_SMALL_PAGE_SIZE || !page_size.is_power_of_two()
            || mapping_size == 0
            || guest_backing_address % u64::from(page_size) != 0
            || buffer_offset % u64::from(page_size) != 0
            || mapping_size % u64::from(page_size) != 0
        {
            // The native driver panics on unaligned MAP_BUFFER_EX ranges.
            // Reject cleanly instead of rounding into adjacent guest memory.
            return Err(NvDrvError::InvalidSize);
        }
        let buffer_end = buffer_offset.checked_add(mapping_size).ok_or(NvDrvError::InvalidSize)?;
        if buffer_end > u64::from(object_size) {
            return Err(NvDrvError::InvalidSize);
        }
        let pages = mapping_size.checked_add(u64::from(page_size) - 1)
            .ok_or(NvDrvError::InvalidSize)? / u64::from(page_size);
        let reservation_size = pages.checked_mul(u64::from(page_size))
            .ok_or(NvDrvError::InvalidSize)?;
        if self.mappings.len() >= MAX_NV_GPU_MAPPINGS
            || self.mappings.try_reserve(1).is_err()
        {
            return Err(NvDrvError::AllocationFailure);
        }
        let (gpu_va, owns_reservation) = if fixed {
            if fixed_offset == 0 || fixed_offset % u64::from(page_size) != 0 {
                return Err(NvDrvError::InvalidAddress);
            }
            let covered_by_explicit = self.reservations.iter().any(|reservation| {
                if reservation.page_size != page_size || fixed_offset < reservation.base {
                    return false;
                }
                let reservation_end = reservation.pages
                    .checked_mul(u64::from(reservation.page_size))
                    .and_then(|bytes| reservation.base.checked_add(bytes));
                let requested_end = fixed_offset.checked_add(reservation_size);
                match (reservation_end, requested_end) {
                    (Some(reservation_end), Some(requested_end)) => requested_end <= reservation_end,
                    _ => false,
                }
            });
            if covered_by_explicit {
                (fixed_offset, false)
            } else if memory.gpu_va_reservation_contains(fixed_offset, reservation_size, page_size)? {
                return Err(NvDrvError::Busy);
            } else {
                (memory.reserve_gpu_va_at(fixed_offset, pages, page_size)?, true)
            }
        } else {
            // In Switch's MAP_BUFFER_EX union the final u64 is the requested
            // alignment (not a page-size selector) when FIXED_OFFSET is clear.
            let alignment = if fixed_offset == 0 {
                u64::from(page_size)
            } else {
                fixed_offset
            };
            if alignment < u64::from(page_size)
                || alignment % u64::from(page_size) != 0
                || !alignment.is_power_of_two()
            {
                return Err(NvDrvError::InvalidAddress);
            }
            let va = memory.reserve_gpu_va(pages, page_size, alignment)?;
            (va, true)
        };

        if let Err(error) = memory.map_gpu_buffer(identity, buffer_offset, mapping_size, gpu_va) {
            if owns_reservation {
                let _ = memory.free_gpu_va(gpu_va, pages, page_size);
            }
            return Err(error);
        }
        self.mappings.push(NvGpuMapping {
            gpu_va, pages, page_size, memory_handle,
            owns_reservation, mapped: true,
        });
        if let Err(error) = nvmap.map_count_delta(memory_handle, true) {
            self.mappings.pop();
            let _ = memory.unmap_gpu_buffer(gpu_va);
            if owns_reservation {
                let _ = memory.free_gpu_va(gpu_va, pages, page_size);
            }
            return Err(error);
        }
        let mut output = try_clone_input(input)?;
        write_u32(&mut output, 12, page_size)?;
        write_u64(&mut output, 32, gpu_va as i64 as u64)?;
        Ok(output)
    }

    fn unmap_buffer<M: NvDrvMemoryApi>(
        &mut self,
        input: &[u8],
        nvmap: &mut NvMapDevice,
        memory: &mut M,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 8)?;
        let gpu_va = read_i64(input, 0)
            .and_then(|value| u64::try_from(value).map_err(|_| NvDrvError::InvalidAddress))?;
        let index = self.mappings.iter().position(|mapping| mapping.gpu_va == gpu_va)
            .ok_or(NvDrvError::InvalidAddress)?;
        let mapping = self.mappings[index];
        if mapping.mapped {
            memory.unmap_gpu_buffer(gpu_va)?;
            self.mappings[index].mapped = false;
            nvmap.map_count_delta(mapping.memory_handle, false)?;
        }
        if mapping.owns_reservation {
            if let Err(error) = memory.free_gpu_va(gpu_va, mapping.pages, mapping.page_size) {
                return Err(error);
            }
        }
        self.mappings.remove(index);
        try_clone_input(input)
    }

    fn close<M: NvDrvMemoryApi>(
        &mut self,
        nvmap: &mut NvMapDevice,
        memory: &mut M,
    ) -> Result<(), NvDrvError> {
        // Retire active maps first. A failed unmap/free keeps this fd and all
        // remaining ownership records intact so close can be retried.
        let index = 0;
        while index < self.mappings.len() {
            let mapping = self.mappings[index];
            if mapping.mapped {
                memory.unmap_gpu_buffer(mapping.gpu_va)?;
                self.mappings[index].mapped = false;
                nvmap.map_count_delta(mapping.memory_handle, false)?;
            }
            if mapping.owns_reservation {
                memory.free_gpu_va(mapping.gpu_va, mapping.pages, mapping.page_size)?;
            }
            self.mappings.remove(index);
        }
        let mut reservations: Vec<(u64, u64, u32)> = Vec::new();
        reservations.try_reserve_exact(self.reservations.len())
            .map_err(|_| NvDrvError::AllocationFailure)?;
        reservations.extend(self.reservations.iter().map(|reservation| {
            (reservation.base, reservation.pages, reservation.page_size)
        }));
        if !reservations.is_empty() {
            memory.free_gpu_va_batch(&reservations)?;
        }
        self.reservations.clear();
        let mut regions = Vec::new();
        regions.try_reserve_exact(2).map_err(|_| NvDrvError::AllocationFailure)?;
        if let Some(small) = self.small_region {
            regions.push((small.base, small.page_size, small.pages));
        }
        if let Some(big) = self.big_region {
            regions.push((big.base, big.page_size, big.pages));
        }
        if !regions.is_empty() {
            memory.remove_gpu_va_regions(&regions)?;
        }
        self.initialized = false;
        self.small_region = None;
        self.big_region = None;
        self.channel_fd = None;
        Ok(())
    }

    fn bind_channel(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let fd = read_u32(input, 0)? as i32;
        if fd < 0 { return Err(NvDrvError::InvalidArgument); }
        if let Some(existing) = self.channel_fd {
            if existing != fd { return Err(NvDrvError::Busy); }
        }
        self.channel_fd = Some(fd);
        try_clone_input(input)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NvHostGpuDiagnostics {
    pub timeout: u32,
    pub submit_timeout: u32,
    pub priority: u32,
    pub error_notifier_enabled: bool,
    pub user_data_address: u64,
    pub disabled_event_ids: u64,
    pub channel_enabled: bool,
    pub zcull_gpu_va: u64,
    pub zcull_mode: u32,
    pub timeslice: u32,
    pub gpfifo_capacity: usize,
    pub decoded_submission_count: u64,
    pub last_decode_report: Option<MaxwellCommandProcessorReport>,
}

#[derive(Default)]
struct NvHostGpuDevice {
    nvmap_fd: Option<u32>,
    timeout: u32,
    submit_timeout: u32,
    priority: u32,
    error_notifier_enabled: bool,
    user_data_address: u64,
    disabled_event_ids: u64,
    disabled: bool,
    zcull_gpu_va: u64,
    zcull_mode: u32,
    timeslice: u32,
    gpfifo_capacity: usize,
    last_decode_report: Option<MaxwellCommandProcessorReport>,
    decoded_submission_count: u64,
}

impl NvHostGpuDevice {
    fn zcull_bind(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 16)?;
        let gpu_va = read_u64(input, 0)?;
        let mode = read_u32(input, 8)?;
        // Switch modes: global, no-context-switch, separate buffer, or part
        // of regular buffer. Validate the wire request, but do not report a
        // binding success until a real GM20B ZCull context is implemented.
        if mode > 3 || read_u32(input, 12)? != 0 {
            return Err(NvDrvError::InvalidArgument);
        }
        if mode != 0 && (gpu_va == 0 || gpu_va & 3 != 0) {
            return Err(NvDrvError::InvalidAddress);
        }
        Err(NvDrvError::NotSupported)
    }

    fn set_timeslice(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let _requested_timeslice = read_u32(input, 0)?;
        // Accepting the ioctl without applying Horizon's channel scheduler
        // would falsely report a timeslice change.
        Err(NvDrvError::NotSupported)
    }

    fn set_enabled(&mut self, enabled: bool, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 0)?;
        self.disabled = !enabled;
        Ok(Vec::new())
    }

    fn set_nvmap_fd(&mut self, input: &[u8], nvmap_fd_is_open: bool)
        -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let fd = read_u32(input, 0)?;
        if !nvmap_fd_is_open {
            return Err(NvDrvError::InvalidHandle);
        }
        if let Some(existing) = self.nvmap_fd {
            if existing != fd {
                return Err(NvDrvError::Busy);
            }
        }
        self.nvmap_fd = Some(fd);
        try_clone_input(input)
    }

    fn set_timeout(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let _requested_timeout = read_u32(input, 0)?;
        Err(NvDrvError::NotSupported)
    }

    fn set_submit_timeout(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let _requested_timeout = read_u32(input, 0)?;
        // The submission backend does not yet enforce this timeout.
        Err(NvDrvError::NotSupported)
    }

    fn set_priority(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let priority = read_u32(input, 0)?;
        if !matches!(
            priority,
            NVGPU_CHANNEL_PRIORITY_LOW
                | NVGPU_CHANNEL_PRIORITY_MEDIUM
                | NVGPU_CHANNEL_PRIORITY_HIGH
        ) {
            return Err(NvDrvError::InvalidArgument);
        }
        // There is no guest-channel priority scheduler yet.
        Err(NvDrvError::NotSupported)
    }

    fn set_error_notifier(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 24)?;
        // Switch ignores the offset, size, and reserved fields. The third
        // word is the notifier memory token: non-zero initializes the
        // notifier and zero disables it. The supplied address is not
        // dereferenced by this ioctl.
        let notifier_memory = read_u32(input, 16)?;
        self.error_notifier_enabled = notifier_memory != 0;
        try_clone_input(input)
    }

    fn get_zero_module_value(input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 8)?;
        // Switch documents GET_WAITBASE as always zero and GET_MODMUTEX as a
        // stub that returns zero. Preserve the caller's module identifier.
        let mut output = try_clone_input(input)?;
        write_u32(&mut output, 4, 0)?;
        Ok(output)
    }

    fn get_syncpoint(
        input: &[u8],
        syncpoints: &NvHostSyncpointTable,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 8)?;
        let module_id = read_u32(input, 0)?;
        // The Switch channel ioctl maps module id zero to the graphics
        // channel and returns its current completed syncpoint VALUE, not
        // the syncpoint ID used by fences and /dev/nvhost-ctrl.
        if module_id != 0 {
            return Err(NvDrvError::NotSupported);
        }
        let value = syncpoints.read_min(
            crate::nvhost_syncpoint::DEFAULT_GRAPHICS_CHANNEL_SYNCPOINT_ID,
        ).map_err(|_| NvDrvError::InvalidArgument)?;
        let mut output = try_clone_input(input)?;
        write_u32(&mut output, 4, value)?;
        Ok(output)
    }

    fn alloc_object_context(input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 16)?;
        let class_num = read_u32(input, 0)?;
        let flags = read_u32(input, 4)?;
        const SUPPORTED_OBJECT_CLASSES: [u32; 6] = [
            0x902D, // Fermi 2D
            0xB197, // Maxwell 3D
            0xB1C0, // Maxwell compute
            0xA140, // Kepler inline-to-memory
            0xB0B5, // Maxwell DMA copy
            0xB06F, // Maxwell channel GPFIFO
        ];
        if !SUPPORTED_OBJECT_CLASSES.contains(&class_num) {
            return Err(NvDrvError::NotSupported);
        }
        if flags != 0 {
            return Err(NvDrvError::InvalidFlags);
        }
        // The current Switch-compatible backend binds the class when it
        // decodes the GPFIFO SetObject method. The object-context allocation
        // ioctl is accepted for the common initialization sequence and
        // returns the compatibility object id used by libnx (zero).
        let mut output = try_clone_input(input)?;
        write_u64(&mut output, 8, 0)?;
        Ok(output)
    }

    fn event_id_control(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 8)?;
        let command = read_u32(input, 0)?;
        let event_id = read_u32(input, 4)?;
        if event_id >= 64 {
            return Err(NvDrvError::InvalidArgument);
        }
        let bit = 1u64 << event_id;
        match command {
            0 => self.disabled_event_ids |= bit,
            1 => self.disabled_event_ids &= !bit,
            // CLEAR is executed by GuestIpcRuntime so QueryEvent kernel
            // handles are cleared together with the channel's notification.
            2 => {}
            _ => return Err(NvDrvError::InvalidArgument),
        }
        try_clone_input(input)
    }

    fn event_id_enabled(&self, event_id: u32) -> bool {
        event_id < 64 && (self.disabled_event_ids & (1u64 << event_id)) == 0
    }

    fn set_user_data(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 8)?;
        // The guest address is opaque metadata here. The emulator does not
        // dereference guest notifier storage through this legacy ioctl.
        self.user_data_address = read_u64(input, 0)?;
        try_clone_input(input)
    }

    fn get_user_data(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        let mut output = ioctl_fixed_output(input, 8)?;
        write_u64(&mut output, 0, self.user_data_address)?;
        Ok(output)
    }

    fn get_error_info(input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        // No Tegra channel MMU/PBDMA error has been reported by this CPU
        // submission backend. Return the fixed-size empty NvError record.
        ioctl_fixed_output(input, NVGPU_CHANNEL_ERROR_INFO_SIZE)
    }

    fn get_error_notification(input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        // Switch marks this ioctl in/out, but the record is output-only.
        // Never echo caller bytes into timestamp or error fields.
        if !input.is_empty() {
            require_len(input, NVGPU_CHANNEL_ERROR_NOTIFICATION_SIZE)?;
        }
        let mut output = ioctl_fixed_output(&[], NVGPU_CHANNEL_ERROR_NOTIFICATION_SIZE)?;
        // NvNotification::status == 0xffff denotes no pending notification.
        output[14..16].copy_from_slice(&u16::MAX.to_le_bytes());
        Ok(output)
    }

    fn alloc_gpfifo(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 8)?;
        let entries = read_u32(input, 0)? as usize;
        let flags = read_u32(input, 4)?;
        if self.gpfifo_capacity != 0 {
            return Err(NvDrvError::AlreadyAllocated);
        }
        if entries == 0 || entries > MAX_NVHOST_GPFIFO_ENTRIES {
            return Err(NvDrvError::InvalidSize);
        }
        // VPR/protected GPFIFO requires protected-content support which this
        // CPU decode path does not implement.
        if flags != 0 {
            return Err(NvDrvError::NotSupported);
        }
        self.gpfifo_capacity = entries;
        try_clone_input(input)
    }

    fn alloc_gpfifo_ex2(
        &mut self,
        input: &[u8],
        channel_bound: bool,
        nvmap_fd_is_open: bool,
        syncpoints: &NvHostSyncpointTable,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 32)?;
        if self.gpfifo_capacity != 0 {
            return Err(NvDrvError::AlreadyAllocated);
        }
        if !channel_bound || !nvmap_fd_is_open {
            return Err(NvDrvError::InvalidState);
        }
        let entries = read_u32(input, 0)? as usize;
        let flags = read_u32(input, 4)?;
        let unknown = [read_u32(input, 8)?, read_u32(input, 20)?, read_u32(input, 24)?, read_u32(input, 28)?];
        if entries == 0 || entries > MAX_NVHOST_GPFIFO_ENTRIES {
            return Err(NvDrvError::InvalidSize);
        }
        // Switch/libnx creates an unprotected GPFIFO with flags=1 and zeroed
        // reserved words. Protected-memory queues are not supported here.
        if flags != 1 || unknown.iter().any(|value| *value != 0) {
            return Err(NvDrvError::NotSupported);
        }
        let fence_value = syncpoints.read_min(
            crate::nvhost_syncpoint::DEFAULT_GRAPHICS_CHANNEL_SYNCPOINT_ID,
        ).map_err(|_| NvDrvError::InvalidState)?;
        let mut output = try_clone_input(input)?;
        write_u32(&mut output, 12,
            crate::nvhost_syncpoint::DEFAULT_GRAPHICS_CHANNEL_SYNCPOINT_ID)?;
        write_u32(&mut output, 16, fence_value)?;
        self.gpfifo_capacity = entries;
        Ok(output)
    }

    fn submit_gpfifo2<M: NvDrvMemoryApi>(
        &mut self,
        input: &[u8],
        inline_entries: &[u8],
        channel_is_bound: bool,
        memory: &mut M,
        syncpoints: &mut NvHostSyncpointTable,
        pending_submissions: &mut Vec<u64>,
    ) -> Result<NvDrvReply, NvDrvError> {
        require_len(input, 24)?;
        if self.disabled || !channel_is_bound
            || self.nvmap_fd.is_none() || self.gpfifo_capacity == 0
        {
            return Err(NvDrvError::InvalidState);
        }
        let count = read_u32(input, 8)? as usize;
        let flags = read_u32(input, 12)?;
        let requested_fence_id = read_u32(input, 16)?;
        let requested_fence_value = read_u32(input, 20)?;
        if count == 0 || count > self.gpfifo_capacity || count > MAX_NVHOST_GPFIFO_ENTRIES {
            return Err(NvDrvError::InvalidSize);
        }
        // Reject HW_FORMAT / SYNC_FENCE and unknown flags fail-closed.
        if flags & !NVGPU_SUBMIT_GPFIFO_SUPPORTED_FLAGS != 0 {
            return Err(NvDrvError::NotSupported);
        }
        if flags & NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_WAIT != 0 {
            let reached = syncpoints
                .is_reached(NvHostFence {
                    id: requested_fence_id,
                    value: requested_fence_value,
                })
                .map_err(|_| NvDrvError::InvalidArgument)?;
            if !reached {
                return Err(NvDrvError::Busy);
            }
        }
        let wants_fence_get = flags & NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET != 0;
        if wants_fence_get {
            NvHostSyncpointTable::validate_id(requested_fence_id)
                .map_err(|_| NvDrvError::InvalidArgument)?;
        }
        let expected_inline = count.checked_mul(8).ok_or(NvDrvError::InvalidSize)?;
        if inline_entries.len() != expected_inline {
            return Err(NvDrvError::InvalidInputLength);
        }

        let mut parsed = Vec::new();
        parsed.try_reserve_exact(count).map_err(|_| NvDrvError::AllocationFailure)?;
        let mut total_words = 0usize;
        let mut largest_entry_words = 0usize;
        for index in 0..count {
            let offset = index.checked_mul(8).ok_or(NvDrvError::InvalidInputLength)?;
            let entry0 = read_u32(inline_entries, offset)?;
            let entry1 = read_u32(inline_entries, offset + 4)?;
            let gpu_va = (u64::from(entry1 & 0xff) << 32) | u64::from(entry0);
            let pushbuffer = (entry1 & NVGPU_GPFIFO_ENTRY_PUSHBUFFER) != 0;
            let words = ((entry1 >> NVGPU_GPFIFO_ENTRY_SIZE_SHIFT)
                & NVGPU_GPFIFO_ENTRY_SIZE_MASK) as usize;
            if !pushbuffer || gpu_va == 0 || gpu_va & 3 != 0 || words == 0 {
                return Err(NvDrvError::InvalidArgument);
            }
            total_words = total_words.checked_add(words).ok_or(NvDrvError::InvalidSize)?;
            if total_words > MAX_NVHOST_SUBMISSION_WORDS {
                return Err(NvDrvError::InvalidSize);
            }
            largest_entry_words = largest_entry_words.max(words);
            parsed.push((gpu_va, words));
        }

        // Two bounded staging buffers are used: one reusable byte window for
        // the largest entry and one aggregate u32 vector for the full submit.
        // At the 4 MiB word-stream ceiling this transiently peaks at <=8 MiB.
        let largest_bytes = largest_entry_words.checked_mul(4).ok_or(NvDrvError::InvalidSize)?;
        let mut byte_scratch = Vec::new();
        byte_scratch.try_reserve_exact(largest_bytes)
            .map_err(|_| NvDrvError::AllocationFailure)?;
        byte_scratch.resize(largest_bytes, 0);

        let mut words = Vec::new();
        words.try_reserve_exact(total_words).map_err(|_| NvDrvError::AllocationFailure)?;
        let mut ranges = Vec::new();
        ranges.try_reserve_exact(count).map_err(|_| NvDrvError::AllocationFailure)?;

        for (gpu_va, word_count) in parsed {
            let byte_count = word_count.checked_mul(4).ok_or(NvDrvError::InvalidSize)?;
            let window = &mut byte_scratch[..byte_count];
            memory.read_guest_gpu_memory(gpu_va, window)?;
            let start = words.len();
            for chunk in window.chunks_exact(4) {
                words.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
            ranges.push((start, word_count));
        }

        let mut segments = Vec::new();
        segments.try_reserve_exact(ranges.len()).map_err(|_| NvDrvError::AllocationFailure)?;
        for (start, length) in ranges {
            let end = start.checked_add(length).ok_or(NvDrvError::InvalidSize)?;
            segments.push(words.get(start..end).ok_or(NvDrvError::InvalidSize)?);
        }

        if pending_submissions.len() >= crate::nvhost_syncpoint::MAX_PENDING_SYNCPOINT_FENCES
            || pending_submissions.try_reserve(1).is_err()
        {
            return Err(NvDrvError::AllocationFailure);
        }
        if wants_fence_get && !syncpoints.can_reserve_increment() {
            return Err(NvDrvError::AllocationFailure);
        }
        if !syncpoints.can_allocate_submission_id() {
            return Err(NvDrvError::CounterExhausted);
        }
        let next_submission_count = self.decoded_submission_count
            .checked_add(1).ok_or(NvDrvError::CounterExhausted)?;
        let report = memory.process_maxwell_pushbuffer_segments(&segments)?;
        let mut output = try_clone_input(input)?;
        let submission_id = syncpoints
            .allocate_submission_id()
            .map_err(|_| NvDrvError::CounterExhausted)?;

        // Capture all currently mapped guest PFNs before publishing the
        // submission. The renderer may later unmap or release a resource,
        // but its pages remain owned until the matching Vulkan fence retires.
        memory.retain_gpu_submission(submission_id)?;
        if wants_fence_get {
            // Only `max_value` advances here. `min_value` stays at the last
            // real GPU-completed threshold until `complete_gpu_submission`
            // runs after the Vulkan backend finishes this submission.
            let fence = match syncpoints.reserve_increment(requested_fence_id, submission_id) {
                Ok(fence) => fence,
                Err(error) => {
                    // Roll back the GuestMemory slot/PFN pins before returning
                    // the syncpoint reservation error. If rollback fails, keep
                    // the caller on an explicit error path instead of hiding it.
                    memory.release_gpu_submission(submission_id)?;
                    return Err(match error {
                        NvHostSyncpointError::InvalidSyncpointId => NvDrvError::InvalidArgument,
                        NvHostSyncpointError::LimitExceeded => NvDrvError::AllocationFailure,
                        NvHostSyncpointError::Busy => NvDrvError::Busy,
                        NvHostSyncpointError::Timeout => NvDrvError::Timeout,
                        NvHostSyncpointError::SubmissionNotFound => NvDrvError::InvalidState,
                        NvHostSyncpointError::AllocationFailure => NvDrvError::AllocationFailure,
                    });
                }
            };
            write_u32(&mut output, 16, fence.id)?;
            write_u32(&mut output, 20, fence.value)?;
        }
        pending_submissions.push(submission_id);
        self.last_decode_report = Some(report);
        self.decoded_submission_count = next_submission_count;

        Ok(NvDrvReply::success(output))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct NvHostUserEventWait {
    syncpoint_id: u32,
    threshold: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct NvHostUserEvent {
    registered: bool,
    signaled: bool,
    wait: Option<NvHostUserEventWait>,
}

struct NvHostCtrlDevice {
    user_events: [NvHostUserEvent; MAX_NVHOST_USER_EVENTS],
    last_wait_timed_out: bool,
}

impl Default for NvHostCtrlDevice {
    fn default() -> Self {
        Self {
            user_events: [NvHostUserEvent::default(); MAX_NVHOST_USER_EVENTS],
            last_wait_timed_out: false,
        }
    }
}

impl NvHostCtrlDevice {
    fn register_event(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let event_id = read_u32(input, 0)?;
        let event = self.user_events.get_mut(event_id as usize)
            .ok_or(NvDrvError::InvalidArgument)?;
        if event.registered {
            return Err(NvDrvError::Busy);
        }
        *event = NvHostUserEvent {
            registered: true,
            signaled: false,
            wait: None,
        };
        try_clone_input(input)
    }

    fn unregister_event(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let event_id = read_u32(input, 0)?;
        let event = self.user_events.get_mut(event_id as usize)
            .ok_or(NvDrvError::InvalidArgument)?;
        if !event.registered {
            return Err(NvDrvError::InvalidHandle);
        }
        *event = NvHostUserEvent::default();
        try_clone_input(input)
    }

    fn signal_event(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let event_id = read_u32(input, 0)?;
        let event = self.user_events.get_mut(event_id as usize)
            .ok_or(NvDrvError::InvalidArgument)?;
        if !event.registered {
            return Err(NvDrvError::InvalidHandle);
        }
        event.signaled = true;
        event.wait = None;
        try_clone_input(input)
    }

    /// Legacy synchronous EVENT_WAIT. If the fence is already reached it
    /// returns immediately. Otherwise it arms a kernel event slot and returns
    /// NvResultCode::Timeout together with the allocated event id. The caller
    /// can QueryEvent and wait on that handle; this preserves the kernel's
    /// timeout hand-off without blocking the emulator's IPC executor thread.
    fn wait_event(
        &mut self,
        input: &[u8],
        syncpoints: &NvHostSyncpointTable,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 16)?;
        let syncpoint_id = read_u32(input, 0)?;
        let threshold = read_u32(input, 4)?;
        let timeout_us = read_u32(input, 8)? as i32;
        let requested_event_id = read_u32(input, 12)?;
        if requested_event_id as usize >= MAX_NVHOST_USER_EVENTS {
            return Err(NvDrvError::InvalidArgument);
        }
        if requested_event_id != 0
            && !self.user_events[requested_event_id as usize].registered
        {
            return Err(NvDrvError::InvalidHandle);
        }
        NvHostSyncpointTable::validate_id(syncpoint_id)
            .map_err(|_| NvDrvError::InvalidArgument)?;

        let reached = syncpoints.is_reached(NvHostFence {
            id: syncpoint_id,
            value: threshold,
        }).map_err(|_| NvDrvError::InvalidArgument)?;
        let mut output = try_clone_input(input)?;
        self.last_wait_timed_out = !reached;
        if reached {
            if requested_event_id != 0 {
                if let Some(event) = self.user_events.get_mut(requested_event_id as usize) {
                    if event.registered {
                        event.signaled = true;
                        event.wait = None;
                    }
                }
            }
            return Ok(output);
        }
        // A zero timeout is a pure poll. Do not reserve a user-event slot:
        // libnx does not QueryEvent on this path, so such a slot would leak.
        if timeout_us == 0 {
            return Ok(output);
        }

        // EventWait uses zero as the allocate-an-event hint. If slot zero is
        // already occupied by another registered client event, select a free
        // slot rather than overwriting its registration.
        let event_id = if requested_event_id == 0 {
            self.user_events.iter().position(|event| !event.registered)
                .ok_or(NvDrvError::AllocationFailure)? as u32
        } else {
            let event = self.user_events.get(requested_event_id as usize)
                .ok_or(NvDrvError::InvalidArgument)?;
            if !event.registered {
                return Err(NvDrvError::InvalidHandle);
            }
            requested_event_id
        };
        let event = self.user_events.get_mut(event_id as usize)
            .ok_or(NvDrvError::InvalidArgument)?;
        *event = NvHostUserEvent {
            registered: true,
            signaled: false,
            wait: Some(NvHostUserEventWait {
                syncpoint_id,
                threshold,
            }),
        };
        write_u32(&mut output, 12, event_id)?;
        self.refresh_events(syncpoints);
        Ok(output)
    }

    fn wait_event_async(
        &mut self,
        input: &[u8],
        syncpoints: &NvHostSyncpointTable,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 16)?;
        let syncpoint_id = read_u32(input, 0)?;
        let threshold = read_u32(input, 4)?;
        let _timeout = read_u32(input, 8)? as i32;
        let event_id = read_u32(input, 12)?;
        let event = self.user_events.get_mut(event_id as usize)
            .ok_or(NvDrvError::InvalidArgument)?;
        if !event.registered {
            return Err(NvDrvError::InvalidHandle);
        }
        NvHostSyncpointTable::validate_id(syncpoint_id)
            .map_err(|_| NvDrvError::InvalidArgument)?;
        let reached = syncpoints.is_reached(NvHostFence {
            id: syncpoint_id,
            value: threshold,
        }).map_err(|_| NvDrvError::InvalidArgument)?;
        event.signaled = reached;
        event.wait = (!reached).then_some(NvHostUserEventWait {
            syncpoint_id,
            threshold,
        });
        self.refresh_events(syncpoints);
        try_clone_input(input)
    }

    fn refresh_events(&mut self, syncpoints: &NvHostSyncpointTable) {
        for event in &mut self.user_events {
            let Some(wait) = event.wait else { continue; };
            if syncpoints.is_reached(NvHostFence {
                id: wait.syncpoint_id,
                value: wait.threshold,
            }) == Ok(true) {
                event.signaled = true;
                event.wait = None;
            }
        }
    }

    fn kill_events(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 8)?;
        let mask = read_u64(input, 0)?;
        for (event_id, event) in self.user_events.iter_mut().enumerate() {
            if (mask & (1u64 << event_id)) != 0 {
                *event = NvHostUserEvent::default();
            }
        }
        try_clone_input(input)
    }

    fn max_event_fifo_channel(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        let mut output = try_clone_input(input)?;
        // The Switch application event FIFO is disabled in this backend.
        write_u32(&mut output, 0, 0)?;
        Ok(output)
    }

    fn last_wait_timed_out(&self) -> bool {
        self.last_wait_timed_out
    }

    fn user_event_state(&self, event_id: u32) -> Option<bool> {
        self.user_events.get(event_id as usize)
            .filter(|event| event.registered)
            .map(|event| event.signaled)
    }
}

enum NvDrvOpenFile {
    NvMap { fd: u32 },
    NvHostAsGpu { fd: u32, device: NvHostAsGpuDevice },
    NvHostGpu { fd: u32, device: NvHostGpuDevice },
    NvHostCtrl { fd: u32, device: NvHostCtrlDevice },
    NvHostCtrlGpu { fd: u32 },
}

impl NvDrvOpenFile {
    fn fd(&self) -> u32 {
        match self {
            Self::NvMap { fd }
            | Self::NvHostAsGpu { fd, .. }
            | Self::NvHostGpu { fd, .. }
            | Self::NvHostCtrl { fd, .. }
            | Self::NvHostCtrlGpu { fd } => *fd,
        }
    }
}

/// Validated process/transfer-memory capability retained by the NvDrv service
/// after INvDrvServices::Initialize. It is metadata-only until a supported
/// driver path explicitly consumes the transfer-memory range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NvDrvInitialization {
    pub process_id: u64,
    pub transfer_memory: GuestTransferMemoryInfo,
    pub requested_size: u32,
}

pub struct NvDrvManager {
    nvmap: NvMapDevice,
    files: Vec<NvDrvOpenFile>,
    next_fd: u32,
    initialization: Option<NvDrvInitialization>,
    aruid: Option<u64>,
    graphics_firmware_memory_margin_enabled: bool,
    syncpoints: NvHostSyncpointTable,
    pending_submissions: Vec<u64>,
    module_mutex_owners: [Option<u32>; MAX_NVHOST_MODULE_MUTEXES],
}

impl Default for NvDrvManager {
    fn default() -> Self {
        Self {
            nvmap: NvMapDevice::default(),
            files: Vec::new(),
            next_fd: 1,
            initialization: None,
            aruid: None,
            graphics_firmware_memory_margin_enabled: false,
            syncpoints: NvHostSyncpointTable::new(),
            pending_submissions: Vec::new(),
            module_mutex_owners: [None; MAX_NVHOST_MODULE_MUTEXES],
        }
    }
}

impl NvDrvManager {
    pub fn new() -> Self { Self::default() }

    /// Bind this per-process NvDrv service to the exact live process and
    /// transfer-memory object supplied through the HIPC copy-handle list.
    /// Repeating the same initialization is safe; conflicting reinitialization
    /// is rejected rather than retargeting an already active service.
    pub fn initialize(
        &mut self,
        process_id: u64,
        transfer_memory: GuestTransferMemoryInfo,
        requested_size: u32,
    ) -> Result<(), NvDrvError> {
        if process_id == 0
            || transfer_memory.object_id == 0
            || transfer_memory.address == 0
            || transfer_memory.size == 0
            || transfer_memory.address % DEFAULT_SMALL_PAGE_SIZE as u64 != 0
            || transfer_memory.size % DEFAULT_SMALL_PAGE_SIZE as u64 != 0
            || transfer_memory.permission & !0x3 != 0
            || transfer_memory.permission == 0x2
            || requested_size == 0
            || requested_size as u64 > transfer_memory.size
            || requested_size % DEFAULT_SMALL_PAGE_SIZE != 0
        {
            return Err(NvDrvError::InvalidSize);
        }
        if let Some(existing) = self.initialization {
            let candidate = NvDrvInitialization {
                process_id, transfer_memory, requested_size,
            };
            return if existing == candidate { Ok(()) } else { Err(NvDrvError::Busy) };
        }
        self.initialization = Some(NvDrvInitialization {
            process_id, transfer_memory, requested_size,
        });
        Ok(())
    }

    pub fn initialization(&self) -> Option<NvDrvInitialization> {
        self.initialization
    }

    /// Return the device class for a live descriptor without exposing its
    /// mutable per-device state.
    pub fn nvhost_gpu_event_id_enabled(&self, fd: u32, event_id: u32) -> Option<bool> {
        self.files.iter().find_map(|file| match file {
            NvDrvOpenFile::NvHostGpu { fd: existing, device } if *existing == fd =>
                Some(device.event_id_enabled(event_id)),
            _ => None,
        })
    }

    pub fn nvhost_gpu_error_notifier_enabled(&self, fd: u32) -> Option<bool> {
        self.files.iter().find_map(|file| match file {
            NvDrvOpenFile::NvHostGpu { fd: existing, device } if *existing == fd =>
                Some(device.error_notifier_enabled),
            _ => None,
        })
    }

    pub fn ctrl_user_event_state(&self, fd: u32, event_id: u32) -> Option<bool> {
        self.files.iter().find_map(|file| match file {
            NvDrvOpenFile::NvHostCtrl { fd: existing, device } if *existing == fd =>
                device.user_event_state(event_id),
            _ => None,
        })
    }

    #[cfg(test)]
    pub(crate) fn reserve_syncpoint_increment_for_test(
        &mut self,
        id: u32,
        submission_id: u64,
    ) -> Result<NvHostFence, NvHostSyncpointError> {
        self.syncpoints.reserve_increment(id, submission_id)
    }

    fn refresh_ctrl_user_events(&mut self) {
        let syncpoints = &self.syncpoints;
        for file in &mut self.files {
            if let NvDrvOpenFile::NvHostCtrl { device, .. } = file {
                device.refresh_events(syncpoints);
            }
        }
    }

    pub fn device_for_fd(&self, fd: u32) -> Option<NvDrvDevice> {
        self.files.iter().find_map(|file| {
            (file.fd() == fd).then_some(match file {
                NvDrvOpenFile::NvMap { .. } => NvDrvDevice::NvMap,
                NvDrvOpenFile::NvHostAsGpu { .. } => NvDrvDevice::NvHostAsGpu,
                NvDrvOpenFile::NvHostGpu { .. } => NvDrvDevice::NvHostGpu,
                NvDrvOpenFile::NvHostCtrl { .. } => NvDrvDevice::NvHostCtrl,
                NvDrvOpenFile::NvHostCtrlGpu { .. } => NvDrvDevice::NvHostCtrlGpu,
            })
        })
    }

    pub fn set_aruid(&mut self, aruid: u64) -> Result<(), NvDrvError> {
        if self.initialization.is_none() {
            return Err(NvDrvError::NotInitialized);
        }
        if aruid == 0 {
            return Err(NvDrvError::InvalidArgument);
        }
        if self.aruid.is_some_and(|current| current != aruid) {
            return Err(NvDrvError::Busy);
        }
        self.aruid = Some(aruid);
        Ok(())
    }

    pub fn aruid(&self) -> Option<u64> {
        self.aruid
    }

    /// Final service initialization flag. The caller has already selected
    /// the application service profile; only bit zero is defined by Horizon.
    pub fn finish_initialize(&mut self, configuration: u64) {
        self.graphics_firmware_memory_margin_enabled = configuration & 1 != 0;
    }

    pub fn graphics_firmware_memory_margin_enabled(&self) -> bool {
        self.graphics_firmware_memory_margin_enabled
    }

    /// NvDrvStatus is 0x10 bytes. The backend currently has no shared-memory
    /// budget counters, so each documented counter is reported as zero.
    pub fn status(&self) -> [u8; 0x10] {
        [0; 0x10]
    }

    pub fn open(&mut self, device: NvDrvDevice) -> Result<u32, NvDrvError> {
        if self.files.len() >= MAX_NVDRV_OPEN_FILES {
            return Err(NvDrvError::AllocationFailure);
        }
        if device == NvDrvDevice::NvHostAsGpu
            && self.files.iter().any(|file| matches!(file, NvDrvOpenFile::NvHostAsGpu { .. }))
        {

            // GuestGpuMemoryMap currently exposes one process GPU address-space
            // owner. Reject a second /dev/nvhost-as-gpu FD until mappings are
            // partitioned by AS identity instead of silently aliasing them.
            return Err(NvDrvError::Busy);
        }
        self.files.try_reserve(1).map_err(|_| NvDrvError::AllocationFailure)?;
        if device == NvDrvDevice::NvHostGpu
            && self.files.iter().any(|file| matches!(file, NvDrvOpenFile::NvHostGpu { .. }))
        {
            return Err(NvDrvError::Busy);
        }
        if self.next_fd == 0 || self.next_fd == u32::MAX {
            return Err(NvDrvError::CounterExhausted);
        }
        let fd = self.next_fd;
        self.next_fd += 1;
        self.files.push(match device {
            NvDrvDevice::NvMap => NvDrvOpenFile::NvMap { fd },
            NvDrvDevice::NvHostAsGpu => NvDrvOpenFile::NvHostAsGpu {
                fd, device: NvHostAsGpuDevice::default(),
            },
            NvDrvDevice::NvHostGpu => NvDrvOpenFile::NvHostGpu {
                fd, device: NvHostGpuDevice::default(),
            },
            NvDrvDevice::NvHostCtrl => NvDrvOpenFile::NvHostCtrl {
                fd, device: NvHostCtrlDevice::default(),
            },
            NvDrvDevice::NvHostCtrlGpu => NvDrvOpenFile::NvHostCtrlGpu { fd },
        });
        Ok(fd)
    }

    pub fn ioctl<M: NvDrvMemoryApi>(
        &mut self,
        fd: u32,
        raw_command: u32,
        input: &[u8],
        memory: &mut M,
    ) -> NvDrvReply {
        // The legacy Switch SubmitGpfifo ioctl embeds a variable number of
        // 8-byte entries after the same 24-byte header used by SubmitGpfifo2.
        // Route it through that single checked decoder/fence path, then return
        // the original entry array with only the in/out fence fields updated.
        let submit_retry_command = raw_command & 0xC000_FFFF;
        if submit_retry_command == (NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO & 0xC000_FFFF)
            || submit_retry_command == (NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO_RETRY & 0xC000_FFFF)
        {
            let encoded_size = ((raw_command >> 16) & 0x3FFF) as usize;
            if encoded_size != input.len() || encoded_size < 24
                || encoded_size > 24 + MAX_NVHOST_GPFIFO_INLINE_BYTES
                || (encoded_size - 24) % 8 != 0
            {
                return NvDrvReply::failure(NvResultCode::BadValue);
            }
            let Some(count) = read_u32(input, 8).ok().map(|value| value as usize) else {
                return NvDrvReply::failure(NvResultCode::BadValue);
            };
            let Some(entries_size) = count.checked_mul(8) else {
                return NvDrvReply::failure(NvResultCode::InvalidSize);
            };
            if count == 0 || count > MAX_NVHOST_GPFIFO_ENTRIES
                || entries_size != encoded_size - 24
            {
                return NvDrvReply::failure(NvResultCode::InvalidSize);
            }
            let mut reply = self.ioctl2(
                fd,
                NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2,
                &input[..24],
                &input[24..],
                memory,
            );
            if reply.result == NvResultCode::Success {
                if reply.output.len() != 24 {
                    return NvDrvReply::failure(NvResultCode::InvalidSize);
                }
                let mut output = match try_clone_input(input) {
                    Ok(output) => output,
                    Err(error) => return NvDrvReply::failure(error.result()),
                };
                output[16..24].copy_from_slice(&reply.output[16..24]);
                reply.output = output;
            }
            return reply;
        }

        let Some(index) = self.files.iter().position(|file| file.fd() == fd) else {
            return NvDrvReply::failure(NvResultCode::InvalidState);
        };
        if raw_command == NVGPU_AS_IOCTL_BIND_CHANNEL {
            if input.len() != 4 {
                return NvDrvReply::failure(NvResultCode::BadValue);
            }
            let channel_fd = match read_u32(input, 0) {
                Ok(value) => value,
                Err(error) => return NvDrvReply::failure(error.result()),
            };
            let channel_ready = self.files.iter().any(|file| matches!(file,
                NvDrvOpenFile::NvHostGpu { fd: existing, device }
                    if *existing == channel_fd && device.nvmap_fd.is_some()
            ));
            if !channel_ready {
                return NvDrvReply::failure(NvResultCode::InvalidState);
            }
        }
        let nvmap_fd_for_channel = match &self.files[index] {
            NvDrvOpenFile::NvHostGpu { .. }
                if raw_command == NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD && input.len() == 4 =>
                    read_u32(input, 0).ok(),
            NvDrvOpenFile::NvHostGpu { device, .. } => device.nvmap_fd,
            _ => None,
        };
        let nvmap_fd_is_open = nvmap_fd_for_channel.map(|nvmap_fd| {
            self.files.iter().any(|file| matches!(file,
                NvDrvOpenFile::NvMap { fd: existing } if *existing == nvmap_fd
            ))
        }).unwrap_or(false);
        let channel_bound = self.files.iter().any(|file| matches!(file,
            NvDrvOpenFile::NvHostAsGpu { device: as_device, .. }
                if as_device.initialized && as_device.channel_fd == Some(fd as i32)
        ));
        if matches!(&self.files[index], NvDrvOpenFile::NvHostCtrl { .. })
            && raw_command == NVHOST_IOCTL_CTRL_MODULE_MUTEX
        {
            return match self.ioctl_nvhost_ctrl_module_mutex(fd, input) {
                Ok(()) => match try_clone_input(input) {
                    Ok(output) => NvDrvReply::success(output),
                    Err(error) => NvDrvReply::failure(error.result()),
                },
                Err(error) => NvDrvReply::failure(error.result()),
            };
        }
        if matches!(&self.files[index], NvDrvOpenFile::NvHostCtrl { .. })
            && raw_command == NVHOST_IOCTL_CTRL_MODULE_REGRDWR
        {
            // Switch documents this legacy 32-bit-pointer ioctl as non-working.
            return NvDrvReply::failure(NvResultCode::NotSupported);
        }
        let (nvmap, files, syncpoints) = (&mut self.nvmap, &mut self.files, &mut self.syncpoints);
        let result = match &mut files[index] {
            NvDrvOpenFile::NvMap { .. } =>
                Self::ioctl_nvmap(nvmap, raw_command, input, memory),
            NvDrvOpenFile::NvHostAsGpu { device, .. } =>
                Self::ioctl_nvhost_as_gpu(nvmap, device, raw_command, input, memory),
            NvDrvOpenFile::NvHostGpu { device, .. } =>
                Self::ioctl_nvhost_gpu(
                    device, raw_command, input, nvmap_fd_is_open, channel_bound, syncpoints,
                ),
            NvDrvOpenFile::NvHostCtrl { device, .. } =>
                Self::ioctl_nvhost_ctrl(device, syncpoints, raw_command, input),
            NvDrvOpenFile::NvHostCtrlGpu { .. } =>
                Self::ioctl_nvhost_ctrl_gpu(raw_command, input),
        };
        match result {
            Ok(output) => {
                let wait_timed_out = raw_command == NVHOST_IOCTL_CTRL_EVENT_WAIT
                    && matches!(
                        &files[index],
                        NvDrvOpenFile::NvHostCtrl { device, .. }
                            if device.last_wait_timed_out()
                    );
                NvDrvReply {
                    result: if wait_timed_out {
                        NvResultCode::Timeout
                    } else {
                        NvResultCode::Success
                    },
                    output,
                }
            }
            Err(error) => NvDrvReply::failure(error.result()),
        }
    }

    fn ioctl_nvhost_ctrl_module_mutex(
        &mut self,
        fd: u32,
        input: &[u8],
    ) -> Result<(), NvDrvError> {
        require_len(input, 8)?;
        let id = read_u32(input, 0)? as usize;
        let lock = read_u32(input, 4)?;
        let owner = self.module_mutex_owners.get_mut(id)
            .ok_or(NvDrvError::InvalidArgument)?;
        match lock {
            0 => {
                // Linux NvHost tracks lock ownership per control client;
                // releasing an id not held by this client is a no-op.
                if *owner == Some(fd) {
                    *owner = None;
                }
            }
            1 => match *owner {
                None => *owner = Some(fd),
                Some(existing) if existing == fd => {}
                Some(_) => return Err(NvDrvError::Busy),
            },
            _ => return Err(NvDrvError::InvalidArgument),
        }
        Ok(())
    }

    pub fn close<M: NvDrvMemoryApi>(&mut self, fd: u32, memory: &mut M)
        -> Result<(), NvDrvError> {
        let index = self.files.iter().position(|file| file.fd() == fd)
            .ok_or(NvDrvError::InvalidHandle)?;
        if self.files.iter().any(|file| matches!(file,
            NvDrvOpenFile::NvHostAsGpu { device, .. } if device.channel_fd == Some(fd as i32)
        )) || self.files.iter().any(|file| matches!(file,
            NvDrvOpenFile::NvHostGpu { device, .. } if device.nvmap_fd == Some(fd)
        )) {
            return Err(NvDrvError::Busy);
        }
        let (nvmap, files) = (&mut self.nvmap, &mut self.files);
        match &mut files[index] {
            // NvMap is a shared device object table; closing one FD does
            // not destroy allocations or mappings owned through other FDs.
            NvDrvOpenFile::NvMap { .. }
            | NvDrvOpenFile::NvHostCtrl { .. }
            | NvDrvOpenFile::NvHostCtrlGpu { .. } => {}
            NvDrvOpenFile::NvHostAsGpu { device, .. } => {
                device.close(nvmap, memory)?;
            }
            NvDrvOpenFile::NvHostGpu { .. } => {}
        }
        files.remove(index);
        for owner in &mut self.module_mutex_owners {
            if *owner == Some(fd) {
                *owner = None;
            }
        }
        Ok(())
    }

    /// Release every file and retained NvMap reference before the owning
    /// process address space is destroyed.
    ///
    /// Dependency order matters: nvhost-as-gpu owns the channel binding, so it
    /// closes before nvhost-gpu; the channel closes before NvMap allocations.
    /// Retire NvMap references before closing their FDs so a failed unregister
    /// leaves both the object and its device descriptors tracked for retry.
    /// On failure, every resource not yet retired remains owned by the manager.
    pub fn close_all<M: NvDrvMemoryApi>(
        &mut self,
        memory: &mut M,
    ) -> Result<(), NvDrvError> {
        loop {
            let fd = self.files.iter().find_map(|file| match file {
                NvDrvOpenFile::NvHostAsGpu { fd, .. } => Some(*fd),
                _ => None,
            });
            let Some(fd) = fd else { break; };
            self.close(fd, memory)?;
        }

        loop {
            let fd = self.files.iter().find_map(|file| match file {
                NvDrvOpenFile::NvHostGpu { fd, .. } => Some(*fd),
                _ => None,
            });
            let Some(fd) = fd else { break; };
            self.close(fd, memory)?;
        }

        while let Some(object) = self.nvmap.objects.first().copied() {
            if object.ref_count == 0 {
                return Err(NvDrvError::InvalidState);
            }
            if object.mapping_count != 0 {
                return Err(NvDrvError::Busy);
            }
            let mut input = [0u8; 24];
            input[..4].copy_from_slice(&object.handle.to_le_bytes());
            for _ in 0..object.ref_count {
                self.nvmap.free(&input, memory)?;
            }
        }

        // Only NvMap descriptors remain. Their allocations have all been
        // reclaimed successfully, so descriptor close cannot strand backing
        // memory if a later cleanup stage fails.
        while let Some(fd) = self.files.first().map(NvDrvOpenFile::fd) {
            self.close(fd, memory)?;
        }

        debug_assert!(self.files.is_empty());
        debug_assert!(self.nvmap.objects.is_empty());
        self.pending_submissions.clear();
        self.syncpoints.clear();
        self.initialization = None;
        self.aruid = None;
        self.graphics_firmware_memory_margin_enabled = false;
        Ok(())
    }

    fn ioctl_nvmap<M: NvDrvMemoryApi>(
        nvmap: &mut NvMapDevice,
        command: u32,
        input: &[u8],
        memory: &mut M,
    ) -> Result<Vec<u8>, NvDrvError> {
        match command {
            NVMAP_IOC_CREATE => {
                require_len(input, 8)?;
                let handle = nvmap.create(read_u32(input, 0)?)?;
                let mut output = try_clone_input(input)?;
                write_u32(&mut output, 4, handle)?;
                Ok(output)
            }
            NVMAP_IOC_FROM_ID => {
                require_len(input, 8)?;
                let id = read_u32(input, 0)?;
                let index = nvmap.object_index_by_id(id)?;
                // Duplicate handles require a live NvMap allocation so
                // per-handle memory accounting has a backing object.
                if nvmap.objects[index].identity.is_none() {
                    return Err(NvDrvError::InvalidHandle);
                }
                nvmap.objects[index].ref_count = nvmap.objects[index].ref_count
                    .checked_add(1).ok_or(NvDrvError::CounterExhausted)?;
                let mut output = try_clone_input(input)?;
                write_u32(&mut output, 4, nvmap.objects[index].handle)?;
                Ok(output)
            }
            NVMAP_IOC_ALLOC => nvmap.alloc(input, memory),
            NVMAP_IOC_FREE => nvmap.free(input, memory),
            NVMAP_IOC_PARAM => nvmap.param(input),
            NVMAP_IOC_GET_ID => {
                require_len(input, 8)?;
                let handle = read_u32(input, 4)?;
                let index = nvmap.object_index_by_handle(handle)?;
                // GET_ID is valid for a newly-created object too; FROM_ID and
                // PARAM still require an allocated NvMap object.
                let mut output = try_clone_input(input)?;
                write_u32(&mut output, 0, nvmap.objects[index].id)?;
                Ok(output)
            }
            _ => Err(NvDrvError::Unsupported),
        }
    }

    fn ioctl_nvhost_gpu(
        device: &mut NvHostGpuDevice,
        command: u32,
        input: &[u8],
        nvmap_fd_is_open: bool,
        channel_bound: bool,
        syncpoints: &NvHostSyncpointTable,
    ) -> Result<Vec<u8>, NvDrvError> {
        match command {
            NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD =>
                device.set_nvmap_fd(input, nvmap_fd_is_open),
            NVGPU_IOCTL_CHANNEL_ENABLE => device.set_enabled(true, input),
            NVGPU_IOCTL_CHANNEL_DISABLE => device.set_enabled(false, input),
            NVGPU_IOCTL_CHANNEL_ZCULL_BIND => device.zcull_bind(input),
            NVGPU_IOCTL_CHANNEL_SET_TIMESLICE => device.set_timeslice(input),
            NVGPU_IOCTL_CHANNEL_PREEMPT | NVGPU_IOCTL_CHANNEL_FORCE_RESET =>
                Err(NvDrvError::NotSupported),
            NVGPU_IOCTL_CHANNEL_SET_TIMEOUT => device.set_timeout(input),
            NVGPU_IOCTL_CHANNEL_SET_SUBMIT_TIMEOUT => device.set_submit_timeout(input),
            NVGPU_IOCTL_CHANNEL_SET_PRIORITY => device.set_priority(input),
            NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER => device.set_error_notifier(input),
            NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL => device.event_id_control(input),
            NVGPU_IOCTL_CHANNEL_GET_SYNCPOINT => NvHostGpuDevice::get_syncpoint(input, syncpoints),
            NVGPU_IOCTL_CHANNEL_GET_WAITBASE | NVGPU_IOCTL_CHANNEL_GET_MODMUTEX =>
                NvHostGpuDevice::get_zero_module_value(input),
            NVGPU_IOCTL_CHANNEL_ALLOC_OBJ_CTX => NvHostGpuDevice::alloc_object_context(input),
            NVGPU_IOCTL_CHANNEL_SET_USER_DATA => device.set_user_data(input),
            NVGPU_IOCTL_CHANNEL_GET_USER_DATA => device.get_user_data(input),
            NVGPU_IOCTL_CHANNEL_GET_ERROR_INFO => NvHostGpuDevice::get_error_info(input),
            NVGPU_IOCTL_CHANNEL_GET_ERROR_NOTIFICATION =>
                NvHostGpuDevice::get_error_notification(input),
            NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO => device.alloc_gpfifo(input),
            NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO_EX2 =>
                device.alloc_gpfifo_ex2(input, channel_bound, nvmap_fd_is_open, syncpoints),
            _ => Err(NvDrvError::Unsupported),
        }
    }

    fn ioctl_nvhost_ctrl_gpu(
        command: u32,
        input: &[u8],
    ) -> Result<Vec<u8>, NvDrvError> {
        match command {
            NVHOST_CTRL_GPU_ZCULL_GET_CTX_SIZE => {
                let mut output = ioctl_fixed_output(input, 4)?;
                // Switchbrew documents the Tegra X1 GM20B result as one.
                write_u32(&mut output, 0, 1)?;
                Ok(output)
            }
            NVHOST_CTRL_GPU_ZCULL_GET_INFO => {
                let values = [
                    0x20u32, 0x20, 0x400, 0x800, 0x20,
                    0x20, 0xC0, 0x20, 0x40, 0x10,
                ];
                let mut output = ioctl_fixed_output(input, 40)?;
                for (index, value) in values.into_iter().enumerate() {
                    write_u32(&mut output, index * 4, value)?;
                }
                Ok(output)
            }
            NVHOST_CTRL_GPU_GET_ACTIVE_SLOT_MASK => {
                let mut output = ioctl_fixed_output(input, 8)?;
                write_u32(&mut output, 0, 7)?;
                write_u32(&mut output, 4, 1)?;
                Ok(output)
            }
            // This ioctl reports a live Tegra PMU counter on Switch. The
            // Android backend has no equivalent counter; never publish a
            // synthetic utilization percentage.
            NVHOST_CTRL_GPU_PMU_GET_LOAD => Err(NvDrvError::NotSupported),
            NVHOST_CTRL_GPU_GET_GPU_TIME => {
                require_len(input, 16)?;
                let mut output = try_clone_input(input)?;
                write_u64(&mut output, 0, monotonic_gpu_timestamp_ns())?;
                write_u64(&mut output, 8, 0)?;
                Ok(output)
            }
            NVHOST_CTRL_GPU_GET_CHARACTERISTICS => {
                require_len(input, 16 + GM20B_GPU_CHARACTERISTICS_SIZE)?;
                let buffer_size = read_u64(input, 0)?;
                let buffer_address = read_u64(input, 8)?;
                if buffer_size < GM20B_GPU_CHARACTERISTICS_SIZE as u64
                    || buffer_address == 0
                {
                    return Err(NvDrvError::InvalidArgument);
                }
                let mut output = try_clone_input(input)?;
                write_u64(&mut output, 0, GM20B_GPU_CHARACTERISTICS_SIZE as u64)?;
                let base = 16;
                // Switch returns this fixed 0xA0 GM20B structure inline.
                // gc_buf_addr is a required non-null compatibility token;
                // this backend never dereferences it.
                for (index, value) in [
                    0x120u32, 0x0B, 0xA1, 1,
                ].into_iter().enumerate() {
                    write_u32(&mut output, base + index * 4, value)?;
                }
                write_u64(&mut output, base + 16, 0x40000)?;
                write_u64(&mut output, base + 24, 0)?;
                for (index, value) in [
                    2u32, 0x20, 0x2_0000, 0x2_0000, 0x1B, 0x3_0000,
                    1, 0x503, 0x503, 0x80, 0x28, 0,
                ].into_iter().enumerate() {
                    write_u32(&mut output, base + 32 + index * 4, value)?;
                }
                write_u64(&mut output, base + 80, 0x55)?;
                for (index, value) in [
                    0x902Du32, 0xB197, 0xB1C0, 0xB06F, 0xA140, 0xB0B5,
                    1, 0, 2, 1, 0, 1, 0x21D70, 0,
                ].into_iter().enumerate() {
                    write_u32(&mut output, base + 88 + index * 4, value)?;
                }
                write_u64(&mut output, base + 144, 0x6230326D67)?;
                write_u64(&mut output, base + 152, 0)?;
                Ok(output)
            }
            NVHOST_CTRL_GPU_GET_TPC_MASKS => {
                require_len(input, 24)?;
                let size = read_u32(input, 0)?;
                let padding = read_u32(input, 4)?;
                let address = read_u64(input, 8)?;
                if size > 8 || padding != 0 {
                    return Err(NvDrvError::InvalidArgument);
                }
                if size != 0 && size < 4 {
                    return Err(NvDrvError::InvalidSize);
                }
                // The user pointer is not dereferenced on Switch. Ioctl3
                // returns the first mask through inline_output; legacy Ioctl1
                // receives it in the trailing tcp_mask field.
                let _ignored_buffer_address = address;
                let mut output = try_clone_input(input)?;
                output[16..24].fill(0);
                write_u32(&mut output, 16, if size == 0 { 0 } else { GM20B_GPU_TPC_MASKS })?;
                Ok(output)
            }
            _ => Err(NvDrvError::Unsupported),
        }
    }

    fn ioctl_nvhost_ctrl(
        device: &mut NvHostCtrlDevice,
        syncpoints: &mut NvHostSyncpointTable,
        command: u32,
        input: &[u8],
    ) -> Result<Vec<u8>, NvDrvError> {
        let map_err = |err: NvHostSyncpointError| match err {
            NvHostSyncpointError::InvalidSyncpointId => NvDrvError::InvalidArgument,
            NvHostSyncpointError::LimitExceeded => NvDrvError::AllocationFailure,
            NvHostSyncpointError::Busy => NvDrvError::Busy,
            NvHostSyncpointError::Timeout => NvDrvError::Timeout,
            NvHostSyncpointError::SubmissionNotFound => NvDrvError::InvalidState,
            NvHostSyncpointError::AllocationFailure => NvDrvError::AllocationFailure,
        };
        match command {
            NVHOST_IOCTL_CTRL_SYNCPT_READ => {
                require_len(input, 8)?;
                let id = read_u32(input, 0)?;
                let value = syncpoints.read_min(id).map_err(map_err)?;
                let mut output = try_clone_input(input)?;
                write_u32(&mut output, 4, value)?;
                Ok(output)
            }
            NVHOST_IOCTL_CTRL_SYNCPT_READ_MAX => {
                require_len(input, 8)?;
                let id = read_u32(input, 0)?;
                let value = syncpoints.read_max(id).map_err(map_err)?;
                let mut output = try_clone_input(input)?;
                write_u32(&mut output, 4, value)?;
                Ok(output)
            }
            NVHOST_IOCTL_CTRL_SYNCPT_INCR => {
                require_len(input, 4)?;
                let id = read_u32(input, 0)?;
                syncpoints.increment_cpu(id).map_err(map_err)?;
                device.refresh_events(syncpoints);
                try_clone_input(input)
            }
            NVHOST_IOCTL_CTRL_SYNCPT_WAIT => {
                require_len(input, 12)?;
                let id = read_u32(input, 0)?;
                let thresh = read_u32(input, 4)?;
                let timeout = read_u32(input, 8)? as i32;
                if timeout != 0 {
                    // This ioctl must wait for the threshold or timeout. The
                    // current NvDrv IPC path cannot suspend a guest thread
                    // while releasing the runtime lock, so do not turn a
                    // single poll into a fabricated timeout result.
                    if syncpoints.is_reached(NvHostFence { id, value: thresh })
                        .map_err(map_err)?
                    {
                        return try_clone_input(input);
                    }
                    return Err(NvDrvError::NotSupported);
                }
                syncpoints.poll_wait_zero_timeout(id, thresh).map_err(map_err)?;
                try_clone_input(input)
            }
            NVHOST_IOCTL_CTRL_SYNCPT_WAITEX => {
                require_len(input, 16)?;
                let id = read_u32(input, 0)?;
                let thresh = read_u32(input, 4)?;
                let timeout = read_u32(input, 8)? as i32;
                let value = if timeout != 0 {
                    if syncpoints.is_reached(NvHostFence { id, value: thresh })
                        .map_err(map_err)?
                    {
                        syncpoints.read_min(id).map_err(map_err)?
                    } else {
                        return Err(NvDrvError::NotSupported);
                    }
                } else {
                    syncpoints.poll_wait_zero_timeout(id, thresh).map_err(map_err)?
                };
                let mut output = try_clone_input(input)?;
                write_u32(&mut output, 12, value)?;
                Ok(output)
            }
            NVHOST_IOCTL_CTRL_EVENT_REGISTER => device.register_event(input),
            NVHOST_IOCTL_CTRL_EVENT_UNREGISTER => device.unregister_event(input),
            NVHOST_IOCTL_CTRL_EVENT_SIGNAL => device.signal_event(input),
            NVHOST_IOCTL_CTRL_EVENT_WAIT => device.wait_event(input, syncpoints),
            NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC => device.wait_event_async(input, syncpoints),
            NVHOST_IOCTL_CTRL_EVENT_KILL => device.kill_events(input),
            NVHOST_IOCTL_CTRL_GET_MAX_EVENT_FIFO_CHANNEL =>
                device.max_event_fifo_channel(input),
            _ => Err(NvDrvError::Unsupported),
        }
    }

    /// Ioctl2 carries a fixed 24-byte header separately from the inline GPFIFO
    /// entry array. The entry contents are copied from validated guest GPU VAs.
    pub fn nvhost_gpu_diagnostics(&self, fd: u32) -> Option<NvHostGpuDiagnostics> {
        self.files.iter().find_map(|file| match file {
            NvDrvOpenFile::NvHostGpu { fd: existing, device } if *existing == fd => {
                Some(NvHostGpuDiagnostics {
                    timeout: device.timeout,
                    submit_timeout: device.submit_timeout,
                    priority: device.priority,
                    error_notifier_enabled: device.error_notifier_enabled,
                    user_data_address: device.user_data_address,
                    disabled_event_ids: device.disabled_event_ids,
                    channel_enabled: !device.disabled,
                    zcull_gpu_va: device.zcull_gpu_va,
                    zcull_mode: device.zcull_mode,
                    timeslice: device.timeslice,
                    gpfifo_capacity: device.gpfifo_capacity,
                    decoded_submission_count: device.decoded_submission_count,
                    last_decode_report: device.last_decode_report,
                })
            }
            _ => None,
        })
    }

    pub fn ioctl2<M: NvDrvMemoryApi>(
        &mut self,
        fd: u32,
        command: u32,
        input: &[u8],
        inline_input: &[u8],
        memory: &mut M,
    ) -> NvDrvReply {
        let Some(index) = self.files.iter().position(|file| file.fd() == fd) else {
            return NvDrvReply::failure(NvResultCode::InvalidState);
        };
        if command != NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2
            && command != NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2_RETRY
        {
            return NvDrvReply::failure(NvResultCode::NotImplemented);
        }
        let channel_bound = self.files.iter().any(|file| matches!(file,
            NvDrvOpenFile::NvHostAsGpu { device, .. }
                if device.initialized && device.channel_fd == Some(fd as i32)
        ));
        let nvmap_fd = match &self.files[index] {
            NvDrvOpenFile::NvHostGpu { device, .. } => device.nvmap_fd,
            _ => None,
        };
        let nvmap_fd_is_open = nvmap_fd.map(|nvmap_fd| self.files.iter().any(|file| matches!(file,
            NvDrvOpenFile::NvMap { fd: existing } if *existing == nvmap_fd
        ))).unwrap_or(false);
        if !nvmap_fd_is_open {
            return NvDrvReply::failure(NvResultCode::InvalidState);
        }
        let (files, syncpoints, pending_submissions) = (
            &mut self.files,
            &mut self.syncpoints,
            &mut self.pending_submissions,
        );
        let NvDrvOpenFile::NvHostGpu { device, .. } = &mut files[index] else {
            return NvDrvReply::failure(NvResultCode::InvalidState);
        };
        match device.submit_gpfifo2(
            input,
            inline_input,
            channel_bound,
            memory,
            syncpoints,
            pending_submissions,
        ) {
            Ok(reply) => reply,
            Err(error) => NvDrvReply::failure(error.result()),
        }
    }

    pub fn syncpoint_read(&self, id: u32) -> Result<u32, NvHostSyncpointError> {
        self.syncpoints.read_min(id)
    }

    pub fn syncpoint_read_max(&self, id: u32) -> Result<u32, NvHostSyncpointError> {
        self.syncpoints.read_max(id)
    }

    pub fn pending_gpu_submission_count(&self) -> usize {
        self.pending_submissions.len()
    }

    pub fn pending_gpu_submission_ids(&self) -> &[u64] {
        &self.pending_submissions
    }

    pub fn take_pending_gpu_submission_ids(&mut self) -> Vec<u64> {
        core::mem::take(&mut self.pending_submissions)
    }

    pub fn restore_pending_gpu_submission_ids(&mut self, mut ids: Vec<u64>) {
        ids.extend(self.pending_submissions.drain(..));
        self.pending_submissions = ids;
    }

    /// Advance syncpoints only after the downstream Vulkan executor finishes
    /// executing the work associated with `submission_id`.
    fn complete_gpu_submission_with(
        &mut self,
        submission_id: u64,
        complete: impl FnOnce(
            &mut NvHostSyncpointTable,
            u64,
        ) -> Result<Vec<NvHostFence>, NvHostSyncpointError>,
    ) -> Result<Vec<NvHostFence>, NvHostSyncpointError> {
        let completed = match complete(&mut self.syncpoints, submission_id) {
            Ok(fences) => fences,
            // Unfenced submissions have no syncpoint increment to retire.
            Err(NvHostSyncpointError::SubmissionNotFound) => Vec::new(),
            // Keep the pending submission ID so a failed completion can retry.
            Err(err) => return Err(err),
        };
        self.pending_submissions.retain(|&id| id != submission_id);
        self.refresh_ctrl_user_events();
        Ok(completed)
    }

    pub fn complete_gpu_submission(
        &mut self,
        submission_id: u64,
    ) -> Result<Vec<NvHostFence>, NvHostSyncpointError> {
        self.complete_gpu_submission_with(submission_id, |syncpoints, id| {
            syncpoints.complete_submission(id)
        })
    }

    pub fn fail_gpu_submission(&mut self, submission_id: u64) -> Result<usize, NvDrvError> {
        let cancelled = self.syncpoints.cancel_submission(submission_id)
            .map_err(|error| match error {
                NvHostSyncpointError::AllocationFailure => NvDrvError::AllocationFailure,
                _ => NvDrvError::InvalidState,
            })?;
        self.pending_submissions.retain(|&id| id != submission_id);
        Ok(cancelled)
    }

    fn ioctl_nvhost_as_gpu<M: NvDrvMemoryApi>(
        nvmap: &mut NvMapDevice,
        device: &mut NvHostAsGpuDevice,
        command: u32,
        input: &[u8],
        memory: &mut M,
    ) -> Result<Vec<u8>, NvDrvError> {
        match command {
            NVGPU_AS_IOCTL_BIND_CHANNEL => device.bind_channel(input),
            NVGPU_AS_IOCTL_ALLOC_AS_EX => device.alloc_as_ex(input, memory),
            NVGPU_AS_IOCTL_GET_VA_REGIONS => device.get_va_regions(input),
            NVGPU_AS_IOCTL_ALLOC_SPACE => device.alloc_space(input, memory),
            NVGPU_AS_IOCTL_FREE_SPACE => device.free_space(input, memory),
            NVGPU_AS_IOCTL_MAP_BUFFER => device.map_buffer(input, nvmap, memory),
            NVGPU_AS_IOCTL_MODIFY => {
                if read_u32(input, 0)? & NVGPU_AS_FLAG_MODIFY != 0 {
                    device.modify_buffer(input)
                } else {
                    device.map_buffer_ex(input, nvmap, memory)
                }
            }
            NVGPU_AS_IOCTL_MAP_BUFFER_EX => device.map_buffer_ex2(input, nvmap, memory),
            NVGPU_AS_IOCTL_UNMAP_BUFFER => device.unmap_buffer(input, nvmap, memory),
            _ => Err(NvDrvError::Unsupported),
        }
    }

    pub fn nvmap_handle_is_allocated(&self, handle: u32) -> bool {
        self.nvmap.object_index_by_handle(handle).ok()
            .and_then(|index| self.nvmap.objects.get(index))
            .is_some_and(|object| object.identity.is_some() && object.address != 0)
    }

    pub fn map_shared_memory<M: NvDrvMemoryApi>(
        &mut self,
        fd: u32,
        handle: u32,
        transfer_memory: GuestTransferMemoryInfo,
        memory: &mut M,
    ) -> Result<(), NvDrvError> {
        if self.device_for_fd(fd) != Some(NvDrvDevice::NvMap) {
            return Err(NvDrvError::InvalidState);
        }
        self.nvmap.map_shared_memory(handle, transfer_memory, memory)
    }

    pub fn object_count(&self) -> usize { self.nvmap.objects.len() }
    pub fn open_file_count(&self) -> usize { self.files.len() }
    pub fn mapping_count(&self) -> usize {
        self.files.iter().map(|file| match file {
            NvDrvOpenFile::NvMap { .. }
            | NvDrvOpenFile::NvHostGpu { .. }
            | NvDrvOpenFile::NvHostCtrl { .. }
            | NvDrvOpenFile::NvHostCtrlGpu { .. } => 0,
            NvDrvOpenFile::NvHostAsGpu { device, .. } => device.mappings.len(),
        }).sum()
    }
    pub fn address_space_initialized(&self, fd: u32) -> bool {
        self.files.iter().find_map(|file| match file {
            NvDrvOpenFile::NvHostAsGpu { fd: existing, device } if *existing == fd =>
                Some(device.initialized),
            _ => None,
        }).unwrap_or(false)
    }
}

#[cfg(test)]
mod transfer_memory_initialization_tests {
    use super::*;
    use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};
    use crate::guest_process::GuestProcessSession;

    #[derive(Default)]
    struct TestNvDrvMemoryApi {
        next_generation: u64,
        registered: Vec<GuestGpuMemoryObjectIdentity>,
        unregistered: Vec<GuestGpuMemoryObjectIdentity>,
        mapped: Vec<(GuestGpuMemoryObjectIdentity, u64, u64, u64)>,
        unmapped: Vec<u64>,
    }

    impl NvDrvMemoryApi for TestNvDrvMemoryApi {
        fn is_uncached_guest_range(
            &self, _address: u64, _length: usize,
        ) -> Result<bool, NvDrvError> { Ok(true) }

        fn register_gpu_memory(
            &mut self, memory_handle: u32, _address: u64, _length: u64,
            _access: ResourceAccess,
        ) -> Result<GuestGpuMemoryObjectIdentity, NvDrvError> {
            self.next_generation = self.next_generation.checked_add(1)
                .ok_or(NvDrvError::CounterExhausted)?;
            let identity = GuestGpuMemoryObjectIdentity {
                memory_handle, generation: self.next_generation,
            };
            self.registered.try_reserve(1).map_err(|_| NvDrvError::AllocationFailure)?;
            self.registered.push(identity);
            Ok(identity)
        }

        fn unregister_gpu_memory(
            &mut self, identity: GuestGpuMemoryObjectIdentity,
        ) -> Result<(), NvDrvError> {
            if !self.registered.contains(&identity) {
                return Err(NvDrvError::InvalidHandle);
            }
            self.unregistered.try_reserve(1).map_err(|_| NvDrvError::AllocationFailure)?;
            self.unregistered.push(identity);
            Ok(())
        }

        fn add_gpu_va_regions(&mut self, _regions: &[(u64, u32, u64)])
            -> Result<(), NvDrvError> { Ok(()) }
        fn reserve_gpu_va(&self, _pages: u64, _page_size: u32, alignment: u64)
            -> Result<u64, NvDrvError> {
            let address = 0x8000_0000;
            if alignment == 0 || address % alignment != 0 {
                Err(NvDrvError::InvalidAddress)
            } else {
                Ok(address)
            }
        }
        fn reserve_gpu_va_at(&self, address: u64, _pages: u64, page_size: u32)
            -> Result<u64, NvDrvError> {
            if address == 0 || page_size == 0 || address % u64::from(page_size) != 0 {
                Err(NvDrvError::InvalidAddress)
            } else {
                Ok(address)
            }
        }
        fn gpu_va_reservation_contains(&self, _address: u64, _byte_len: u64, _page_size: u32)
            -> Result<bool, NvDrvError> { Ok(false) }
        fn free_gpu_va(&self, _address: u64, _pages: u64, _page_size: u32)
            -> Result<(), NvDrvError> { Ok(()) }
        fn free_gpu_va_batch(&mut self, _spaces: &[(u64, u64, u32)])
            -> Result<(), NvDrvError> { Ok(()) }
        fn remove_gpu_va_regions(&mut self, _regions: &[(u64, u32, u64)])
            -> Result<(), NvDrvError> { Ok(()) }
        fn map_gpu_buffer(
            &mut self, identity: GuestGpuMemoryObjectIdentity, buffer_offset: u64,
            mapping_size: u64, gpu_va: u64,
        ) -> Result<(), NvDrvError> {
            self.mapped.try_reserve(1).map_err(|_| NvDrvError::AllocationFailure)?;
            self.mapped.push((identity, buffer_offset, mapping_size, gpu_va));
            Ok(())
        }
        fn unmap_gpu_buffer(&mut self, gpu_va: u64)
            -> Result<(), NvDrvError> {
            self.unmapped.try_reserve(1).map_err(|_| NvDrvError::AllocationFailure)?;
            self.unmapped.push(gpu_va);
            Ok(())
        }
        fn read_guest_gpu_memory(&self, _gpu_va: u64, output: &mut [u8])
            -> Result<(), NvDrvError> {
            output.fill(0);
            Ok(())
        }
        fn process_maxwell_pushbuffer_segments(&mut self, _segments: &[&[u32]])
            -> Result<MaxwellCommandProcessorReport, NvDrvError> {
            Ok(MaxwellCommandProcessorReport::default())
        }
    }

    #[test]
    fn failed_syncpoint_completion_keeps_submission_id_retryable() {
        let mut manager = NvDrvManager::new();
        manager.pending_submissions.push(41);
        let result = manager.complete_gpu_submission_with(41, |_syncpoints, _id| {
            Err(NvHostSyncpointError::AllocationFailure)
        });
        assert_eq!(result, Err(NvHostSyncpointError::AllocationFailure));
        assert_eq!(manager.pending_submissions, vec![41]);
    }

    #[test]
    fn legacy_submit_gpfifo_reuses_gpfifo2_decode_and_returns_fence_in_variable_buffer() {
        let mut manager = NvDrvManager::new();
        let nvmap_fd = manager.open(NvDrvDevice::NvMap).unwrap();
        let as_fd = manager.open(NvDrvDevice::NvHostAsGpu).unwrap();
        let gpu_fd = manager.open(NvDrvDevice::NvHostGpu).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let mut as_ex = [0u8; 40];
        write_u32(&mut as_ex, 0, DEFAULT_BIG_PAGE_SIZE).unwrap();
        write_u64(&mut as_ex, 16, 0x1000_0000).unwrap();
        write_u64(&mut as_ex, 24, 0x3000_0000).unwrap();
        write_u64(&mut as_ex, 32, 0x2000_0000).unwrap();
        assert_eq!(
            manager.ioctl(as_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX, &as_ex, &mut memory_api).result,
            NvResultCode::Success,
        );
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD,
                &nvmap_fd.to_le_bytes(), &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_BIND_CHANNEL,
                &gpu_fd.to_le_bytes(), &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        let mut allocate_gpfifo = [0u8; 32];
        write_u32(&mut allocate_gpfifo, 0, 1).unwrap();
        write_u32(&mut allocate_gpfifo, 4, 1).unwrap();
        let allocated = manager.ioctl(
            gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO_EX2,
            &allocate_gpfifo, &mut memory_api,
        );
        assert_eq!(allocated.result, NvResultCode::Success);
        assert_eq!(allocated.output.len(), 32);
        assert_eq!(read_u32(&allocated.output, 12), Ok(0));
        assert_eq!(read_u32(&allocated.output, 16), Ok(0));
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO_EX2,
                &allocate_gpfifo, &mut memory_api,
            ).result,
            NvResultCode::AlreadyAllocated,
        );
        let mut unsupported_flags = [0u8; 32];
        write_u32(&mut unsupported_flags, 0, 1).unwrap();
        write_u32(&mut unsupported_flags, 4, 0).unwrap();
        // An already allocated ring cannot be silently replaced, even when
        // a different allocation flag set is requested.
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO_EX2,
                &unsupported_flags, &mut memory_api,
            ).result,
            NvResultCode::AlreadyAllocated,
        );

        // One GPFIFO entry makes the dynamic ioctl structure 32 bytes.
        let mut object_context = [0u8; 16];
        write_u32(&mut object_context, 0, 0xB197).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_OBJ_CTX,
                &object_context, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        let object_context_reply = manager.ioctl(
            gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_OBJ_CTX,
            &object_context, &mut memory_api,
        );
        assert_eq!(object_context_reply.result, NvResultCode::Success);
        assert_eq!(read_u64(&object_context_reply.output, 8), Ok(0));

        let mut unsupported_object_context = object_context;
        write_u32(&mut unsupported_object_context, 0, 0xDEADBEEF).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_OBJ_CTX,
                &unsupported_object_context, &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );

        // Disabling the channel prevents further submissions while leaving
        // already accepted work owned by the normal Vulkan fence lifecycle.
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_DISABLE, &[], &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert!(!manager.nvhost_gpu_diagnostics(gpu_fd).unwrap().channel_enabled);

        let mut submit = [0u8; 32];
        write_u64(&mut submit, 0, 0xCAFE).unwrap();
        write_u32(&mut submit, 8, 1).unwrap();
        write_u32(&mut submit, 12, NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET).unwrap();
        write_u32(&mut submit, 16, 0).unwrap();
        write_u32(&mut submit, 20, 0).unwrap();
        write_u32(&mut submit, 24, 0x4000).unwrap();
        write_u32(
            &mut submit, 28,
            NVGPU_GPFIFO_ENTRY_PUSHBUFFER | (1 << NVGPU_GPFIFO_ENTRY_SIZE_SHIFT),
        ).unwrap();
        let command = 0xC000_0000 | ((submit.len() as u32) << 16) | 0x4808;
        let disabled_reply = manager.ioctl(gpu_fd, command, &submit, &mut memory_api);
        assert_eq!(disabled_reply.result, NvResultCode::InvalidState);
        assert_eq!(manager.pending_gpu_submission_count(), 0);
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_ENABLE, &[], &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert!(manager.nvhost_gpu_diagnostics(gpu_fd).unwrap().channel_enabled);
        let reply = manager.ioctl(gpu_fd, command, &submit, &mut memory_api);
        assert_eq!(reply.result, NvResultCode::Success);
        assert_eq!(reply.output.len(), submit.len());
        assert_eq!(read_u32(&reply.output, 16), Ok(0));
        assert_eq!(read_u32(&reply.output, 20), Ok(1));
        assert_eq!(&reply.output[24..], &submit[24..]);

        let submissions = manager.take_pending_gpu_submission_ids();
        assert_eq!(submissions.len(), 1);
        let fences = manager.complete_gpu_submission(submissions[0]).unwrap();
        assert_eq!(fences, vec![NvHostFence { id: 0, value: 1 }]);
        assert_eq!(manager.syncpoint_read(0), Ok(1));

        // Switch retry variants use the same fixed and variable GPFIFO wire
        // layouts and must reuse the same checked decode/fence lifecycle.
        let retry2 = manager.ioctl2(
            gpu_fd,
            NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2_RETRY,
            &submit[..24],
            &submit[24..],
            &mut memory_api,
        );
        assert_eq!(retry2.result, NvResultCode::Success);
        let retry2_submissions = manager.take_pending_gpu_submission_ids();
        assert_eq!(retry2_submissions.len(), 1);
        assert_eq!(
            manager.complete_gpu_submission(retry2_submissions[0]).unwrap(),
            vec![NvHostFence { id: 0, value: 2 }],
        );
        assert_eq!(manager.syncpoint_read(0), Ok(2));

        let retry_command = 0xC000_0000
            | ((submit.len() as u32) << 16)
            | (NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO_RETRY & 0xFFFF);
        let retry = manager.ioctl(gpu_fd, retry_command, &submit, &mut memory_api);
        assert_eq!(retry.result, NvResultCode::Success);
        assert_eq!(retry.output.len(), submit.len());
        let retry_submissions = manager.take_pending_gpu_submission_ids();
        assert_eq!(retry_submissions.len(), 1);
        assert_eq!(
            manager.complete_gpu_submission(retry_submissions[0]).unwrap(),
            vec![NvHostFence { id: 0, value: 3 }],
        );
        assert_eq!(manager.syncpoint_read(0), Ok(3));

        // /dev/nvhost-gpu GET_SYNCPOINT returns the live counter value for
        // module zero, not the syncpoint ID (which also happens to be zero).
        let mut channel_syncpoint = [0u8; 8];
        let channel_syncpoint_reply = manager.ioctl(
            gpu_fd,
            NVGPU_IOCTL_CHANNEL_GET_SYNCPOINT,
            &channel_syncpoint,
            &mut memory_api,
        );
        assert_eq!(channel_syncpoint_reply.result, NvResultCode::Success);
        assert_eq!(read_u32(&channel_syncpoint_reply.output, 4), Ok(3));

        // A dynamic-size command whose encoded size disagrees with num_entries
        // must not submit any additional work.
        let invalid_command = 0xC000_0000 | (24 << 16) | 0x4808;
        let invalid = manager.ioctl(gpu_fd, invalid_command, &submit, &mut memory_api);
        assert_eq!(invalid.result, NvResultCode::BadValue);
        assert_eq!(manager.pending_gpu_submission_count(), 0);
    }

    #[test]
    fn nvhost_ctrl_gpu_out_only_queries_accept_empty_input_and_return_fixed_structs() {
        let mut manager = NvDrvManager::new();
        let fd = manager.open(NvDrvDevice::NvHostCtrlGpu).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let zcull_context = manager.ioctl(
            fd, NVHOST_CTRL_GPU_ZCULL_GET_CTX_SIZE, &[], &mut memory_api,
        );
        assert_eq!(zcull_context.result, NvResultCode::Success);
        assert_eq!(zcull_context.output.len(), 4);
        assert_eq!(read_u32(&zcull_context.output, 0), Ok(1));

        let zcull_info = manager.ioctl(
            fd, NVHOST_CTRL_GPU_ZCULL_GET_INFO, &[], &mut memory_api,
        );
        assert_eq!(zcull_info.result, NvResultCode::Success);
        assert_eq!(zcull_info.output.len(), 40);
        assert_eq!(read_u32(&zcull_info.output, 0), Ok(0x20));
        assert_eq!(read_u32(&zcull_info.output, 36), Ok(0x10));

        let active_slot = manager.ioctl(
            fd, NVHOST_CTRL_GPU_GET_ACTIVE_SLOT_MASK, &[], &mut memory_api,
        );
        assert_eq!(active_slot.result, NvResultCode::Success);
        assert_eq!(active_slot.output.len(), 8);
        assert_eq!(read_u32(&active_slot.output, 0), Ok(7));
        assert_eq!(read_u32(&active_slot.output, 4), Ok(1));

        let pmu_load = manager.ioctl(
            fd, NVHOST_CTRL_GPU_PMU_GET_LOAD, &[], &mut memory_api,
        );
        assert_eq!(pmu_load.result, NvResultCode::NotSupported);
        assert!(pmu_load.output.is_empty());

        let gpu_time_input = [0u8; 16];
        let first_gpu_time = manager.ioctl(
            fd, NVHOST_CTRL_GPU_GET_GPU_TIME, &gpu_time_input, &mut memory_api,
        );
        assert_eq!(first_gpu_time.result, NvResultCode::Success);
        assert_eq!(first_gpu_time.output.len(), 16);
        assert_eq!(read_u64(&first_gpu_time.output, 8), Ok(0));
        let second_gpu_time = manager.ioctl(
            fd, NVHOST_CTRL_GPU_GET_GPU_TIME, &gpu_time_input, &mut memory_api,
        );
        assert_eq!(second_gpu_time.result, NvResultCode::Success);
        assert!(
            read_u64(&second_gpu_time.output, 0).unwrap()
                >= read_u64(&first_gpu_time.output, 0).unwrap(),
        );

        assert_eq!(
            manager.ioctl(fd, NVHOST_CTRL_GPU_GET_ACTIVE_SLOT_MASK, &[0; 4], &mut memory_api).result,
            NvResultCode::BadValue,
        );
    }

    #[test]
    fn nvhost_ctrl_gpu_returns_bounded_gm20b_characteristics_and_layouts() {
        let mut manager = NvDrvManager::new();
        let ctrl_gpu_fd = manager.open(NvDrvDevice::NvHostCtrlGpu).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let mut characteristics = vec![0u8; 16 + GM20B_GPU_CHARACTERISTICS_SIZE];
        write_u64(&mut characteristics, 0, GM20B_GPU_CHARACTERISTICS_SIZE as u64).unwrap();
        write_u64(&mut characteristics, 8, 1).unwrap();
        let reply = manager.ioctl(
            ctrl_gpu_fd,
            NVHOST_CTRL_GPU_GET_CHARACTERISTICS,
            &characteristics,
            &mut memory_api,
        );
        assert_eq!(reply.result, NvResultCode::Success);
        assert_eq!(reply.output.len(), 176);
        assert_eq!(read_u64(&reply.output, 0), Ok(0xA0));
        assert_eq!(read_u32(&reply.output, 16), Ok(0x120)); // GM20B arch
        assert_eq!(read_u32(&reply.output, 20), Ok(0x0B)); // GM20B implementation
        assert_eq!(read_u32(&reply.output, 28), Ok(1)); // one GPC
        assert_eq!(read_u64(&reply.output, 32), Ok(0x40000)); // 256 KiB L2
        assert_eq!(read_u32(&reply.output, 56), Ok(0x2_0000)); // big page
        assert_eq!(read_u32(&reply.output, 60), Ok(0x2_0000)); // compression page
        assert_eq!(read_u32(&reply.output, 104), Ok(0x902D)); // 2D class
        assert_eq!(read_u32(&reply.output, 108), Ok(0xB197)); // 3D class
        assert_eq!(read_u64(&reply.output, 160), Ok(0x6230326D67)); // "gm20b"

        let mut null_compatibility_pointer = characteristics.clone();
        write_u64(&mut null_compatibility_pointer, 8, 0).unwrap();
        assert_eq!(
            manager.ioctl(
                ctrl_gpu_fd,
                NVHOST_CTRL_GPU_GET_CHARACTERISTICS,
                &null_compatibility_pointer,
                &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );
        let mut undersized_output = characteristics.clone();
        write_u64(&mut undersized_output, 0, 0x9F).unwrap();
        assert_eq!(
            manager.ioctl(
                ctrl_gpu_fd,
                NVHOST_CTRL_GPU_GET_CHARACTERISTICS,
                &undersized_output,
                &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );

        let zcull_ctx_size = manager.ioctl(
            ctrl_gpu_fd,
            NVHOST_CTRL_GPU_ZCULL_GET_CTX_SIZE,
            &[0u8; 4],
            &mut memory_api,
        );
        assert_eq!(zcull_ctx_size.result, NvResultCode::Success);
        assert_eq!(read_u32(&zcull_ctx_size.output, 0), Ok(1));

        let zcull_info = [0u8; 40];
        let zcull_reply = manager.ioctl(
            ctrl_gpu_fd,
            NVHOST_CTRL_GPU_ZCULL_GET_INFO,
            &zcull_info,
            &mut memory_api,
        );
        assert_eq!(zcull_reply.result, NvResultCode::Success);
        assert_eq!(read_u32(&zcull_reply.output, 0), Ok(0x20));
        assert_eq!(read_u32(&zcull_reply.output, 8), Ok(0x400));
        assert_eq!(read_u32(&zcull_reply.output, 12), Ok(0x800));
        assert_eq!(read_u32(&zcull_reply.output, 36), Ok(0x10));

        let mut tpc_masks = [0u8; 24];
        write_u32(&mut tpc_masks, 0, 4).unwrap();
        write_u64(&mut tpc_masks, 8, 1).unwrap();
        let masks_reply = manager.ioctl(
            ctrl_gpu_fd,
            NVHOST_CTRL_GPU_GET_TPC_MASKS,
            &tpc_masks,
            &mut memory_api,
        );
        assert_eq!(masks_reply.result, NvResultCode::Success);
        assert_eq!(read_u32(&masks_reply.output, 16), Ok(GM20B_GPU_TPC_MASKS));

        let mut invalid_tpc_pointer = tpc_masks;
        write_u64(&mut invalid_tpc_pointer, 8, 0).unwrap();
        assert_eq!(
            manager.ioctl(
                ctrl_gpu_fd,
                NVHOST_CTRL_GPU_GET_TPC_MASKS,
                &invalid_tpc_pointer,
                &mut memory_api,
            ).result,
            NvResultCode::Success,
            "the TPC-mask pointer is a compatibility token; the mask is returned inline",
        );

        // Unmodeled control-GPU ioctls remain explicitly unsupported.
        assert_eq!(
            manager.ioctl(ctrl_gpu_fd, 0x8004_47FF, &[0; 4], &mut memory_api).result,
            NvResultCode::NotImplemented,
        );
    }

    #[test]
    fn nvhost_gpu_channel_control_ioctls_validate_and_retain_state() {
        let mut manager = NvDrvManager::new();
        let gpu_fd = manager.open(NvDrvDevice::NvHostGpu).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let mut priority = NVGPU_CHANNEL_PRIORITY_HIGH.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_PRIORITY, &priority, &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );
        priority = 75u32.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_PRIORITY, &priority, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );
        assert_eq!(
            manager.nvhost_gpu_diagnostics(gpu_fd).unwrap().priority,
            0,
            "unsupported priority requests must not be retained as if enforced",
        );

        let submit_timeout = 0x1234_5678u32.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_SUBMIT_TIMEOUT,
                &submit_timeout, &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );

        let timeout = 0x8765_4321u32.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_TIMEOUT, &timeout, &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );
        assert_eq!(manager.nvhost_gpu_diagnostics(gpu_fd).unwrap().timeout, 0);

        let mut notifier = [0u8; 24];
        // The Switch ABI ignores these two words; they are never dereferenced
        // by this Rust implementation.
        write_u64(&mut notifier, 0, u64::MAX).unwrap();
        write_u64(&mut notifier, 8, u64::MAX).unwrap();
        write_u32(&mut notifier, 16, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER, &notifier,
                &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert!(manager.nvhost_gpu_diagnostics(gpu_fd).unwrap().error_notifier_enabled);

        write_u32(&mut notifier, 16, 0).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER, &notifier,
                &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert!(!manager.nvhost_gpu_diagnostics(gpu_fd).unwrap().error_notifier_enabled);

        // Switch documents the reserved word as ignored.
        write_u32(&mut notifier, 20, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER, &notifier,
                &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert!(!manager.nvhost_gpu_diagnostics(gpu_fd).unwrap().error_notifier_enabled);
        let get_syncpoint = [0u8; 8];
        let syncpoint_reply = manager.ioctl(
            gpu_fd, NVGPU_IOCTL_CHANNEL_GET_SYNCPOINT, &get_syncpoint, &mut memory_api,
        );
        assert_eq!(syncpoint_reply.result, NvResultCode::Success);
        assert_eq!(read_u32(&syncpoint_reply.output, 4), Ok(0));
        let mut unsupported_module = [0u8; 8];
        write_u32(&mut unsupported_module, 0, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_GET_SYNCPOINT,
                &unsupported_module, &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );

        let mut waitbase_query = [0u8; 8];
        write_u32(&mut waitbase_query, 0, u32::MAX).unwrap();
        let waitbase = manager.ioctl(
            gpu_fd, NVGPU_IOCTL_CHANNEL_GET_WAITBASE, &waitbase_query, &mut memory_api,
        );
        assert_eq!(waitbase.result, NvResultCode::Success);
        assert_eq!(read_u32(&waitbase.output, 4), Ok(0));
        let modmutex = manager.ioctl(
            gpu_fd, NVGPU_IOCTL_CHANNEL_GET_MODMUTEX, &waitbase_query, &mut memory_api,
        );
        assert_eq!(modmutex.result, NvResultCode::Success);
        assert_eq!(read_u32(&modmutex.output, 4), Ok(0));

        let user_data = 0x1234_5678_9ABC_DEF0u64.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_USER_DATA, &user_data, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        let returned_user_data = manager.ioctl(
            gpu_fd, NVGPU_IOCTL_CHANNEL_GET_USER_DATA, &[], &mut memory_api,
        );
        assert_eq!(returned_user_data.result, NvResultCode::Success);
        assert_eq!(read_u64(&returned_user_data.output, 0), Ok(0x1234_5678_9ABC_DEF0));

        let error_info = manager.ioctl(
            gpu_fd, NVGPU_IOCTL_CHANNEL_GET_ERROR_INFO, &[], &mut memory_api,
        );
        assert_eq!(error_info.result, NvResultCode::Success);
        assert_eq!(error_info.output.len(), NVGPU_CHANNEL_ERROR_INFO_SIZE);
        assert!(error_info.output.iter().all(|byte| *byte == 0));

        let error_notification = manager.ioctl(
            gpu_fd, NVGPU_IOCTL_CHANNEL_GET_ERROR_NOTIFICATION, &[0u8; 16], &mut memory_api,
        );
        assert_eq!(error_notification.result, NvResultCode::Success);
        assert_eq!(error_notification.output.len(), 16);
        assert!(error_notification.output[..14].iter().all(|byte| *byte == 0));
        assert_eq!(&error_notification.output[14..16], &u16::MAX.to_le_bytes());

        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_DISABLE, &[], &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_ENABLE, &[], &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        let mut zcull_bind = [0u8; 16];
        write_u64(&mut zcull_bind, 0, 0x8000_0000).unwrap();
        write_u32(&mut zcull_bind, 8, 2).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_ZCULL_BIND, &zcull_bind, &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );
        let zcull_diagnostics = manager.nvhost_gpu_diagnostics(gpu_fd).unwrap();
        assert_eq!(zcull_diagnostics.zcull_gpu_va, 0);
        assert_eq!(zcull_diagnostics.zcull_mode, 0);
        write_u32(&mut zcull_bind, 8, 4).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_ZCULL_BIND, &zcull_bind, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );
        write_u32(&mut zcull_bind, 8, 2).unwrap();
        write_u32(&mut zcull_bind, 12, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_ZCULL_BIND, &zcull_bind, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );

        let timeslice = 0x1000u32.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_SET_TIMESLICE, &timeslice, &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );
        assert_eq!(manager.nvhost_gpu_diagnostics(gpu_fd).unwrap().timeslice, 0);

        let mut event_control = [0u8; 8];
        write_u32(&mut event_control, 0, 0).unwrap();
        write_u32(&mut event_control, 4, 3).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL,
                &event_control, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(manager.nvhost_gpu_event_id_enabled(gpu_fd, 3), Some(false));

        write_u32(&mut event_control, 0, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL,
                &event_control, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(manager.nvhost_gpu_event_id_enabled(gpu_fd, 3), Some(true));

        write_u32(&mut event_control, 0, 2).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL,
                &event_control, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        write_u32(&mut event_control, 0, 3).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL,
                &event_control, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );
        write_u32(&mut event_control, 0, 1).unwrap();
        write_u32(&mut event_control, 4, 64).unwrap();
        assert_eq!(
            manager.ioctl(
                gpu_fd, NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL,
                &event_control, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );

        let diagnostics = manager.nvhost_gpu_diagnostics(gpu_fd).unwrap();
        assert_eq!(diagnostics.disabled_event_ids, 0);
        assert_eq!(diagnostics.submit_timeout, 0);
        assert_eq!(diagnostics.user_data_address, 0x1234_5678_9ABC_DEF0);
        assert!(!diagnostics.error_notifier_enabled);
    }

    #[test]
    fn nvhost_ctrl_module_mutex_is_bounded_exclusive_and_released_on_close() {
        let mut manager = NvDrvManager::new();
        let first_fd = manager.open(NvDrvDevice::NvHostCtrl).unwrap();
        let second_fd = manager.open(NvDrvDevice::NvHostCtrl).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let mut request = [0u8; 8];
        write_u32(&mut request, 0, 3).unwrap();
        write_u32(&mut request, 4, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                first_fd, NVHOST_IOCTL_CTRL_MODULE_MUTEX, &request, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(
            manager.ioctl(
                first_fd, NVHOST_IOCTL_CTRL_MODULE_MUTEX, &request, &mut memory_api,
            ).result,
            NvResultCode::Success,
            "locking an already-owned module mutex is idempotent",
        );
        assert_eq!(
            manager.ioctl(
                second_fd, NVHOST_IOCTL_CTRL_MODULE_MUTEX, &request, &mut memory_api,
            ).result,
            NvResultCode::Busy,
        );

        write_u32(&mut request, 4, 0).unwrap();
        assert_eq!(
            manager.ioctl(
                second_fd, NVHOST_IOCTL_CTRL_MODULE_MUTEX, &request, &mut memory_api,
            ).result,
            NvResultCode::Success,
            "unlock by a non-owner is a no-op",
        );
        write_u32(&mut request, 4, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                second_fd, NVHOST_IOCTL_CTRL_MODULE_MUTEX, &request, &mut memory_api,
            ).result,
            NvResultCode::Busy,
        );

        assert_eq!(manager.close(first_fd, &mut memory_api), Ok(()));
        assert_eq!(
            manager.ioctl(
                second_fd, NVHOST_IOCTL_CTRL_MODULE_MUTEX, &request, &mut memory_api,
            ).result,
            NvResultCode::Success,
            "closing the owner releases its retained mutex",
        );

        write_u32(&mut request, 0, MAX_NVHOST_MODULE_MUTEXES as u32).unwrap();
        assert_eq!(
            manager.ioctl(
                second_fd, NVHOST_IOCTL_CTRL_MODULE_MUTEX, &request, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );
        write_u32(&mut request, 0, 1).unwrap();
        write_u32(&mut request, 4, 2).unwrap();
        assert_eq!(
            manager.ioctl(
                second_fd, NVHOST_IOCTL_CTRL_MODULE_MUTEX, &request, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );
        assert_eq!(
            manager.ioctl(
                second_fd, NVHOST_IOCTL_CTRL_MODULE_REGRDWR, &[0; 24], &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );
    }

    #[test]
    fn nvhost_ctrl_syncpoint_wait_reports_timeout_not_busy() {
        let mut manager = NvDrvManager::new();
        let ctrl_fd = manager.open(NvDrvDevice::NvHostCtrl).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let mut wait = [0u8; 12];
        write_u32(&mut wait, 0, 0).unwrap();
        write_u32(&mut wait, 4, 1).unwrap();
        write_u32(&mut wait, 8, 1).unwrap();
        let wait_reply = manager.ioctl(
            ctrl_fd, NVHOST_IOCTL_CTRL_SYNCPT_WAIT, &wait, &mut memory_api,
        );
        assert_eq!(
            wait_reply.result,
            NvResultCode::NotSupported,
            "a positive-timeout wait must not be reduced to a one-shot poll",
        );

        let mut wait_ex = [0u8; 16];
        write_u32(&mut wait_ex, 0, 0).unwrap();
        write_u32(&mut wait_ex, 4, 1).unwrap();
        write_u32(&mut wait_ex, 8, 1).unwrap();
        let wait_ex_reply = manager.ioctl(
            ctrl_fd, NVHOST_IOCTL_CTRL_SYNCPT_WAITEX, &wait_ex, &mut memory_api,
        );
        assert_eq!(wait_ex_reply.result, NvResultCode::NotSupported);

        // A threshold already reached completes successfully without a
        // timeout result.
        let mut reached = [0u8; 12];
        write_u32(&mut reached, 0, 0).unwrap();
        write_u32(&mut reached, 4, 0).unwrap();
        write_u32(&mut reached, 8, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_SYNCPT_WAIT, &reached, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        // Even an already-reached fence cannot be paired with a nonzero
        // unregistered event id.
        let mut event_wait = [0u8; 16];
        write_u32(&mut event_wait, 0, 0).unwrap();
        write_u32(&mut event_wait, 4, 0).unwrap();
        write_u32(&mut event_wait, 8, 50_000).unwrap();
        write_u32(&mut event_wait, 12, 7).unwrap();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT, &event_wait, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );

        let event_id = 7u32;
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_REGISTER,
                &event_id.to_le_bytes(), &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT, &event_wait, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, event_id), Some(true));
    }

    #[test]
    fn nvhost_ctrl_user_event_lifecycle_is_bounded_and_per_fd() {
        let mut manager = NvDrvManager::new();
        let ctrl_fd = manager.open(NvDrvDevice::NvHostCtrl).unwrap();
        let other_ctrl_fd = manager.open(NvDrvDevice::NvHostCtrl).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let event_id = 7u32;
        let event_payload = event_id.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_SIGNAL, &event_payload, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
            "an unregistered user event must not be signaled",
        );
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_REGISTER, &event_payload, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, event_id), Some(false));
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_REGISTER, &event_payload, &mut memory_api,
            ).result,
            NvResultCode::Busy,
            "duplicate registration must not silently reset the event",
        );

        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_SIGNAL, &event_payload, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, event_id), Some(true));
        assert_eq!(
            manager.ctrl_user_event_state(other_ctrl_fd, event_id),
            None,
            "user event ids are scoped to the owning control fd",
        );

        let other_event_id = 9u32;
        let other_event_payload = other_event_id.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_REGISTER, &other_event_payload, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        let kill_mask = ((1u64 << event_id) | (1u64 << other_event_id)).to_le_bytes();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_KILL, &kill_mask, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, event_id), None);
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, other_event_id), None);

        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_REGISTER, &event_payload, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_UNREGISTER, &event_payload, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_UNREGISTER, &event_payload, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );

        let invalid_event_id = (MAX_NVHOST_USER_EVENTS as u32).to_le_bytes();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_REGISTER, &invalid_event_id, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );

        let empty_fifo_result = manager.ioctl(
            ctrl_fd,
            NVHOST_IOCTL_CTRL_GET_MAX_EVENT_FIFO_CHANNEL,
            &[0u8; 4],
            &mut memory_api,
        );
        assert_eq!(empty_fifo_result.result, NvResultCode::Success);
        assert_eq!(read_u32(&empty_fifo_result.output, 0), Ok(0));
    }

    #[test]
    fn nvhost_ctrl_event_wait_returns_timeout_with_queryable_event_until_fence_completes() {
        let mut manager = NvDrvManager::new();
        let ctrl_fd = manager.open(NvDrvDevice::NvHostCtrl).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let mut poll = [0u8; 16];
        write_u32(&mut poll, 0, 3).unwrap();
        write_u32(&mut poll, 4, 2).unwrap();
        write_u32(&mut poll, 8, 0).unwrap();
        write_u32(&mut poll, 12, 0).unwrap();
        let polled = manager.ioctl(
            ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT, &poll, &mut memory_api,
        );
        assert_eq!(polled.result, NvResultCode::Timeout);
        assert_eq!(polled.output.len(), 16);
        assert_eq!(read_u32(&polled.output, 12), Ok(0));
        assert_eq!(
            manager.ctrl_user_event_state(ctrl_fd, 0),
            None,
            "zero-timeout polling must not allocate a query event",
        );

        let event_id = 11u32;
        let registration = event_id.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                ctrl_fd,
                NVHOST_IOCTL_CTRL_EVENT_REGISTER,
                &registration,
                &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        let mut wait = [0u8; 16];
        write_u32(&mut wait, 0, 3).unwrap();
        write_u32(&mut wait, 4, 2).unwrap();
        write_u32(&mut wait, 8, u32::MAX).unwrap();
        write_u32(&mut wait, 12, 11).unwrap();
        let pending = manager.ioctl(
            ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT, &wait, &mut memory_api,
        );
        assert_eq!(pending.result, NvResultCode::Timeout);
        assert_eq!(pending.output.len(), 16);
        assert_eq!(read_u32(&pending.output, 12), Ok(11));
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, 11), Some(false));

        // Event id zero is the legacy allocation hint. It must allocate a
        // different free slot when another caller already owns its slot.
        write_u32(&mut wait, 0, 4).unwrap();
        write_u32(&mut wait, 4, 1).unwrap();
        write_u32(&mut wait, 12, 0).unwrap();
        let pending_auto = manager.ioctl(
            ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT, &wait, &mut memory_api,
        );
        assert_eq!(pending_auto.result, NvResultCode::Timeout);
        assert_eq!(read_u32(&pending_auto.output, 12), Ok(0));
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, 0), Some(false));
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, 11), Some(false));

        manager.syncpoints.reserve_increment(3, 0x501).unwrap();
        manager.syncpoints.reserve_increment(3, 0x502).unwrap();
        manager.syncpoints.reserve_increment(4, 0x503).unwrap();
        assert_eq!(manager.syncpoint_read(3), Ok(0));
        assert_eq!(manager.syncpoint_read_max(3), Ok(2));
        assert_eq!(manager.complete_gpu_submission(0x501).unwrap(),
            vec![NvHostFence { id: 3, value: 1 }]);
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, 11), Some(false));
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, 0), Some(false));
        assert_eq!(manager.complete_gpu_submission(0x502).unwrap(),
            vec![NvHostFence { id: 3, value: 2 }]);
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, 11), Some(true));
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, 0), Some(false));
        assert_eq!(manager.complete_gpu_submission(0x503).unwrap(),
            vec![NvHostFence { id: 4, value: 1 }]);
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, 0), Some(true));

        let completed_event_id = 12u32;
        let completed_registration = completed_event_id.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_REGISTER,
                &completed_registration, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        let mut completed = [0u8; 16];
        write_u32(&mut completed, 0, 3).unwrap();
        write_u32(&mut completed, 4, 1).unwrap();
        write_u32(&mut completed, 12, completed_event_id).unwrap();
        let reached = manager.ioctl(
            ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT, &completed, &mut memory_api,
        );
        assert_eq!(reached.result, NvResultCode::Success);
        assert_eq!(read_u32(&reached.output, 12), Ok(completed_event_id));
        assert_eq!(
            manager.ctrl_user_event_state(ctrl_fd, completed_event_id),
            Some(true),
            "a supplied registered event is signaled when its threshold is already reached",
        );

        let mut invalid = completed;
        write_u32(&mut invalid, 0,
            crate::nvhost_syncpoint::MAX_NVHOST_SYNCPOINTS as u32).unwrap();
        assert_eq!(
            manager.ioctl(ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT, &invalid, &mut memory_api).result,
            NvResultCode::BadValue,
        );
        write_u32(&mut invalid, 0, 3).unwrap();
        write_u32(&mut invalid, 12, MAX_NVHOST_USER_EVENTS as u32).unwrap();
        assert_eq!(
            manager.ioctl(ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT, &invalid, &mut memory_api).result,
            NvResultCode::BadValue,
        );
    }

    #[test]
    fn nvhost_ctrl_event_wait_async_signals_only_after_syncpoint_threshold() {
        let mut manager = NvDrvManager::new();
        let ctrl_fd = manager.open(NvDrvDevice::NvHostCtrl).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();
        let event_id = 5u32;
        let register = event_id.to_le_bytes();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_REGISTER, &register, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        let mut wait_async = [0u8; 16];
        write_u32(&mut wait_async, 0, 2).unwrap();
        write_u32(&mut wait_async, 4, 1).unwrap();
        write_u32(&mut wait_async, 8, u32::MAX).unwrap();
        write_u32(&mut wait_async, 12, event_id).unwrap();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC, &wait_async, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, event_id), Some(false));

        // An invalid syncpoint must not replace the existing wait or signal it.
        let mut invalid_wait = wait_async;
        write_u32(&mut invalid_wait, 0, crate::nvhost_syncpoint::MAX_NVHOST_SYNCPOINTS as u32).unwrap();
        assert_eq!(
            manager.ioctl(
                ctrl_fd, NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC, &invalid_wait, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, event_id), Some(false));

        // Reserve, then complete the same syncpoint fence that Vulkan retires.
        manager.syncpoints.reserve_increment(2, 0xABCD).unwrap();
        assert_eq!(manager.syncpoint_read(2), Ok(0));
        assert_eq!(manager.syncpoint_read_max(2), Ok(1));
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, event_id), Some(false));
        let completed = manager.complete_gpu_submission(0xABCD).unwrap();
        assert_eq!(completed, vec![NvHostFence { id: 2, value: 1 }]);
        assert_eq!(manager.syncpoint_read(2), Ok(1));
        assert_eq!(manager.ctrl_user_event_state(ctrl_fd, event_id), Some(true));
    }

    #[test]
    fn nvhost_as_gpu_map_buffer_ex_accepts_only_zeroed_unknown_tail() {
        const GUEST_ADDRESS: u64 = 0x60_000;
        const OBJECT_SIZE: u32 = (PAGE_SIZE * 32) as u32;
        let mut manager = NvDrvManager::new();
        let nvmap_fd = manager.open(NvDrvDevice::NvMap).unwrap();
        let as_fd = manager.open(NvDrvDevice::NvHostAsGpu).unwrap();
        let memory_handle = manager.nvmap.create(OBJECT_SIZE).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let mut allocate = [0u8; 32];
        write_u32(&mut allocate, 0, memory_handle).unwrap();
        write_u32(&mut allocate, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        write_u64(&mut allocate, 24, GUEST_ADDRESS).unwrap();
        assert_eq!(
            manager.ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &allocate, &mut memory_api).result,
            NvResultCode::Success,
        );

        let mut initialize = [0u8; 40];
        write_u32(&mut initialize, 0, DEFAULT_BIG_PAGE_SIZE).unwrap();
        write_u64(&mut initialize, 16, 0x1000_0000).unwrap();
        write_u64(&mut initialize, 24, 0x3000_0000).unwrap();
        write_u64(&mut initialize, 32, 0x2000_0000).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX, &initialize, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        let mut map = [0u8; 56];
        write_u32(&mut map, 8, memory_handle).unwrap();
        write_u64(&mut map, 24, u64::from(DEFAULT_SMALL_PAGE_SIZE)).unwrap();
        let mapped = manager.ioctl(
            as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map, &mut memory_api,
        );
        assert_eq!(mapped.result, NvResultCode::Success);
        assert_eq!(mapped.output.len(), 56);
        assert_eq!(read_u32(&mapped.output, 12), Ok(DEFAULT_SMALL_PAGE_SIZE));
        assert_eq!(read_u64(&mapped.output, 32), Ok(0x8000_0000));
        assert_eq!(manager.mapping_count(), 1);

        let mut unmap = [0u8; 8];
        write_u64(&mut unmap, 0, 0x8000_0000).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_UNMAP_BUFFER, &unmap, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        // A caller may request the selected page size explicitly as well.
        write_u32(&mut map, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        let explicit_page_size = manager.ioctl(
            as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map, &mut memory_api,
        );
        assert_eq!(explicit_page_size.result, NvResultCode::Success);
        assert_eq!(
            read_u32(&explicit_page_size.output, 12),
            Ok(DEFAULT_SMALL_PAGE_SIZE),
        );
        let mut explicit_unmap = [0u8; 8];
        write_u64(
            &mut explicit_unmap,
            0,
            read_u64(&explicit_page_size.output, 32).unwrap(),
        ).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_UNMAP_BUFFER, &explicit_unmap, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        // GPU page-size selection is independent of NvMap's 4 KiB allocation
        // alignment. A 128 KiB-aligned backing can use the configured GM20B
        // big-page region while the NvMap object itself retains 4 KiB alignment.
        let mut big_page_map = [0u8; 56];
        write_u32(&mut big_page_map, 8, memory_handle).unwrap();
        write_u32(&mut big_page_map, 12, DEFAULT_BIG_PAGE_SIZE).unwrap();
        write_u64(&mut big_page_map, 24, u64::from(DEFAULT_BIG_PAGE_SIZE)).unwrap();
        let big_page_mapping = manager.ioctl(
            as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &big_page_map, &mut memory_api,
        );
        assert_eq!(big_page_mapping.result, NvResultCode::Success);
        assert_eq!(
            read_u32(&big_page_mapping.output, 12),
            Ok(DEFAULT_BIG_PAGE_SIZE),
        );
        let mut big_page_unmap = [0u8; 8];
        write_u64(
            &mut big_page_unmap,
            0,
            read_u64(&big_page_mapping.output, 32).unwrap(),
        ).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_UNMAP_BUFFER, &big_page_unmap, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        // A zero page_size with FIXED_OFFSET inherits the page size of the
        // region containing that VA instead of incorrectly falling back to 4 KiB.
        let mut fixed_big_page_map = [0u8; 56];
        write_u32(&mut fixed_big_page_map, 0, NVGPU_AS_FLAG_FIXED_OFFSET).unwrap();
        write_u32(&mut fixed_big_page_map, 8, memory_handle).unwrap();
        write_u64(
            &mut fixed_big_page_map,
            24,
            u64::from(DEFAULT_BIG_PAGE_SIZE),
        ).unwrap();
        write_u64(&mut fixed_big_page_map, 32, 0x2000_0000).unwrap();
        let fixed_big_page_mapping = manager.ioctl(
            as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &fixed_big_page_map, &mut memory_api,
        );
        assert_eq!(fixed_big_page_mapping.result, NvResultCode::Success);
        assert_eq!(
            read_u32(&fixed_big_page_mapping.output, 12),
            Ok(DEFAULT_BIG_PAGE_SIZE),
        );
        assert_eq!(
            read_u64(&fixed_big_page_mapping.output, 32),
            Ok(0x2000_0000),
        );
        let mut fixed_big_page_unmap = [0u8; 8];
        write_u64(&mut fixed_big_page_unmap, 0, 0x2000_0000).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_UNMAP_BUFFER, &fixed_big_page_unmap, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        // The 40-byte legacy Linux-compatible command also supports ordinary
        // mapping when the distinct 0x100 MODIFY flag is absent.
        let mut legacy_ex_map = [0u8; 40];
        write_u32(&mut legacy_ex_map, 8, memory_handle).unwrap();
        write_u32(&mut legacy_ex_map, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        write_u64(&mut legacy_ex_map, 24, u64::from(DEFAULT_SMALL_PAGE_SIZE)).unwrap();
        write_u64(&mut legacy_ex_map, 32, u64::from(DEFAULT_SMALL_PAGE_SIZE)).unwrap();
        let legacy_ex_mapping = manager.ioctl(
            as_fd, NVGPU_AS_IOCTL_MODIFY, &legacy_ex_map, &mut memory_api,
        );
        assert_eq!(legacy_ex_mapping.result, NvResultCode::Success);
        let mut legacy_ex_unmap = [0u8; 8];
        write_u64(
            &mut legacy_ex_unmap,
            0,
            read_u64(&legacy_ex_mapping.output, 32).unwrap(),
        ).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_UNMAP_BUFFER, &legacy_ex_unmap, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        // Unsupported explicit page sizes fail before publishing a mapping.
        write_u32(&mut map, 12, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map, &mut memory_api,
            ).result,
            NvResultCode::InvalidSize,
        );
        assert_eq!(manager.mapping_count(), 0);
        write_u32(&mut map, 12, 0).unwrap();

        // A 40-byte MODIFY uses flag 0x100, no NvMap handle and no page-size
        // request. The mapped-range kind/compression transition is deliberately
        // unsupported until Tegra kind/comptag metadata is implemented.
        let mut base_map = [0u8; 56];
        write_u32(&mut base_map, 8, memory_handle).unwrap();
        write_u64(&mut base_map, 24, u64::from(DEFAULT_SMALL_PAGE_SIZE)).unwrap();
        let base_mapping = manager.ioctl(
            as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &base_map, &mut memory_api,
        );
        assert_eq!(base_mapping.result, NvResultCode::Success);
        let mapped_gpu_va = read_u64(&base_mapping.output, 32).unwrap();

        let mut modify = [0u8; 40];
        write_u32(&mut modify, 0, NVGPU_AS_FLAG_MODIFY).unwrap();
        write_u32(&mut modify, 4, 0).unwrap();
        write_u64(&mut modify, 24, u64::from(DEFAULT_SMALL_PAGE_SIZE)).unwrap();
        write_u64(&mut modify, 32, mapped_gpu_va).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_MODIFY, &modify, &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );
        assert_eq!(manager.mapping_count(), 1);

        let mut modify_unmap = [0u8; 8];
        write_u64(&mut modify_unmap, 0, mapped_gpu_va).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_UNMAP_BUFFER, &modify_unmap, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );
        assert_eq!(manager.mapping_count(), 0);

        // The Switch-only extended fields remain fail-closed until characterized.
        write_u64(&mut map, 40, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map, &mut memory_api,
            ).result,
            NvResultCode::NotSupported,
        );
        write_u64(&mut map, 40, 0).unwrap();
        write_u32(&mut map, 52, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );
    }

    #[test]
    fn legacy_map_buffer_maps_full_nvmap_object_and_reclaims_it_on_unmap() {
        const GUEST_ADDRESS: u64 = 0x40_000;
        const GPU_ADDRESS: u64 = 0x8000_0000;
        const OBJECT_SIZE: u32 = (PAGE_SIZE * 2) as u32;

        let mut manager = NvDrvManager::new();
        let nvmap_fd = manager.open(NvDrvDevice::NvMap).unwrap();
        let address_space_fd = manager.open(NvDrvDevice::NvHostAsGpu).unwrap();
        let memory_handle = manager.nvmap.create(OBJECT_SIZE).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();

        let mut allocate = [0u8; 32];
        write_u32(&mut allocate, 0, memory_handle).unwrap();
        write_u32(&mut allocate, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        write_u64(&mut allocate, 24, GUEST_ADDRESS).unwrap();
        let allocated = manager.ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &allocate, &mut memory_api);
        assert_eq!(allocated.result, NvResultCode::Success);
        let identity = memory_api.registered[0];

        let mut map = [0u8; 24];
        write_u32(&mut map, 8, memory_handle).unwrap();
        write_u64(&mut map, 16, u64::from(DEFAULT_SMALL_PAGE_SIZE)).unwrap();

        let mut invalid_reserved0 = map;
        write_u32(&mut invalid_reserved0, 4, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                address_space_fd, NVGPU_AS_IOCTL_MAP_BUFFER, &invalid_reserved0, &mut memory_api,
            ).result,
            NvResultCode::BadValue,
        );
        // Mapping requires the guest NvHost address space to be initialized.
        let mut initialize = [0u8; 40];
        write_u32(&mut initialize, 0, DEFAULT_BIG_PAGE_SIZE).unwrap();
        write_u64(&mut initialize, 16, 0x1000_0000).unwrap();
        write_u64(&mut initialize, 24, 0x3000_0000).unwrap();
        write_u64(&mut initialize, 32, 0x2000_0000).unwrap();
        assert_eq!(
            manager.ioctl(
                address_space_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX, &initialize, &mut memory_api,
            ).result,
            NvResultCode::Success,
        );

        let mut invalid_page_size = map;
        write_u32(&mut invalid_page_size, 12, 1).unwrap();
        assert_eq!(
            manager.ioctl(
                address_space_fd, NVGPU_AS_IOCTL_MAP_BUFFER, &invalid_page_size, &mut memory_api,
            ).result,
            NvResultCode::InvalidSize,
        );

        let mut map_with_page_size = map;
        write_u32(&mut map_with_page_size, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        let mapped = manager.ioctl(
            address_space_fd, NVGPU_AS_IOCTL_MAP_BUFFER, &map_with_page_size, &mut memory_api,
        );
        assert_eq!(mapped.result, NvResultCode::Success);
        assert_eq!(mapped.output.len(), 24);
        assert_eq!(read_u32(&mapped.output, 12), Ok(DEFAULT_SMALL_PAGE_SIZE));
        assert_eq!(read_u64(&mapped.output, 16), Ok(GPU_ADDRESS));
        assert_eq!(
            memory_api.mapped,
            vec![(identity, 0, u64::from(OBJECT_SIZE), GPU_ADDRESS)],
        );
        assert_eq!(manager.mapping_count(), 1);

        let mut unmap = [0u8; 8];
        write_u64(&mut unmap, 0, GPU_ADDRESS).unwrap();
        let unmapped = manager.ioctl(
            address_space_fd, NVGPU_AS_IOCTL_UNMAP_BUFFER, &unmap, &mut memory_api,
        );
        assert_eq!(unmapped.result, NvResultCode::Success);
        assert_eq!(memory_api.unmapped, vec![GPU_ADDRESS]);
        assert_eq!(manager.mapping_count(), 0);

        let mut free = [0u8; 24];
        write_u32(&mut free, 0, memory_handle).unwrap();
        let freed = manager.ioctl(nvmap_fd, NVMAP_IOC_FREE, &free, &mut memory_api);
        assert_eq!(freed.result, NvResultCode::Success);
        assert_eq!(memory_api.unregistered, vec![identity]);
    }

    #[test]
    fn map_shared_memory_binds_transfer_memory_and_reclaims_nvmap_identity() {
        let mut guest_memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        guest_memory.map(0x40_000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(guest_memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let transfer_handle = process.create_transfer_memory(
            0x40_000, PAGE_SIZE as u64, 0,
        ).unwrap();
        let transfer = process.transfer_memory_info(transfer_handle).unwrap();

        let mut manager = NvDrvManager::new();
        let nvmap_fd = manager.open(NvDrvDevice::NvMap).unwrap();
        let handle = manager.nvmap.create(PAGE_SIZE as u32).unwrap();
        let mut memory_api = TestNvDrvMemoryApi::default();
        manager.map_shared_memory(nvmap_fd, handle, transfer, &mut memory_api).unwrap();
        assert!(manager.nvmap_handle_is_allocated(handle));
        assert_eq!(memory_api.registered.len(), 1);
        assert_eq!(memory_api.registered[0].memory_handle, handle);
        assert_eq!(
            manager.map_shared_memory(nvmap_fd, handle, transfer, &mut memory_api),
            Err(NvDrvError::AlreadyAllocated),
        );

        let ctrl_fd = manager.open(NvDrvDevice::NvHostCtrl).unwrap();
        let wrong_fd_handle = manager.nvmap.create(PAGE_SIZE as u32).unwrap();
        assert_eq!(
            manager.map_shared_memory(ctrl_fd, wrong_fd_handle, transfer, &mut memory_api),
            Err(NvDrvError::InvalidState),
        );

        let undersized_handle = manager.nvmap.create((PAGE_SIZE * 2) as u32).unwrap();
        assert_eq!(
            manager.map_shared_memory(nvmap_fd, undersized_handle, transfer, &mut memory_api),
            Err(NvDrvError::InvalidSize),
        );
        assert!(!manager.nvmap_handle_is_allocated(undersized_handle));

        let mut free = [0u8; 24];
        write_u32(&mut free, 0, handle).unwrap();
        manager.nvmap.free(&free, &mut memory_api).unwrap();
        assert!(!manager.nvmap_handle_is_allocated(handle));
        assert_eq!(memory_api.unregistered, memory_api.registered);
    }

    #[test]
    fn initialization_retains_exact_transfer_memory_and_rejects_retargeting() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let handle = process.create_transfer_memory(0x40_000, PAGE_SIZE as u64, 3).unwrap();
        let transfer = process.transfer_memory_info(handle).unwrap();

        let mut manager = NvDrvManager::new();
        manager.initialize(0x44, transfer, PAGE_SIZE as u32).unwrap();
        assert_eq!(manager.status().len(), 0x10);
        assert_eq!(manager.set_aruid(0x44), Ok(()));
        assert_eq!(manager.set_aruid(0x45), Err(NvDrvError::Busy));
        manager.finish_initialize(1);
        assert!(manager.graphics_firmware_memory_margin_enabled());
        manager.finish_initialize(0);
        assert!(!manager.graphics_firmware_memory_margin_enabled());
        let ctrl_fd = manager.open(NvDrvDevice::NvHostCtrl).unwrap();
        assert_eq!(manager.device_for_fd(ctrl_fd), Some(NvDrvDevice::NvHostCtrl));
        assert_eq!(manager.device_for_fd(u32::MAX), None);
        assert_eq!(manager.initialization(), Some(NvDrvInitialization {
            process_id: 0x44,
            transfer_memory: transfer,
            requested_size: PAGE_SIZE as u32,
        }));
        assert_eq!(manager.initialize(0x44, transfer, PAGE_SIZE as u32), Ok(()));
        let different = GuestTransferMemoryInfo { object_id: transfer.object_id + 1, ..transfer };
        assert_eq!(manager.initialize(0x44, different, PAGE_SIZE as u32), Err(NvDrvError::Busy));
        assert_eq!(manager.initialize(0x44, transfer, (PAGE_SIZE * 2) as u32), Err(NvDrvError::InvalidSize));
    }
}

pub fn abi_self_check() -> bool {
    DEFAULT_SMALL_PAGE_SIZE == 0x1000
        && NVMAP_IOC_CREATE == 0xC008_0101
        && NVMAP_IOC_ALLOC == 0xC020_0104
        && NVMAP_IOC_FREE == 0xC018_0105
        && NVGPU_AS_IOCTL_ALLOC_AS_EX == 0x4028_4109
        && NVGPU_AS_IOCTL_MAP_BUFFER == 0xC018_4104
        && NVHOST_CTRL_GPU_ZCULL_GET_CTX_SIZE == 0x8004_4701
        && NVHOST_CTRL_GPU_ZCULL_GET_INFO == 0x8028_4702
        && NVHOST_CTRL_GPU_GET_ACTIVE_SLOT_MASK == 0x8008_4714
        && NVHOST_CTRL_GPU_PMU_GET_LOAD == 0x8004_4715
        && NVHOST_CTRL_GPU_GET_GPU_TIME == 0xC010_471C
        && NVHOST_IOCTL_CTRL_MODULE_MUTEX == 0x4008_0017
        && NVHOST_IOCTL_CTRL_MODULE_REGRDWR == 0xC018_0018
        && MAX_NVHOST_MODULE_MUTEXES == 64
        && NVHOST_CTRL_GPU_GET_CHARACTERISTICS == 0xC0B0_4705
        && NVHOST_CTRL_GPU_GET_TPC_MASKS == 0xC018_4706
        && GM20B_GPU_CHARACTERISTICS_SIZE == 0xA0
        && GM20B_GPU_TPC_MASKS == 0x3
        && DEFAULT_BIG_PAGE_SIZE == 0x2_0000
        && GM20B_AVAILABLE_BIG_PAGE_SIZES == 0x3_0000
        && NVGPU_AS_IOCTL_MODIFY == 0xC028_4106
        && NVGPU_AS_FLAG_MODIFY == 0x100
        && NVGPU_AS_IOCTL_MAP_BUFFER_EX == 0xC038_410A
        && MAX_NV_MAP_OBJECTS == 65_536
        && MAX_NV_GPU_MAPPINGS == 65_536
        && MAX_NVDRV_OPEN_FILES == 256
        && NVGPU_IOCTL_CHANNEL_ENABLE == 0x0000_480E
        && NVGPU_IOCTL_CHANNEL_DISABLE == 0x0000_480F
        && NVGPU_IOCTL_CHANNEL_PREEMPT == 0x0000_4810
        && NVGPU_IOCTL_CHANNEL_FORCE_RESET == 0x0000_4811
        && NVGPU_IOCTL_CHANNEL_ZCULL_BIND == 0xC010_480B
        && NVGPU_IOCTL_CHANNEL_SET_TIMESLICE == 0xC004_481D
        && NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER == 0xC018_480C
        && NVGPU_IOCTL_CHANNEL_EVENT_ID_CONTROL == 0x4008_4812
        && NVGPU_IOCTL_CHANNEL_SET_PRIORITY == 0x4004_480D
        && NVGPU_IOCTL_CHANNEL_SET_SUBMIT_TIMEOUT == 0x4004_0007
        && NVGPU_IOCTL_CHANNEL_SET_USER_DATA == 0x4008_4714
        && NVGPU_IOCTL_CHANNEL_GET_USER_DATA == 0x8008_4715
        && NVGPU_IOCTL_CHANNEL_GET_ERROR_INFO == 0x8080_4816
        && NVGPU_IOCTL_CHANNEL_GET_ERROR_NOTIFICATION == 0xC010_4817
        && NVGPU_CHANNEL_ERROR_INFO_SIZE == 128
        && NVGPU_CHANNEL_ERROR_NOTIFICATION_SIZE == 16
        && NVHOST_IOCTL_CTRL_EVENT_REGISTER == 0xC004_001F
        && NVHOST_IOCTL_CTRL_EVENT_UNREGISTER == 0xC004_0020
        && NVHOST_IOCTL_CTRL_EVENT_SIGNAL == 0xC004_001C
        && NVHOST_IOCTL_CTRL_EVENT_KILL == 0x4008_0021
        && NVHOST_IOCTL_CTRL_EVENT_WAIT == 0xC010_001D
        && NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC == 0xC010_001E
        && NVHOST_IOCTL_CTRL_GET_MAX_EVENT_FIFO_CHANNEL == 0xC004_0022
        && NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO_EX2 == 0xC020_481A
        && NVGPU_IOCTL_CHANNEL_ALLOC_OBJ_CTX == 0xC010_4809
        && NVGPU_IOCTL_CHANNEL_GET_SYNCPOINT == 0xC008_0002
        && NVGPU_IOCTL_CHANNEL_GET_WAITBASE == 0xC008_0003
        && NVGPU_IOCTL_CHANNEL_GET_MODMUTEX == 0xC008_0004
        && NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO == 0xC018_4808
        && NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO_RETRY == 0xC000_4819
        && NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2 == 0xC018_481B
        && NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2_RETRY == 0xC018_481C
        && MAX_NVHOST_GPFIFO_ENTRIES == 1024
        && MAX_NVHOST_GPFIFO_INLINE_BYTES == 8192
        && DEFAULT_SMALL_PAGE_SIZE == PAGE_SIZE as u32
}

fn align_up_u64(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 { return None; }
    let remainder = value % alignment;
    if remainder == 0 { Some(value) } else { value.checked_add(alignment - remainder) }
}

fn monotonic_gpu_timestamp_ns() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos()
        .min(u128::from(u64::MAX)) as u64
}

fn try_clone_input(input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
    let mut output = Vec::new();
    output.try_reserve_exact(input.len())
        .map_err(|_| NvDrvError::AllocationFailure)?;
    output.extend_from_slice(input);
    Ok(output)
}

fn ioctl_fixed_output(input: &[u8], expected: usize) -> Result<Vec<u8>, NvDrvError> {
    if input.is_empty() {
        let mut output = Vec::new();
        output.try_reserve_exact(expected).map_err(|_| NvDrvError::AllocationFailure)?;
        output.resize(expected, 0);
        Ok(output)
    } else {
        require_len(input, expected)?;
        try_clone_input(input)
    }
}

fn require_len(input: &[u8], expected: usize) -> Result<(), NvDrvError> {
    if input.len() == expected { Ok(()) } else { Err(NvDrvError::InvalidInputLength) }
}

fn read_u32(input: &[u8], offset: usize) -> Result<u32, NvDrvError> {
    let bytes = input.get(offset..offset.checked_add(4).ok_or(NvDrvError::InvalidInputLength)?)
        .ok_or(NvDrvError::InvalidInputLength)?;
    Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| NvDrvError::InvalidInputLength)?))
}

fn read_u64(input: &[u8], offset: usize) -> Result<u64, NvDrvError> {
    let bytes = input.get(offset..offset.checked_add(8).ok_or(NvDrvError::InvalidInputLength)?)
        .ok_or(NvDrvError::InvalidInputLength)?;
    Ok(u64::from_le_bytes(bytes.try_into().map_err(|_| NvDrvError::InvalidInputLength)?))
}

fn read_i64(input: &[u8], offset: usize) -> Result<i64, NvDrvError> {
    let bytes = input.get(offset..offset.checked_add(8).ok_or(NvDrvError::InvalidInputLength)?)
        .ok_or(NvDrvError::InvalidInputLength)?;
    Ok(i64::from_le_bytes(bytes.try_into().map_err(|_| NvDrvError::InvalidInputLength)?))
}

fn write_u32(output: &mut [u8], offset: usize, value: u32) -> Result<(), NvDrvError> {
    let bytes = output.get_mut(offset..offset.checked_add(4).ok_or(NvDrvError::InvalidInputLength)?)
        .ok_or(NvDrvError::InvalidInputLength)?;
    bytes.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn write_u64(output: &mut [u8], offset: usize, value: u64) -> Result<(), NvDrvError> {
    let bytes = output.get_mut(offset..offset.checked_add(8).ok_or(NvDrvError::InvalidInputLength)?)
        .ok_or(NvDrvError::InvalidInputLength)?;
    bytes.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn encode_va_region(output: &mut [u8], offset: usize, region: VaRegion)
    -> Result<(), NvDrvError> {
    write_u64(output, offset, region.base)?;
    write_u32(output, offset + 8, region.page_size)?;
    write_u32(output, offset + 12, 0)?;
    write_u64(output, offset + 16, region.pages)?;
    Ok(())
}

