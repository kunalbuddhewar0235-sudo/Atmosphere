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
    NVGPU_SUBMIT_GPFIFO_SUPPORTED_FLAGS, NVHOST_IOCTL_CTRL_SYNCPT_INCR,
    NVHOST_IOCTL_CTRL_SYNCPT_READ, NVHOST_IOCTL_CTRL_SYNCPT_READ_MAX,
    NVHOST_IOCTL_CTRL_SYNCPT_WAIT, NVHOST_IOCTL_CTRL_SYNCPT_WAITEX,
};
use crate::parallel_runtime_contracts::ResourceAccess;
use core::convert::TryFrom;

pub const DEFAULT_SMALL_PAGE_SIZE: u32 = 0x1000;
pub const DEFAULT_BIG_PAGE_SIZE: u32 = 0x1_0000;
pub const MAX_NV_MAP_OBJECTS: usize = 65_536;
pub const MAX_NV_GPU_MAPPINGS: usize = 65_536;
pub const MAX_NVDRV_OPEN_FILES: usize = 256;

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
pub const NVGPU_AS_IOCTL_MAP_BUFFER_EX: u32 = 0xC028_4106;
pub const NVGPU_AS_IOCTL_GET_VA_REGIONS: u32 = 0xC040_4108;
pub const NVGPU_AS_IOCTL_ALLOC_AS_EX: u32 = 0x4028_4109;

/// Switch /dev/nvhost-gpu channel ioctls.
pub const NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD: u32 = 0x4004_4801;
pub const NVGPU_IOCTL_CHANNEL_SET_TIMEOUT: u32 = 0x4004_4803;
pub const NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO: u32 = 0x4008_4805;
pub const NVGPU_IOCTL_CHANNEL_ALLOC_OBJ_CTX: u32 = 0xC010_4809;
pub const NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER: u32 = 0xC018_480C;
pub const NVGPU_IOCTL_CHANNEL_SET_PRIORITY: u32 = 0x4004_480D;
pub const NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO_EX2: u32 = 0xC020_481A;
pub const NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2: u32 = 0xC018_481B;
pub const MAX_NVHOST_GPFIFO_ENTRIES: usize = 0x800;
pub const MAX_NVHOST_GPFIFO_INLINE_BYTES: usize = MAX_NVHOST_GPFIFO_ENTRIES * 8;
pub const MAX_NVHOST_SUBMISSION_WORDS: usize = MAX_PUSHBUFFER_WORDS;
pub const NVGPU_GPFIFO_ENTRY_NOT_MAIN: u32 = 1 << 9;
pub const NVGPU_GPFIFO_ENTRY_NO_PREFETCH: u32 = 1 << 31;
pub const NVGPU_GPFIFO_ENTRY_SIZE_SHIFT: u32 = 10;
pub const NVGPU_GPFIFO_ENTRY_SIZE_MASK: u32 = 0x001F_FFFF;
pub const NVGPU_CLASS_NUMBER_3D: u32 = 0xB197;
pub const NVGPU_CHANNEL_PRIORITY_LOW: u32 = 50;
pub const NVGPU_CHANNEL_PRIORITY_MEDIUM: u32 = 100;
pub const NVGPU_CHANNEL_PRIORITY_HIGH: u32 = 150;
pub const NVGPU_KICKOFF_PB_FLAGS_HW_FORMAT: u32 = 1 << 2;
pub const NVGPU_KICKOFF_PB_FLAGS_FENCE_INCR: u32 = 1 << 8;

pub const NVMAP_ALLOC_FLAG_READ_WRITE: u32 = 1;
pub const NVMAP_ALLOC_SUPPORTED_FLAGS: u32 =
    NVMAP_ALLOC_FLAG_READ_WRITE | NVMAP_ALLOC_FLAG_WAS_UNCACHED;
pub const NVMAP_ALLOC_FLAG_WAS_UNCACHED: u32 = 1 << 1;
pub const NVMAP_FREE_FLAG_WAS_UNCACHED: u32 = 1;

pub const NVGPU_AS_FLAG_FIXED_OFFSET: u32 = 1;
pub const NVGPU_AS_FLAG_CACHEABLE: u32 = 1 << 2;
pub const NVGPU_AS_MAP_SUPPORTED_FLAGS: u32 =
    NVGPU_AS_FLAG_FIXED_OFFSET | NVGPU_AS_FLAG_CACHEABLE;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum NvResultCode {
    Success = 0,
    NotImplemented = 1,
    NotSupported = 2,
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
    UncachedRequired,
    AllocationFailure,
    AddressSpace,
    IdentityMismatch,
    AlreadyAllocated,
    CounterExhausted,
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
            Self::Busy => NvResultCode::Busy,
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
            // Transfer-memory-backed NvMap allocations are not implemented;
            // do not invent a physical backing allocation for addr == 0.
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

        let mut output = input.to_vec();
        write_u32(&mut output, 12, align)?;
        Ok(output)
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
        let mut output = input.to_vec();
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
        let mut output = input.to_vec();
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

    fn identity_and_size(&self, handle: u32) -> Result<(GuestGpuMemoryObjectIdentity, u32, u32, u8), NvDrvError> {
        let object = self.objects.get(self.object_index_by_handle(handle)?)
            .ok_or(NvDrvError::InvalidHandle)?;
        if object.address == 0 || object.identity.is_none() {
            return Err(NvDrvError::InvalidState);
        }
        Ok((object.identity.unwrap(), object.size, object.align, object.kind))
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
        if big_page_size < DEFAULT_SMALL_PAGE_SIZE || !big_page_size.is_power_of_two() {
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
        Ok(input.to_vec())
    }

    fn get_va_regions(&self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 64)?;
        let small = self.small_region.ok_or(NvDrvError::InvalidState)?;
        let big = self.big_region.ok_or(NvDrvError::InvalidState)?;
        let mut output = input.to_vec();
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
        let mut output = input.to_vec();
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
        Ok(input.to_vec())
    }

    fn map_buffer_ex<M: NvDrvMemoryApi>(
        &mut self,
        input: &[u8],
        nvmap: &mut NvMapDevice,
        memory: &mut M,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 40)?;
        // Switch NVGPU_AS_IOCTL_MAP_BUFFER_EX carries a reserved word at
        // offset 12, not the Linux page_size in/out field.
        let flags = read_u32(input, 0)?;
        let kind = read_u32(input, 4)?;
        let memory_handle = read_u32(input, 8)?;
        let reserved = read_u32(input, 12)?;
        let buffer_offset_signed = read_i64(input, 16)?;
        let mapping_size_in = read_u64(input, 24)?;
        let fixed_offset_signed = read_i64(input, 32)?;
        if flags & !NVGPU_AS_MAP_SUPPORTED_FLAGS != 0 {
            return Err(NvDrvError::InvalidFlags);
        }
        if reserved != 0 {
            return Err(NvDrvError::InvalidPadding);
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
        let (identity, object_size, object_alignment, object_kind) =
            nvmap.identity_and_size(memory_handle)?;
        if kind != u32::MAX && kind != u32::from(object_kind) {
            return Err(NvDrvError::InvalidArgument);
        }
        let mapping_size = if mapping_size_in == 0 {
            u64::from(object_size)
        } else {
            mapping_size_in
        };
        // Switch's 40-byte MAP_BUFFER_EX structure has no page_size
        // parameter; page granularity follows the NvMap allocation alignment.
        let page_size = object_alignment;
        if page_size < DEFAULT_SMALL_PAGE_SIZE || !page_size.is_power_of_two()
            || mapping_size == 0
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
        let fixed = flags & NVGPU_AS_FLAG_FIXED_OFFSET != 0;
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
        let mut output = input.to_vec();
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
        Ok(input.to_vec())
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
        Ok(input.to_vec())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NvHostGpuDiagnostics {
    pub timeout: u32,
    pub gpfifo_capacity: usize,
    pub decoded_submission_count: u64,
    pub last_decode_report: Option<MaxwellCommandProcessorReport>,
}

#[derive(Default)]
struct NvHostGpuDevice {
    nvmap_fd: Option<u32>,
    timeout: u32,
    gpfifo_capacity: usize,
    gpfifo_fence: NvHostFence,
    next_object_context_id: u64,
    object_context_count: usize,
    error_notifier_enabled: bool,
    priority: Option<u32>,
    last_decode_report: Option<MaxwellCommandProcessorReport>,
    decoded_submission_count: u64,
}

impl NvHostGpuDevice {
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
        Ok(input.to_vec())
    }

    fn set_timeout(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 4)?;
        self.timeout = read_u32(input, 0)?;
        Ok(input.to_vec())
    }

    fn alloc_gpfifo(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 8)?;
        let entries = read_u32(input, 0)? as usize;
        let flags = read_u32(input, 4)?;
        if entries == 0 || entries > MAX_NVHOST_GPFIFO_ENTRIES {
            return Err(NvDrvError::InvalidSize);
        }
        if flags != 0 {
            return Err(NvDrvError::NotSupported);
        }
        if self.gpfifo_capacity != 0 {
            return Err(NvDrvError::AlreadyAllocated);
        }
        let output = try_copy_ioctl_reply(input)?;
        self.gpfifo_capacity = entries;
        Ok(output)
    }

    /// libnx nvIoctl ABI: AllocGpfifoEx2 has a 32-byte in/out structure and
    /// returns the current syncpoint-zero fence in the embedded output field.
    fn alloc_gpfifo_ex2(
        &mut self,
        input: &[u8],
        syncpoint_zero_max: u32,
    ) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 32)?;
        let entries = read_u32(input, 0)? as usize;
        let flags = read_u32(input, 4)?;
        if entries == 0 || entries > MAX_NVHOST_GPFIFO_ENTRIES {
            return Err(NvDrvError::InvalidSize);
        }
        if flags != 1
            || read_u32(input, 8)? != 0
            || read_u32(input, 20)? != 0
            || read_u32(input, 24)? != 0
            || read_u32(input, 28)? != 0
        {
            return Err(NvDrvError::InvalidFlags);
        }
        if self.gpfifo_capacity != 0 {
            return Err(NvDrvError::AlreadyAllocated);
        }
        let mut output = try_copy_ioctl_reply(input)?;
        write_u32(&mut output, 12, 0)?;
        write_u32(&mut output, 16, syncpoint_zero_max)?;
        self.gpfifo_capacity = entries;
        self.gpfifo_fence = NvHostFence { id: 0, value: syncpoint_zero_max };
        Ok(output)
    }

    /// Allocate the bounded Maxwell 3D object context used by libnx titles.
    fn alloc_obj_ctx(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 16)?;
        let class_num = read_u32(input, 0)?;
        let flags = read_u32(input, 4)?;
        if class_num != NVGPU_CLASS_NUMBER_3D {
            return Err(NvDrvError::NotSupported);
        }
        if flags != 0 {
            return Err(NvDrvError::InvalidFlags);
        }
        if self.object_context_count >= 64 {
            return Err(NvDrvError::AllocationFailure);
        }
        let object_id = if self.next_object_context_id == 0 {
            1
        } else {
            self.next_object_context_id
        };
        let next = object_id.checked_add(1).ok_or(NvDrvError::CounterExhausted)?;
        let mut output = try_copy_ioctl_reply(input)?;
        write_u64(&mut output, 8, object_id)?;
        self.next_object_context_id = next;
        self.object_context_count += 1;
        Ok(output)
    }

    fn set_error_notifier(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
        require_len(input, 24)?;
        if read_u64(input, 0)? != 0 || read_u64(input, 8)? != 0
            || read_u32(input, 20)? != 0
        {
            return Err(NvDrvError::InvalidPadding);
        }
        let enable = read_u32(input, 16)?;
        if enable > 1 {
            return Err(NvDrvError::InvalidArgument);
        }
        let output = try_copy_ioctl_reply(input)?;
        self.error_notifier_enabled = enable == 1;
        Ok(output)
    }

    fn set_priority(&mut self, input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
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
        let output = try_copy_ioctl_reply(input)?;
        self.priority = Some(priority);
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
        if !channel_is_bound || self.nvmap_fd.is_none() || self.gpfifo_capacity == 0 {
            return Err(NvDrvError::InvalidState);
        }
        let count = read_u32(input, 8)? as usize;
        let flags = read_u32(input, 12)?;
        let requested_fence_id = read_u32(input, 16)?;
        let requested_fence_value = read_u32(input, 20)?;
        if count == 0 || count > self.gpfifo_capacity || count > MAX_NVHOST_GPFIFO_ENTRIES {
            return Err(NvDrvError::InvalidSize);
        }
        // libnx's KickoffPB path uses HW_FORMAT (bit 2) and an increment
        // count in fence.value with FENCE_INCR (bit 8). The older SUBMIT_GPFIFO2
        // path uses the separate WAIT/GET flag pair. Do not conflate the ABIs.
        let kickoff_pb = flags
            & (NVGPU_KICKOFF_PB_FLAGS_HW_FORMAT | NVGPU_KICKOFF_PB_FLAGS_FENCE_INCR)
            != 0;
        let (fence_id, fence_increments) = if kickoff_pb {
            if flags & !(NVGPU_KICKOFF_PB_FLAGS_HW_FORMAT
                | NVGPU_KICKOFF_PB_FLAGS_FENCE_INCR) != 0
                || flags & NVGPU_KICKOFF_PB_FLAGS_HW_FORMAT == 0
                || requested_fence_id != 0
            {
                return Err(NvDrvError::NotSupported);
            }
            let increments = if flags & NVGPU_KICKOFF_PB_FLAGS_FENCE_INCR != 0 {
                if requested_fence_value == 0 {
                    return Err(NvDrvError::InvalidArgument);
                }
                requested_fence_value
            } else {
                if requested_fence_value != 0 {
                    return Err(NvDrvError::InvalidArgument);
                }
                0
            };
            (0, increments)
        } else {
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
            let increments = if flags & NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET != 0 {
                1
            } else {
                0
            };
            (requested_fence_id, increments)
        };
        if fence_increments != 0 {
            NvHostSyncpointTable::validate_id(fence_id)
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
            let (gpu_va, words) = decode_gpfifo_entry(entry0, entry1)?;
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
        if fence_increments != 0 {
            if !syncpoints.can_reserve_increments(fence_increments) {
                return Err(NvDrvError::AllocationFailure);
            }
            syncpoints.prepare_increments(fence_id, fence_increments)
                .map_err(|_| NvDrvError::AllocationFailure)?;
        }
        if !syncpoints.can_allocate_submission_id() {
            return Err(NvDrvError::CounterExhausted);
        }
        let next_submission_count = self.decoded_submission_count
            .checked_add(1).ok_or(NvDrvError::CounterExhausted)?;
        // Construct the ioctl reply before committing any guest command state.
        // Even this 24-byte reply may need heap storage; allocator exhaustion
        // must not publish a draw while losing its submission bookkeeping.
        let mut output = try_copy_ioctl_reply(input)?;
        let report = memory.process_maxwell_pushbuffer_segments(&segments)?;
        let submission_id = syncpoints
            .allocate_submission_id()
            .map_err(|_| NvDrvError::CounterExhausted)?;

        if fence_increments != 0 {
            // A single GPU submission can own multiple future syncpoint
            // increments. min_value is not advanced until its real GPU fence
            // has completed and complete_gpu_submission is called.
            let fence = syncpoints
                .reserve_increments(fence_id, submission_id, fence_increments)
                .map_err(|error| match error {
                    NvHostSyncpointError::InvalidSyncpointId => NvDrvError::InvalidArgument,
                    NvHostSyncpointError::LimitExceeded => NvDrvError::AllocationFailure,
                    NvHostSyncpointError::Busy | NvHostSyncpointError::Timeout => NvDrvError::Busy,
                    NvHostSyncpointError::SubmissionNotFound => NvDrvError::InvalidState,
                })?;
            write_u32(&mut output, 16, fence.id)?;
            write_u32(&mut output, 20, fence.value)?;
        }
        pending_submissions.push(submission_id);
        self.last_decode_report = Some(report);
        self.decoded_submission_count = next_submission_count;

        Ok(NvDrvReply::success(output))
    }
}

enum NvDrvOpenFile {
    NvMap { fd: u32 },
    NvHostAsGpu { fd: u32, device: NvHostAsGpuDevice },
    NvHostGpu { fd: u32, device: NvHostGpuDevice },
    NvHostCtrl { fd: u32 },
}

impl NvDrvOpenFile {
    fn fd(&self) -> u32 {
        match self {
            Self::NvMap { fd }
            | Self::NvHostAsGpu { fd, .. }
            | Self::NvHostGpu { fd, .. }
            | Self::NvHostCtrl { fd } => *fd,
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
    syncpoints: NvHostSyncpointTable,
    pending_submissions: Vec<u64>,
    /// Applet Resource User ID supplied by libnx SetClientPID (CMIF command 8).
    client_aruid: Option<u64>,
}

impl Default for NvDrvManager {
    fn default() -> Self {
        Self {
            nvmap: NvMapDevice::default(),
            files: Vec::new(),
            next_fd: 1,
            initialization: None,
            syncpoints: NvHostSyncpointTable::new(),
            pending_submissions: Vec::new(),
            client_aruid: None,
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

    /// Bind the NvDrv service to its applet resource identity. Repeating the
    /// same ARUID is idempotent; a conflicting value is rejected.
    pub fn set_client_aruid(&mut self, aruid: u64) -> Result<(), NvDrvError> {
        if aruid == 0 {
            return Err(NvDrvError::InvalidArgument);
        }
        match self.client_aruid {
            None => {
                self.client_aruid = Some(aruid);
                Ok(())
            }
            Some(existing) if existing == aruid => Ok(()),
            Some(_) => Err(NvDrvError::Busy),
        }
    }

    pub fn client_aruid(&self) -> Option<u64> {
        self.client_aruid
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
            NvDrvDevice::NvHostCtrl => NvDrvOpenFile::NvHostCtrl { fd },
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
        let syncpoint_zero_max = self.syncpoints.read_max(0).unwrap_or(0);
        let (nvmap, files, syncpoints) = (&mut self.nvmap, &mut self.files, &mut self.syncpoints);
        let result = match &mut files[index] {
            NvDrvOpenFile::NvMap { .. } =>
                Self::ioctl_nvmap(nvmap, raw_command, input, memory),
            NvDrvOpenFile::NvHostAsGpu { device, .. } =>
                Self::ioctl_nvhost_as_gpu(nvmap, device, raw_command, input, memory),
            NvDrvOpenFile::NvHostGpu { device, .. } =>
                Self::ioctl_nvhost_gpu(
                    device, raw_command, input, nvmap_fd_is_open, syncpoint_zero_max,
                ),
            NvDrvOpenFile::NvHostCtrl { .. } =>
                Self::ioctl_nvhost_ctrl(syncpoints, raw_command, input),
        };
        match result {
            Ok(output) => NvDrvReply::success(output),
            Err(error) => NvDrvReply::failure(error.result()),
        }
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
            NvDrvOpenFile::NvMap { .. } | NvDrvOpenFile::NvHostCtrl { .. } => {}
            NvDrvOpenFile::NvHostAsGpu { device, .. } => {
                device.close(nvmap, memory)?;
            }
            NvDrvOpenFile::NvHostGpu { .. } => {}
        }
        files.remove(index);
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
        self.client_aruid = None;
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
                let mut output = input.to_vec();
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
                let mut output = input.to_vec();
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
                let mut output = input.to_vec();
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
        syncpoint_zero_max: u32,
    ) -> Result<Vec<u8>, NvDrvError> {
        match command {
            NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD =>
                device.set_nvmap_fd(input, nvmap_fd_is_open),
            NVGPU_IOCTL_CHANNEL_SET_TIMEOUT => device.set_timeout(input),
            NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO => device.alloc_gpfifo(input),
            NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO_EX2 =>
                device.alloc_gpfifo_ex2(input, syncpoint_zero_max),
            NVGPU_IOCTL_CHANNEL_ALLOC_OBJ_CTX => device.alloc_obj_ctx(input),
            NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER => device.set_error_notifier(input),
            NVGPU_IOCTL_CHANNEL_SET_PRIORITY => device.set_priority(input),
            _ => Err(NvDrvError::Unsupported),
        }
    }

    fn ioctl_nvhost_ctrl(
        syncpoints: &mut NvHostSyncpointTable,
        command: u32,
        input: &[u8],
    ) -> Result<Vec<u8>, NvDrvError> {
        let map_err = |err: NvHostSyncpointError| match err {
            NvHostSyncpointError::InvalidSyncpointId => NvDrvError::InvalidArgument,
            NvHostSyncpointError::LimitExceeded => NvDrvError::AllocationFailure,
            NvHostSyncpointError::Busy | NvHostSyncpointError::Timeout => NvDrvError::Busy,
            NvHostSyncpointError::SubmissionNotFound => NvDrvError::InvalidState,
        };
        match command {
            NVHOST_IOCTL_CTRL_SYNCPT_READ => {
                require_len(input, 8)?;
                let id = read_u32(input, 0)?;
                let value = syncpoints.read_min(id).map_err(map_err)?;
                let mut output = input.to_vec();
                write_u32(&mut output, 4, value)?;
                Ok(output)
            }
            NVHOST_IOCTL_CTRL_SYNCPT_READ_MAX => {
                require_len(input, 8)?;
                let id = read_u32(input, 0)?;
                let value = syncpoints.read_max(id).map_err(map_err)?;
                let mut output = input.to_vec();
                write_u32(&mut output, 4, value)?;
                Ok(output)
            }
            NVHOST_IOCTL_CTRL_SYNCPT_INCR => {
                require_len(input, 4)?;
                let id = read_u32(input, 0)?;
                syncpoints.increment_cpu(id).map_err(map_err)?;
                Ok(input.to_vec())
            }
            NVHOST_IOCTL_CTRL_SYNCPT_WAIT => {
                require_len(input, 12)?;
                let id = read_u32(input, 0)?;
                let thresh = read_u32(input, 4)?;
                let _timeout = read_u32(input, 8)? as i32;
                syncpoints.poll_wait(id, thresh).map_err(map_err)?;
                Ok(input.to_vec())
            }
            NVHOST_IOCTL_CTRL_SYNCPT_WAITEX => {
                require_len(input, 16)?;
                let id = read_u32(input, 0)?;
                let thresh = read_u32(input, 4)?;
                let _timeout = read_u32(input, 8)? as i32;
                let value = syncpoints.poll_wait(id, thresh).map_err(map_err)?;
                let mut output = input.to_vec();
                write_u32(&mut output, 12, value)?;
                Ok(output)
            }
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
        if command != NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2 {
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
    pub fn complete_gpu_submission(
        &mut self,
        submission_id: u64,
    ) -> Result<Vec<NvHostFence>, NvHostSyncpointError> {
        self.pending_submissions.retain(|&id| id != submission_id);
        match self.syncpoints.complete_submission(submission_id) {
            Ok(fences) => Ok(fences),
            // Unfenced submissions have no syncpoint increment to retire.
            Err(NvHostSyncpointError::SubmissionNotFound) => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }

    pub fn fail_gpu_submission(&mut self, submission_id: u64) -> usize {
        self.pending_submissions.retain(|&id| id != submission_id);
        self.syncpoints.cancel_submission(submission_id)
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
            NVGPU_AS_IOCTL_MAP_BUFFER_EX => device.map_buffer_ex(input, nvmap, memory),
            NVGPU_AS_IOCTL_UNMAP_BUFFER => device.unmap_buffer(input, nvmap, memory),
            _ => Err(NvDrvError::Unsupported),
        }
    }

    pub fn object_count(&self) -> usize { self.nvmap.objects.len() }
    pub fn open_file_count(&self) -> usize { self.files.len() }

    pub fn is_nvhost_gpu_fd(&self, fd: u32) -> bool {
        self.files.iter().any(|file| matches!(file, NvDrvOpenFile::NvHostGpu { fd: existing, .. } if *existing == fd))
    }

    pub fn open_nvhost_gpu_fd_count(&self) -> usize {
        self.files.iter().filter(|file| matches!(file, NvDrvOpenFile::NvHostGpu { .. })).count()
    }

    pub fn nvhost_gpu_error_notifier_enabled(&self, fd: u32) -> bool {
        self.files.iter().any(|file| matches!(
            file,
            NvDrvOpenFile::NvHostGpu { fd: existing, device }
                if *existing == fd && device.error_notifier_enabled
        ))
    }
    pub fn mapping_count(&self) -> usize {
        self.files.iter().map(|file| match file {
            NvDrvOpenFile::NvMap { .. }
            | NvDrvOpenFile::NvHostGpu { .. }
            | NvDrvOpenFile::NvHostCtrl { .. } => 0,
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

    #[test]
    fn libnx_nvhost_gpu_channel_setup_ioctls_use_exact_layouts_and_bounds() {
        let mut device = NvHostGpuDevice::default();
        let mut alloc = [0u8; 32];
        write_u32(&mut alloc, 0, 0x800).unwrap();
        write_u32(&mut alloc, 4, 1).unwrap();
        let output = device.alloc_gpfifo_ex2(&alloc, 7).unwrap();
        assert_eq!(read_u32(&output, 0), Ok(0x800));
        assert_eq!(read_u32(&output, 12), Ok(0));
        assert_eq!(read_u32(&output, 16), Ok(7));
        assert_eq!(device.gpfifo_capacity, 0x800);
        assert_eq!(device.gpfifo_fence, NvHostFence { id: 0, value: 7 });
        assert_eq!(device.alloc_gpfifo_ex2(&alloc, 7), Err(NvDrvError::AlreadyAllocated));

        let mut obj = [0u8; 16];
        write_u32(&mut obj, 0, NVGPU_CLASS_NUMBER_3D).unwrap();
        write_u32(&mut obj, 4, 0).unwrap();
        write_u64(&mut obj, 8, 0xDEAD_BEEF).unwrap();
        let output = device.alloc_obj_ctx(&obj).unwrap();
        assert_eq!(read_u64(&output, 8), Ok(1));

        let mut notifier = [0u8; 24];
        write_u32(&mut notifier, 16, 1).unwrap();
        device.set_error_notifier(&notifier).unwrap();
        assert!(device.error_notifier_enabled);
        write_u32(&mut notifier, 16, 0).unwrap();
        device.set_error_notifier(&notifier).unwrap();
        assert!(!device.error_notifier_enabled);

        for priority in [
            NVGPU_CHANNEL_PRIORITY_LOW,
            NVGPU_CHANNEL_PRIORITY_MEDIUM,
            NVGPU_CHANNEL_PRIORITY_HIGH,
        ] {
            let bytes = priority.to_le_bytes();
            assert_eq!(device.set_priority(&bytes), Ok(bytes.to_vec()));
        }
        assert_eq!(device.set_priority(&99u32.to_le_bytes()), Err(NvDrvError::InvalidArgument));
    }

    #[test]
    fn gpfifo_entry_decoder_accepts_libnx_main_and_flagged_descriptors() {
        let address = 0x12_3456_7000u64;
        let words = 0x1234u32;
        let high_address = (address >> 32) as u32;
        let entry0 = address as u32;
        let common = (high_address & 0xff) | (words << NVGPU_GPFIFO_ENTRY_SIZE_SHIFT);
        assert_eq!(
            decode_gpfifo_entry(entry0, common),
            Ok((address, words as usize)),
        );
        assert_eq!(
            decode_gpfifo_entry(
                entry0,
                common | NVGPU_GPFIFO_ENTRY_NO_PREFETCH,
            ),
            Ok((address, words as usize)),
        );
        assert_eq!(
            decode_gpfifo_entry(entry0, common | NVGPU_GPFIFO_ENTRY_NOT_MAIN),
            Err(NvDrvError::NotSupported),
        );
        assert_eq!(decode_gpfifo_entry(entry0, common | (1 << 8)), Err(NvDrvError::InvalidArgument));
    }

    #[test]
    fn client_aruid_is_idempotent_and_rejects_conflicting_identity() {
        let mut manager = NvDrvManager::new();
        assert_eq!(manager.client_aruid(), None);
        assert_eq!(manager.set_client_aruid(0), Err(NvDrvError::InvalidArgument));
        assert_eq!(manager.set_client_aruid(0x1234_5678), Ok(()));
        assert_eq!(manager.client_aruid(), Some(0x1234_5678));
        assert_eq!(manager.set_client_aruid(0x1234_5678), Ok(()));
        assert_eq!(manager.set_client_aruid(0x8765_4321), Err(NvDrvError::Busy));
        assert_eq!(manager.client_aruid(), Some(0x1234_5678));
    }

    #[test]
    fn gpfifo_reply_allocation_failure_is_reported_before_command_state_commit() {
        let input = [0x5Au8; 24];
        let result = try_copy_ioctl_reply_with(&input, |_output, _additional| Err(()));
        assert_eq!(result, Err(NvDrvError::AllocationFailure));

        let reply = try_copy_ioctl_reply(&input).unwrap();
        assert_eq!(reply, input);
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
        && DEFAULT_BIG_PAGE_SIZE == 0x1_0000
        && NVMAP_IOC_CREATE == 0xC008_0101
        && NVMAP_IOC_ALLOC == 0xC020_0104
        && NVMAP_IOC_FREE == 0xC018_0105
        && NVGPU_AS_IOCTL_ALLOC_AS_EX == 0x4028_4109
        && NVGPU_AS_IOCTL_MAP_BUFFER_EX == 0xC028_4106
        && MAX_NV_MAP_OBJECTS == 65_536
        && MAX_NV_GPU_MAPPINGS == 65_536
        && MAX_NVDRV_OPEN_FILES == 256
        && NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO_EX2 == 0xC020_481A
        && NVGPU_IOCTL_CHANNEL_ALLOC_OBJ_CTX == 0xC010_4809
        && NVGPU_IOCTL_CHANNEL_SET_ERROR_NOTIFIER == 0xC018_480C
        && NVGPU_IOCTL_CHANNEL_SET_PRIORITY == 0x4004_480D
        && NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2 == 0xC018_481B
        && MAX_NVHOST_GPFIFO_ENTRIES == 2048
        && MAX_NVHOST_GPFIFO_INLINE_BYTES == 16_384
        && DEFAULT_SMALL_PAGE_SIZE == PAGE_SIZE as u32
}

fn try_copy_ioctl_reply_with(
    input: &[u8],
    reserve: impl FnOnce(&mut Vec<u8>, usize) -> Result<(), ()>,
) -> Result<Vec<u8>, NvDrvError> {
    let mut output = Vec::new();
    reserve(&mut output, input.len()).map_err(|_| NvDrvError::AllocationFailure)?;
    output.extend_from_slice(input);
    Ok(output)
}

fn try_copy_ioctl_reply(input: &[u8]) -> Result<Vec<u8>, NvDrvError> {
    try_copy_ioctl_reply_with(input, |output, additional| {
        output.try_reserve_exact(additional).map_err(|_| ())
    })
}

fn decode_gpfifo_entry(entry0: u32, entry1: u32) -> Result<(u64, usize), NvDrvError> {
    // Bits 0..7 carry the high GPU address, bit 9 is NOT_MAIN, bits 10..30
    // carry the word count and bit 31 is NO_PREFETCH. Bit 8 is reserved.
    // This decoder handles the main FIFO only. Until non-main/chained entry
    // semantics are implemented, reject NOT_MAIN rather than interpreting a
    // secondary descriptor as an independent main pushbuffer.
    if entry1 & (1 << 8) != 0 {
        return Err(NvDrvError::InvalidArgument);
    }
    if entry1 & NVGPU_GPFIFO_ENTRY_NOT_MAIN != 0 {
        return Err(NvDrvError::NotSupported);
    }
    let gpu_va = (u64::from(entry1 & 0xff) << 32) | u64::from(entry0);
    let words = ((entry1 >> NVGPU_GPFIFO_ENTRY_SIZE_SHIFT)
        & NVGPU_GPFIFO_ENTRY_SIZE_MASK) as usize;
    let _no_prefetch = entry1 & NVGPU_GPFIFO_ENTRY_NO_PREFETCH != 0;
    if gpu_va == 0 || gpu_va & 3 != 0 || words == 0 {
        return Err(NvDrvError::InvalidArgument);
    }
    Ok((gpu_va, words))
}

fn align_up_u64(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 { return None; }
    let remainder = value % alignment;
    if remainder == 0 { Some(value) } else { value.checked_add(alignment - remainder) }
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

