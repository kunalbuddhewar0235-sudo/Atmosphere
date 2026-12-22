//! Bounded Rust implementation of the Switch nvmap and nvhost-as-gpu ioctl
//! subset needed to translate guest Maxwell buffer addresses into the
//! process-owned Tegra GPU VA map.
//!
//! This is the device ioctl backend, not the HIPC/TIPC service transport. The
//! caller must already have authenticated the title and selected the correct
//! process-owned fd/device instance. Unsupported ioctl families fail closed.

use crate::authenticated_title_runtime::AuthenticatedTitleRuntime;
use crate::guest_gpu_memory_map::GuestGpuMemoryObjectIdentity;
use crate::parallel_runtime_contracts::ResourceAccess;
use core::convert::TryFrom;

pub const DEFAULT_SMALL_PAGE_SIZE: u32 = 0x1000;
pub const DEFAULT_BIG_PAGE_SIZE: u32 = 0x1_0000;
pub const MAX_NV_MAP_OBJECTS: usize = 65_536;
pub const MAX_NV_GPU_MAPPINGS: usize = 65_536;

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

pub const NVMAP_ALLOC_FLAG_READ_WRITE: u32 = 1;
pub const NVMAP_ALLOC_SUPPORTED_FLAGS: u32 = NVMAP_ALLOC_FLAG_READ_WRITE;
pub const NVMAP_FREE_FLAG_NOT_FREED_YET: u32 = 1;

pub const NVGPU_AS_FLAG_FIXED_OFFSET: u32 = 1;
pub const NVGPU_AS_FLAG_CACHEABLE: u32 = 1 << 2;
pub const NVGPU_AS_FLAG_REMAP: u32 = 1 << 8;
pub const NVGPU_AS_MAP_SUPPORTED_FLAGS: u32 =
    NVGPU_AS_FLAG_FIXED_OFFSET | NVGPU_AS_FLAG_CACHEABLE | NVGPU_AS_FLAG_REMAP;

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
    fn result(self) -> NvResultCode {
        match self {
            Self::InvalidArgument
            | Self::InvalidIoctl
            | Self::InvalidInputLength
            | Self::InvalidPadding
            | Self::InvalidFlags => NvResultCode::BadValue,
            Self::InvalidHandle => NvResultCode::BadValue,
            Self::InvalidState | Self::IdentityMismatch => NvResultCode::InvalidState,
            Self::AlreadyAllocated => NvResultCode::InsufficientMemory,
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
    ) -> Result<(), NvDrvError>;
    fn unmap_gpu_buffer(&mut self, gpu_va: u64) -> Result<(), NvDrvError>;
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
        let flags = read_u32(input, 8)?;
        let mut align = read_u32(input, 12)?;
        let kind = input[16];
        let address = read_u64(input, 24)?;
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
        let index = self.object_index_by_handle(handle)?;
        let object = self.objects[index];
        let mut output = input.to_vec();
        write_u64(&mut output, 8, 0)?;
        write_u32(&mut output, 16, object.size)?;
        write_u32(&mut output, 20, 0)?;

        if object.ref_count > 1 {
            self.objects[index].ref_count -= 1;
            write_u32(&mut output, 20, NVMAP_FREE_FLAG_NOT_FREED_YET)?;
            return Ok(output);
        }
        if object.mapping_count != 0 {
            return Err(NvDrvError::Busy);
        }

        if let Some(identity) = object.identity {
            memory.unregister_gpu_memory(identity)?;
        }
        write_u64(&mut output, 8, object.address)?;
        write_u32(&mut output, 20, 0)?;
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
        let flags = read_u32(input, 0)?;
        let as_fd = read_u32(input, 4)? as i32;
        let mut big_page_size = read_u32(input, 8)?;
        let reserved = read_u32(input, 12)?;
        let start = read_u64(input, 16)?;
        let end = read_u64(input, 24)?;
        let split = read_u64(input, 32)?;
        if flags & !1 != 0 || as_fd != 0 || reserved != 0 {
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
        let union_value = read_u64(input, 16)?;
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
            if alignment == 0 || !alignment.is_power_of_two() {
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
        if flags & NVGPU_AS_FLAG_REMAP != 0 {
            return Err(NvDrvError::Unsupported);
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
        let page_size = if requested_page_size == 0 {
            object_alignment
        } else {
            requested_page_size
        };
        if page_size < DEFAULT_SMALL_PAGE_SIZE || !page_size.is_power_of_two()
            || mapping_size == 0
            || buffer_offset % u64::from(page_size) != 0
        {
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
            if fixed_offset == 0 {
                return Err(NvDrvError::InvalidAddress);
            }
            let covered_by_explicit = self.reservations.iter().any(|reservation| {
                reservation.page_size == page_size
                    && fixed_offset >= reservation.base
                    && fixed_offset.checked_add(reservation_size).is_some_and(|limit| {
                        limit <= reservation.base + reservation.pages * u64::from(reservation.page_size)
                    })
            });
            if covered_by_explicit {
                (fixed_offset, false)
            } else if memory.gpu_va_reservation_contains(fixed_offset, reservation_size, page_size)? {
                return Err(NvDrvError::Busy);
            } else {
                (memory.reserve_gpu_va_at(fixed_offset, pages, page_size)?, true)
            }
        } else {
            let va = memory.reserve_gpu_va(pages, page_size, u64::from(page_size))?;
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
        let mut index = 0;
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
        let reservations: Vec<(u64, u64, u32)> = self.reservations.iter()
            .map(|reservation| (reservation.base, reservation.pages, reservation.page_size))
            .collect();
        if !reservations.is_empty() {
            memory.free_gpu_va_batch(&reservations)?;
        }
        self.reservations.clear();
        let mut regions = Vec::new();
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

enum NvDrvOpenFile {
    NvMap { fd: u32 },
    NvHostAsGpu { fd: u32, device: NvHostAsGpuDevice },
}

impl NvDrvOpenFile {
    fn fd(&self) -> u32 {
        match self {
            Self::NvMap { fd } | Self::NvHostAsGpu { fd, .. } => *fd,
        }
    }
}

pub struct NvDrvManager {
    nvmap: NvMapDevice,
    files: Vec<NvDrvOpenFile>,
    next_fd: u32,
}

impl Default for NvDrvManager {
    fn default() -> Self {
        Self { nvmap: NvMapDevice::default(), files: Vec::new(), next_fd: 1 }
    }
}

impl NvDrvManager {
    pub fn new() -> Self { Self::default() }

    pub fn open(&mut self, device: NvDrvDevice) -> Result<u32, NvDrvError> {
        if device == NvDrvDevice::NvHostAsGpu
            && self.files.iter().any(|file| matches!(file, NvDrvOpenFile::NvHostAsGpu { .. }))
        {
            // GuestGpuMemoryMap currently exposes one process GPU address-space
            // owner. Reject a second /dev/nvhost-as-gpu FD until mappings are
            // partitioned by AS identity instead of silently aliasing them.
            return Err(NvDrvError::Busy);
        }
        self.files.try_reserve(1).map_err(|_| NvDrvError::AllocationFailure)?;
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
        let (nvmap, files) = (&mut self.nvmap, &mut self.files);
        let result = match &mut files[index] {
            NvDrvOpenFile::NvMap { .. } =>
                Self::ioctl_nvmap(nvmap, raw_command, input, memory),
            NvDrvOpenFile::NvHostAsGpu { device, .. } =>
                Self::ioctl_nvhost_as_gpu(nvmap, device, raw_command, input, memory),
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
        let (nvmap, files) = (&mut self.nvmap, &mut self.files);
        match &mut files[index] {
            // NvMap is a shared device object table; closing one FD does
            // not destroy allocations or mappings owned through other FDs.
            NvDrvOpenFile::NvMap { .. } => {}
            NvDrvOpenFile::NvHostAsGpu { device, .. } => {
                device.close(nvmap, memory)?;
            }
        }
        files.remove(index);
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
                if nvmap.objects[index].identity.is_none() {
                    return Err(NvDrvError::InvalidState);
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
    pub fn mapping_count(&self) -> usize {
        self.files.iter().map(|file| match file {
            NvDrvOpenFile::NvMap { .. } => 0,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct TestMemory {
        uncached: bool,
        next_gpu_va: Cell<u64>,
        registered: Vec<(u32, GuestGpuMemoryObjectIdentity)>,
        mappings: Vec<(u64, u32)>,
        reservations: RefCell<Vec<(u64, u64, u32)>>,
        regions: Vec<(u64, u32, u64)>,
    }

    impl NvDrvMemoryApi for TestMemory {
        fn is_uncached_guest_range(&self, _address: u64, _length: usize)
            -> Result<bool, NvDrvError> { Ok(self.uncached) }
        fn register_gpu_memory(&mut self, handle: u32, _address: u64, _length: u64,
            _access: ResourceAccess) -> Result<GuestGpuMemoryObjectIdentity, NvDrvError> {
            let identity = GuestGpuMemoryObjectIdentity { memory_handle: handle, generation: u64::from(handle) };
            self.registered.push((handle, identity));
            Ok(identity)
        }
        fn unregister_gpu_memory(&mut self, identity: GuestGpuMemoryObjectIdentity)
            -> Result<(), NvDrvError> {
            self.registered.retain(|(_, old)| *old != identity); Ok(())
        }
        fn add_gpu_va_regions(&mut self, regions: &[(u64, u32, u64)])
            -> Result<(), NvDrvError> { self.regions.extend_from_slice(regions); Ok(()) }
        fn reserve_gpu_va(&self, pages: u64, page_size: u32, alignment: u64)
            -> Result<u64, NvDrvError> {
            let current = self.next_gpu_va.get();
            let aligned = align_up_u64(current, alignment).ok_or(NvDrvError::InvalidAddress)?;
            let size = pages.checked_mul(u64::from(page_size)).ok_or(NvDrvError::InvalidSize)?;
            let next = aligned.checked_add(size).ok_or(NvDrvError::InvalidSize)?;
            self.next_gpu_va.set(next);
            self.reservations.borrow_mut().push((aligned, size, page_size));
            Ok(aligned)
        }
        fn reserve_gpu_va_at(&self, address: u64, pages: u64, page_size: u32)
            -> Result<u64, NvDrvError> {
            let size = pages.checked_mul(u64::from(page_size)).ok_or(NvDrvError::InvalidSize)?;
            let end = address.checked_add(size).ok_or(NvDrvError::InvalidAddress)?;
            if self.reservations.borrow().iter().any(|(base, bytes, _)| {
                address < base.saturating_add(*bytes) && *base < end
            }) {
                return Err(NvDrvError::Busy);
            }
            self.reservations.borrow_mut().push((address, size, page_size));
            Ok(address)
        }
        fn gpu_va_reservation_contains(&self, address: u64, size: u64, page_size: u32)
            -> Result<bool, NvDrvError> {
            let end = address.checked_add(size).ok_or(NvDrvError::InvalidAddress)?;
            Ok(self.reservations.borrow().iter().any(|(base, bytes, stored_page)| {
                *stored_page == page_size && address >= *base
                    && end <= base.saturating_add(*bytes)
            }))
        }
        fn free_gpu_va_batch(&mut self, spaces: &[(u64, u64, u32)])
            -> Result<(), NvDrvError> {
            for &(address, pages, page_size) in spaces {
                self.free_gpu_va(address, pages, page_size)?;
            }
            Ok(())
        }
        fn remove_gpu_va_regions(&mut self, regions: &[(u64, u32, u64)])
            -> Result<(), NvDrvError> {
            for region in regions {
                let index = self.regions.iter().position(|candidate| candidate == region)
                    .ok_or(NvDrvError::InvalidAddress)?;
                self.regions.remove(index);
            }
            Ok(())
        }
        fn free_gpu_va(&self, address: u64, pages: u64, page_size: u32)
            -> Result<(), NvDrvError> {
            let size = pages.checked_mul(u64::from(page_size)).ok_or(NvDrvError::InvalidSize)?;
            let mut reservations = self.reservations.borrow_mut();
            let index = reservations.iter().position(|(base, bytes, stored_page)| {
                *base == address && *bytes == size && *stored_page == page_size
            }).ok_or(NvDrvError::InvalidAddress)?;
            reservations.remove(index);
            Ok(())
        }
        fn map_gpu_buffer(&mut self, identity: GuestGpuMemoryObjectIdentity, _buffer_offset: u64,
            _mapping_size: u64, gpu_va: u64) -> Result<(), NvDrvError> {
            self.mappings.push((gpu_va, identity.memory_handle)); Ok(())
        }
        fn unmap_gpu_buffer(&mut self, gpu_va: u64) -> Result<(), NvDrvError> {
            self.mappings.retain(|(va, _)| *va != gpu_va); Ok(())
        }
    }

    fn ioctl_bytes(raw: u32) -> (usize, u8, u8) {
        let length = ((raw >> 16) & 0x3fff) as usize;
        let group = ((raw >> 8) & 0xff) as u8;
        let cmd = (raw & 0xff) as u8;
        (length, group, cmd)
    }

    #[test]
    fn raw_ioctl_numbers_match_switch_nv_services_table() {
        assert_eq!(ioctl_bytes(NVMAP_IOC_CREATE), (8, 1, 1));
        assert_eq!(ioctl_bytes(NVMAP_IOC_FROM_ID), (8, 1, 3));
        assert_eq!(ioctl_bytes(NVMAP_IOC_ALLOC), (32, 1, 4));
        assert_eq!(ioctl_bytes(NVMAP_IOC_FREE), (24, 1, 5));
        assert_eq!(ioctl_bytes(NVMAP_IOC_PARAM), (12, 1, 9));
        assert_eq!(ioctl_bytes(NVMAP_IOC_GET_ID), (8, 1, 0x0e));
        assert_eq!(ioctl_bytes(NVGPU_AS_IOCTL_MAP_BUFFER_EX), (40, 0x41, 6));
    }

    #[test]
    fn nvmap_create_alloc_map_unmap_free_requires_uncached_cpu_memory() {
        let mut manager = NvDrvManager::new();
        let memory = TestMemory { next_gpu_va: Cell::new(0x1001_0000), ..TestMemory::default() };
        let mut create = vec![0; 8];
        write_u32(&mut create, 0, 0x4000).unwrap();
        let nvmap_fd = manager.open(NvDrvDevice::NvMap).unwrap();
        let reply = manager.ioctl(nvmap_fd, NVMAP_IOC_CREATE, &create, &mut memory);
        assert_eq!(reply.result, NvResultCode::Success);
        let handle = read_u32(&reply.output, 4).unwrap();

        let mut alloc = vec![0; 32];
        write_u32(&mut alloc, 0, handle).unwrap();
        write_u32(&mut alloc, 8, NVMAP_ALLOC_FLAG_READ_WRITE).unwrap();
        write_u32(&mut alloc, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        write_u64(&mut alloc, 24, 0x1000).unwrap();
        assert_eq!(
            manager.ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &alloc, &mut memory).result,
            NvResultCode::AccessDenied
        );
        memory.uncached = true;
        assert_eq!(
            manager.ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &alloc, &mut memory).result,
            NvResultCode::Success
        );
        let mut get_id = vec![0; 8];
        write_u32(&mut get_id, 4, handle).unwrap();
        assert_eq!(manager.ioctl(nvmap_fd, NVMAP_IOC_GET_ID, &get_id, &mut memory).result,
                   NvResultCode::Success);
        let mut from_id = vec![0; 8];
        write_u32(&mut from_id, 0, read_u32(&get_id, 0).unwrap()).unwrap();
        assert_eq!(manager.ioctl(nvmap_fd, NVMAP_IOC_FROM_ID, &from_id, &mut memory).result,
                   NvResultCode::Success);

        // Free has a second reference after FROM_ID; the final release removes the object.
        let mut free = vec![0; 24];
        write_u32(&mut free, 0, handle).unwrap();
        assert_eq!(manager.ioctl(nvmap_fd, NVMAP_IOC_FREE, &free, &mut memory).result,
                   NvResultCode::Success);
        assert_eq!(manager.ioctl(nvmap_fd, NVMAP_IOC_FREE, &free, &mut memory).result,
                   NvResultCode::Success);
        assert_eq!(manager.object_count(), 0);
        manager.close(nvmap_fd, &mut memory).unwrap();
    }

    #[test]
    fn nvmap_get_id_accepts_created_object_but_from_id_requires_allocated_object() {
        let mut manager = NvDrvManager::new();
        let mut memory = TestMemory::default();
        let fd = manager.open(NvDrvDevice::NvMap).unwrap();
        let mut create = vec![0; 8];
        write_u32(&mut create, 0, 0x2000).unwrap();
        let created = manager.ioctl(fd, NVMAP_IOC_CREATE, &create, &mut memory);
        assert_eq!(created.result, NvResultCode::Success);
        let handle = read_u32(&created.output, 4).unwrap();
        let mut get_id = vec![0; 8];
        write_u32(&mut get_id, 4, handle).unwrap();
        assert_eq!(manager.ioctl(fd, NVMAP_IOC_GET_ID, &get_id, &mut memory).result,
                   NvResultCode::Success);
        let id = read_u32(&manager.ioctl(fd, NVMAP_IOC_GET_ID, &get_id, &mut memory).output, 0).unwrap();
        let mut from_id = vec![0; 8];
        write_u32(&mut from_id, 0, id).unwrap();
        assert_eq!(manager.ioctl(fd, NVMAP_IOC_FROM_ID, &from_id, &mut memory).result,
                   NvResultCode::InvalidState);
    }

    #[test]
    fn cacheable_or_remap_flags_fail_closed_without_cache_coherency_support() {
        let mut manager = NvDrvManager::new();
        let mut memory = TestMemory { next_gpu_va: Cell::new(0x1001_0000), uncached: true, ..TestMemory::default() };
        let nvmap_fd = manager.open(NvDrvDevice::NvMap).unwrap();
        let as_fd = manager.open(NvDrvDevice::NvHostAsGpu).unwrap();
        let mut create = vec![0; 8];
        write_u32(&mut create, 0, 0x2000).unwrap();
        let handle = read_u32(&manager.ioctl(nvmap_fd, NVMAP_IOC_CREATE, &create, &mut memory).output, 4).unwrap();
        let mut alloc = vec![0; 32];
        write_u32(&mut alloc, 0, handle).unwrap();
        write_u32(&mut alloc, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        write_u64(&mut alloc, 24, 0x8000).unwrap();
        assert_eq!(manager.ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &alloc, &mut memory).result,
                   NvResultCode::Success);
        let mut alloc_as = vec![0; 40];
        write_u32(&mut alloc_as, 8, DEFAULT_BIG_PAGE_SIZE).unwrap();
        write_u64(&mut alloc_as, 16, 0x1000_0000).unwrap();
        write_u64(&mut alloc_as, 24, 0x2000_0000).unwrap();
        write_u64(&mut alloc_as, 32, 0x1800_0000).unwrap();
        assert_eq!(manager.ioctl(as_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX, &alloc_as, &mut memory).result,
                   NvResultCode::Success);
        let mut map = vec![0; 40];
        write_u32(&mut map, 0, NVGPU_AS_FLAG_CACHEABLE).unwrap();
        write_u32(&mut map, 4, u32::MAX).unwrap();
        write_u32(&mut map, 8, handle).unwrap();
        write_u32(&mut map, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        write_u64(&mut map, 24, 0x1000).unwrap();
        assert_eq!(manager.ioctl(as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map, &mut memory).result,
                   NvResultCode::NotSupported);
        assert_eq!(manager.mapping_count(), 0);
        assert!(memory.mappings.is_empty());
    }

    #[test]
    fn alloc_as_ex_adds_two_nonoverlapping_va_regions_and_get_va_regions_reports_them() {
        let mut manager = NvDrvManager::new();
        let mut memory = TestMemory::default();
        let as_fd = manager.open(NvDrvDevice::NvHostAsGpu).unwrap();
        let mut alloc_as = vec![0; 40];
        write_u32(&mut alloc_as, 0, 1).unwrap();
        write_u32(&mut alloc_as, 8, DEFAULT_BIG_PAGE_SIZE).unwrap();
        write_u64(&mut alloc_as, 16, 0x1000_0000).unwrap();
        write_u64(&mut alloc_as, 24, 0x2000_0000).unwrap();
        write_u64(&mut alloc_as, 32, 0x1800_0000).unwrap();
        assert_eq!(manager.ioctl(as_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX,
                                 &alloc_as, &mut memory).result, NvResultCode::Success);
        let query = vec![0; 64];
        let reply = manager.ioctl(as_fd, NVGPU_AS_IOCTL_GET_VA_REGIONS,
                                  &query, &mut memory);
        assert_eq!(reply.result, NvResultCode::Success);
        assert_eq!(read_u32(&reply.output, 8).unwrap(), 0x30);
        assert_eq!(read_u64(&reply.output, 16).unwrap(), 0x1000_0000);
        assert_eq!(read_u32(&reply.output, 24).unwrap(), DEFAULT_SMALL_PAGE_SIZE);
        assert_eq!(read_u64(&reply.output, 40).unwrap(), 0x1800_0000);
        assert_eq!(read_u32(&reply.output, 48).unwrap(), DEFAULT_BIG_PAGE_SIZE);
    }

    #[test]
    fn nvmap_to_nvhost_as_map_unmap_free_path_uses_title_owned_gpu_memory() {
        let mut manager = NvDrvManager::new();
        let mut memory = TestMemory { next_gpu_va: Cell::new(0x1001_0000), uncached: true, ..TestMemory::default() };
        let nvmap_fd = manager.open(NvDrvDevice::NvMap).unwrap();
        let as_fd = manager.open(NvDrvDevice::NvHostAsGpu).unwrap();

        let mut create = vec![0; 8];
        write_u32(&mut create, 0, 0x2000).unwrap();
        let created = manager.ioctl(nvmap_fd, NVMAP_IOC_CREATE, &create, &mut memory);
        assert_eq!(created.result, NvResultCode::Success);
        let handle = read_u32(&created.output, 4).unwrap();

        let mut alloc = vec![0; 32];
        write_u32(&mut alloc, 0, handle).unwrap();
        write_u32(&mut alloc, 8, NVMAP_ALLOC_FLAG_READ_WRITE).unwrap();
        write_u32(&mut alloc, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        write_u64(&mut alloc, 24, 0x8000).unwrap();
        assert_eq!(manager.ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &alloc, &mut memory).result,
                   NvResultCode::Success);

        let mut alloc_as = vec![0; 40];
        write_u32(&mut alloc_as, 0, 1).unwrap();
        write_u32(&mut alloc_as, 8, DEFAULT_BIG_PAGE_SIZE).unwrap();
        write_u64(&mut alloc_as, 16, 0x1000_0000).unwrap();
        write_u64(&mut alloc_as, 24, 0x2000_0000).unwrap();
        write_u64(&mut alloc_as, 32, 0x1800_0000).unwrap();
        assert_eq!(manager.ioctl(as_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX,
                                 &alloc_as, &mut memory).result, NvResultCode::Success);

        let mut alloc_space = vec![0; 24];
        write_u32(&mut alloc_space, 0, 2).unwrap();
        write_u32(&mut alloc_space, 4, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        write_u64(&mut alloc_space, 16, u64::from(DEFAULT_SMALL_PAGE_SIZE)).unwrap();
        let reservation = manager.ioctl(as_fd, NVGPU_AS_IOCTL_ALLOC_SPACE,
                                        &alloc_space, &mut memory);
        assert_eq!(reservation.result, NvResultCode::Success);
        let gpu_va = read_u64(&reservation.output, 16).unwrap();

        let mut map = vec![0; 40];
        write_u32(&mut map, 0, NVGPU_AS_FLAG_FIXED_OFFSET).unwrap();
        write_u32(&mut map, 4, u32::MAX).unwrap();
        write_u32(&mut map, 8, handle).unwrap();
        write_u32(&mut map, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        write_u64(&mut map, 24, 0).unwrap();
        write_u64(&mut map, 32, gpu_va).unwrap();
        let mapped = manager.ioctl(as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map, &mut memory);
        assert_eq!(mapped.result, NvResultCode::Success);
        assert_eq!(read_u64(&mapped.output, 32).unwrap(), gpu_va);
        assert_eq!(manager.mapping_count(), 1);
        assert_eq!(memory.mappings.len(), 1);

        let mut free_while_mapped = vec![0; 24];
        write_u32(&mut free_while_mapped, 0, handle).unwrap();
        assert_eq!(manager.ioctl(nvmap_fd, NVMAP_IOC_FREE,
                                 &free_while_mapped, &mut memory).result, NvResultCode::Busy);

        let mut unmap = vec![0; 8];
        write_u64(&mut unmap, 0, gpu_va).unwrap();
        assert_eq!(manager.ioctl(as_fd, NVGPU_AS_IOCTL_UNMAP_BUFFER,
                                 &unmap, &mut memory).result, NvResultCode::Success);
        assert_eq!(manager.mapping_count(), 0);
        assert!(memory.mappings.is_empty());

        let mut free_space = vec![0; 16];
        write_u64(&mut free_space, 0, gpu_va).unwrap();
        write_u32(&mut free_space, 8, 2).unwrap();
        write_u32(&mut free_space, 12, DEFAULT_SMALL_PAGE_SIZE).unwrap();
        assert_eq!(manager.ioctl(as_fd, NVGPU_AS_IOCTL_FREE_SPACE,
                                 &free_space, &mut memory).result, NvResultCode::Success);

        assert_eq!(manager.ioctl(nvmap_fd, NVMAP_IOC_FREE,
                                 &free_while_mapped, &mut memory).result, NvResultCode::Success);
        assert_eq!(manager.object_count(), 0);
        manager.close(as_fd, &mut memory).unwrap();
        manager.close(nvmap_fd, &mut memory).unwrap();
    }

    #[test]
    fn second_nvhost_as_gpu_fd_is_rejected_until_va_namespaces_are_partitioned() {
        let mut manager = NvDrvManager::new();
        let first = manager.open(NvDrvDevice::NvHostAsGpu).unwrap();
        assert_eq!(manager.open(NvDrvDevice::NvHostAsGpu), Err(NvDrvError::Busy));
        assert_eq!(manager.open_file_count(), 1);
        let mut memory = TestMemory::default();
        manager.close(first, &mut memory).unwrap();
        assert!(manager.open(NvDrvDevice::NvHostAsGpu).is_ok());
    }

    #[test]
    fn malformed_ioctl_length_is_rejected_without_mutating_nvmap_state() {
        let mut manager = NvDrvManager::new();
        let mut memory = TestMemory::default();
        let nvmap_fd = manager.open(NvDrvDevice::NvMap).unwrap();
        let mut input = vec![0; 7];
        assert_eq!(
            manager.ioctl(nvmap_fd, NVMAP_IOC_CREATE, &input, &mut memory).result,
            NvResultCode::BadValue
        );
        assert_eq!(manager.object_count(), 0);
        manager.close(nvmap_fd, &mut memory).unwrap();
    }
}

