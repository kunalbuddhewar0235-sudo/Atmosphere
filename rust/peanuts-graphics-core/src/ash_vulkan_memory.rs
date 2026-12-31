//! Production Vulkan buffer-memory backend for the Rust Tegra GPU memory manager.
//!
//! Each manager allocation owns a VkBuffer and a range in a persistently mapped
//! VkDeviceMemory block. Small ranges use bounded shared blocks; large or
//! pressure-constrained ranges use dedicated blocks. The backend requires
//! HOST_VISIBLE memory because GpuMemoryBackend exposes CPU read/write access.
//! Non-coherent ranges and suballocation boundaries are atom-aligned.
//!
//! Images, device-local staging copies and queue/fence ownership remain separate
//! integration work. A caller must keep the ash::Device alive through the
//! backend and every backing allocation.

use ash::{vk, Device};
use ash::vk::Handle;
use core::ops::Deref;
use core::ptr::NonNull;
use std::alloc::{alloc, dealloc, Layout};
use std::convert::TryFrom;
use std::ptr;
use std::sync::atomic::{fence, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

/// One-shot Vulkan allocation failpoints used only by the debug-device probe.
/// Each point returns the same Vulkan out-of-device-memory error used by the
/// real driver path, after exactly the resources named by that stage exist.
pub(crate) const VULKAN_ALLOC_FAILPOINT_CREATE_BUFFER: u32 = 1;
pub(crate) const VULKAN_ALLOC_FAILPOINT_ALLOCATE_MEMORY: u32 = 2;
pub(crate) const VULKAN_ALLOC_FAILPOINT_MAP_MEMORY: u32 = 3;
pub(crate) const VULKAN_ALLOC_FAILPOINT_MAPPED_BLOCK_READY: u32 = 4;
pub(crate) const VULKAN_ALLOC_FAILPOINT_BIND_BUFFER_MEMORY: u32 = 5;
pub(crate) const VULKAN_ALLOC_FAILPOINT_FLUSH_UPLOAD: u32 = 6;
pub(crate) const VULKAN_ALLOC_FAILPOINT_MAX: u32 = VULKAN_ALLOC_FAILPOINT_FLUSH_UPLOAD;

fn injected_device_memory_error() -> AshVulkanMemoryError {
    AshVulkanMemoryError::Vulkan(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
}
#[cfg(test)]
use std::sync::Arc;

use crate::tegra_gpu_address_space::{GpuAddressSpaceError, TegraGpuAddressSpace};
use crate::tegra_gpu_memory::{
    GpuBackingPoolStats, GpuMemoryBackend, TegraGpuMemoryManager,
};

/// Fallibly allocated shared ownership for Vulkan memory blocks.
struct FallibleArcInner<T> {
    strong: AtomicUsize,
    value: T,
}

pub(crate) struct FallibleArc<T> {
    pointer: NonNull<FallibleArcInner<T>>,
}

impl<T> FallibleArc<T> {
    pub(crate) fn try_new(value: T) -> Result<Self, T> {
        Self::try_new_with(value, |layout| unsafe { alloc(layout) })
    }

    fn try_new_with(
        value: T,
        allocate: impl FnOnce(Layout) -> *mut u8,
    ) -> Result<Self, T> {
        let layout = Layout::new::<FallibleArcInner<T>>();
        let Some(pointer) = NonNull::new(allocate(layout).cast::<FallibleArcInner<T>>()) else {
            return Err(value);
        };
        unsafe {
            pointer.as_ptr().write(FallibleArcInner {
                strong: AtomicUsize::new(1),
                value,
            });
        }
        Ok(Self { pointer })
    }

    fn get_mut(&mut self) -> Option<&mut T> {
        let inner = unsafe { self.pointer.as_ref() };
        if inner.strong.load(Ordering::Acquire) != 1 {
            return None;
        }
        // SAFETY: the count is one, and &mut self prevents cloning this handle.
        Some(unsafe { &mut self.pointer.as_mut().value })
    }

    fn ptr_eq(left: &Self, right: &Self) -> bool {
        left.pointer == right.pointer
    }

    #[cfg(test)]
    fn strong_count(&self) -> usize {
        unsafe { self.pointer.as_ref().strong.load(Ordering::Acquire) }
    }
}

impl<T> Clone for FallibleArc<T> {
    fn clone(&self) -> Self {
        let strong = unsafe { &self.pointer.as_ref().strong };
        let mut current = strong.load(Ordering::Relaxed);
        loop {
            if current >= isize::MAX as usize {
                std::process::abort();
            }
            match strong.compare_exchange_weak(
                current, current + 1, Ordering::Relaxed, Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        Self { pointer: self.pointer }
    }
}

impl<T> Deref for FallibleArc<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        // SAFETY: a live strong owner keeps the allocation alive.
        unsafe { &self.pointer.as_ref().value }
    }
}

impl<T> Drop for FallibleArc<T> {
    fn drop(&mut self) {
        let previous = unsafe {
            self.pointer.as_ref().strong.fetch_sub(1, Ordering::Release)
        };
        if previous == 1 {
            fence(Ordering::Acquire);
            unsafe {
                ptr::drop_in_place(self.pointer.as_ptr());
                dealloc(
                    self.pointer.as_ptr().cast::<u8>(),
                    Layout::new::<FallibleArcInner<T>>(),
                );
            }
        }
    }
}

// SAFETY: shared access to T is immutable; get_mut requires unique ownership.
unsafe impl<T: Send + Sync> Send for FallibleArc<T> {}
unsafe impl<T: Send + Sync> Sync for FallibleArc<T> {}


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AshVulkanMemoryError {
    InvalidConfiguration,
    InvalidAllocation,
    NoCompatibleMemoryType,
    RangeOutOfBounds,
    AddressSpaceOverflow,
    NullMappedPointer,
    AddressSpace(GpuAddressSpaceError),
    ManagerInitializationFailed,
    MetadataAllocationFailure,
    Vulkan(vk::Result),
}

#[derive(Clone, Copy, Debug)]
pub struct VulkanBufferMemoryConfig {
    pub buffer_usage: vk::BufferUsageFlags,
    /// Must include HOST_VISIBLE because this backend implements CPU access.
    pub required_memory: vk::MemoryPropertyFlags,
    /// All available preferred bits contribute to a deterministic preference score.
    pub preferred_memory: vk::MemoryPropertyFlags,
}

impl Default for VulkanBufferMemoryConfig {
    fn default() -> Self {
        Self {
            buffer_usage: vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::UNIFORM_BUFFER
                | vk::BufferUsageFlags::VERTEX_BUFFER
                | vk::BufferUsageFlags::INDEX_BUFFER
                | vk::BufferUsageFlags::TRANSFER_SRC
                | vk::BufferUsageFlags::TRANSFER_DST,
            required_memory: vk::MemoryPropertyFlags::HOST_VISIBLE,
            preferred_memory: vk::MemoryPropertyFlags::HOST_COHERENT
                | vk::MemoryPropertyFlags::DEVICE_LOCAL,
        }
    }
}

impl VulkanBufferMemoryConfig {
    pub fn validate(self) -> bool {
        !self.buffer_usage.is_empty()
            && self.required_memory.contains(vk::MemoryPropertyFlags::HOST_VISIBLE)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryTypeChoice {
    pub index: u32,
    pub properties: vk::MemoryPropertyFlags,
}

/// Selects a compatible memory type and prefers the greatest number of
/// requested property bits. Ties are resolved by the lowest type index.
pub fn choose_memory_type(
    properties: &vk::PhysicalDeviceMemoryProperties,
    memory_type_bits: u32,
    required: vk::MemoryPropertyFlags,
    preferred: vk::MemoryPropertyFlags,
) -> Option<MemoryTypeChoice> {
    let mut best: Option<(u32, MemoryTypeChoice)> = None;
    let type_count = properties.memory_type_count.min(32);
    for index in 0..type_count {
        if (memory_type_bits & (1u32 << index)) == 0 {
            continue;
        }
        let flags = properties.memory_types[index as usize].property_flags;
        if !flags.contains(required) {
            continue;
        }
        let score = (flags & preferred).as_raw().count_ones();
        let choice = MemoryTypeChoice { index, properties: flags };
        if best.map_or(true, |(best_score, best_choice)| {
            score > best_score || (score == best_score && index < best_choice.index)
        }) {
            best = Some((score, choice));
        }
    }
    best.map(|(_, choice)| choice)
}

/// Small, fixed-size blocks limit Vulkan allocation count and metadata churn.
const VULKAN_MEMORY_POOL_BLOCK_BYTES: u64 = 4 * 1024 * 1024;
const VULKAN_MEMORY_POOL_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// At most 1/32 of the caller's total GPU budget may be reserved as pool slack.
const VULKAN_MEMORY_POOL_BUDGET_DIVISOR: u64 = 32;

/// Reserve a bounded share of the total GPU budget for whole shared Vulkan
/// blocks. The remainder is the maximum budget available to live suballocations.
pub const fn vulkan_memory_pool_reserve_for_budget(total_budget_bytes: u64) -> u64 {
    let proportional = total_budget_bytes / VULKAN_MEMORY_POOL_BUDGET_DIVISOR;
    let bounded = if proportional < VULKAN_MEMORY_POOL_MAX_BYTES {
        proportional
    } else {
        VULKAN_MEMORY_POOL_MAX_BYTES
    };
    (bounded / VULKAN_MEMORY_POOL_BLOCK_BYTES) * VULKAN_MEMORY_POOL_BLOCK_BYTES
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AlignedNonCoherentRange {
    pub offset: u64,
    /// vk::WHOLE_SIZE is used when the range reaches the allocation end.
    pub size: u64,
}

/// Aligns a mapped-memory maintenance range to nonCoherentAtomSize.
pub fn align_non_coherent_range(
    offset: u64,
    size: u64,
    allocation_size: u64,
    non_coherent_atom_size: u64,
) -> Option<AlignedNonCoherentRange> {
    if size == 0 || allocation_size == 0 || non_coherent_atom_size == 0 {
        return None;
    }
    let end = offset.checked_add(size)?;
    if end > allocation_size {
        return None;
    }

    let aligned_offset = (offset / non_coherent_atom_size) * non_coherent_atom_size;
    let remainder = end % non_coherent_atom_size;
    let aligned_end = if remainder == 0 {
        end
    } else {
        end.checked_add(non_coherent_atom_size - remainder)
            .unwrap_or(allocation_size)
            .min(allocation_size)
    };
    if aligned_end <= aligned_offset {
        return None;
    }

    Some(AlignedNonCoherentRange {
        offset: aligned_offset,
        size: if aligned_end == allocation_size {
            vk::WHOLE_SIZE
        } else {
            aligned_end - aligned_offset
        },
    })
}

fn lock_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Persistently mapped Vulkan memory block shared by multiple buffers.
struct VulkanMemoryBlock {
    device: FallibleArc<Device>,
    device_gate: FallibleArc<Mutex<()>>,
    memory: vk::DeviceMemory,
    mapped: NonNull<u8>,
    initialized: bool,
    allocation_size: u64,
    memory_type_index: u32,
    memory_properties: vk::MemoryPropertyFlags,
    free_ranges: Mutex<VulkanFreeRangeAllocator>,
}

// SAFETY: mapped ranges are explicitly suballocated without overlap.
unsafe impl Send for VulkanMemoryBlock {}
unsafe impl Sync for VulkanMemoryBlock {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct VulkanMemoryRange {
    offset: u64,
    size: u64,
    allocated: bool,
}

/// Sorted, non-overlapping partition of one VkDeviceMemory block.
///
/// A single partition vector avoids a second live-allocation ledger and makes
/// release allocation-free: freeing a range only flips its state and coalesces
/// adjacent free neighbours. Splits reserve capacity before mutating the vector.
#[derive(Debug)]
struct VulkanFreeRangeAllocator {
    allocation_size: u64,
    ranges: Vec<VulkanMemoryRange>,
}

fn try_reserve_elements<T>(
    values: &mut Vec<T>,
    additional: usize,
) -> Result<(), AshVulkanMemoryError> {
    values.try_reserve(additional)
        .map_err(|_| AshVulkanMemoryError::MetadataAllocationFailure)
}

fn reserve_pool_slot<T>(pool: &mut Vec<T>) -> Result<(), AshVulkanMemoryError> {
    try_reserve_elements(pool, 1)
}

fn can_add_pool_block(pool_bytes: u64, block_bytes: u64, pool_limit: u64) -> bool {
    pool_bytes.checked_add(block_bytes)
        .is_some_and(|total| total <= pool_limit)
}

fn split_vulkan_memory_budget(total_budget_bytes: u64) -> Option<(u64, u64)> {
    if total_budget_bytes == 0 {
        return None;
    }
    let pool_reserve = vulkan_memory_pool_reserve_for_budget(total_budget_bytes);
    let live_backing_budget = total_budget_bytes.checked_sub(pool_reserve)?;
    (live_backing_budget != 0).then_some((pool_reserve, live_backing_budget))
}

impl VulkanFreeRangeAllocator {
    fn try_new(allocation_size: u64) -> Result<Self, AshVulkanMemoryError> {
        let mut ranges = Vec::new();
        if allocation_size != 0 {
            try_reserve_elements(&mut ranges, 1)?;
            ranges.push(VulkanMemoryRange {
                offset: 0,
                size: allocation_size,
                allocated: false,
            });
        }
        Ok(Self { allocation_size, ranges })
    }

    #[cfg(test)]
    fn new(allocation_size: u64) -> Self {
        Self::try_new(allocation_size).expect("test allocator metadata allocation")
    }

    fn try_allocate_range(
        &mut self,
        size: u64,
        alignment: u64,
    ) -> Result<Option<u64>, AshVulkanMemoryError> {
        if size == 0 || alignment == 0 {
            return Ok(None);
        }

        let Some((index, start, range_end, aligned, allocation_end)) =
            self.ranges.iter().enumerate().find_map(|(index, range)| {
                if range.allocated {
                    return None;
                }
                let end = range.offset.checked_add(range.size)?;
                let aligned = align_up(range.offset, alignment)?;
                let allocation_end = aligned.checked_add(size)?;
                (allocation_end <= end).then_some((
                    index, range.offset, end, aligned, allocation_end,
                ))
            })
        else {
            return Ok(None);
        };

        let prefix = aligned - start;
        let suffix = range_end - allocation_end;
        let additional = (if prefix != 0 { 1usize } else { 0 })
            + (if suffix != 0 { 1usize } else { 0 });

        // This is the only allocation point in the allocation path. Reserve
        // every needed partition slot before changing ownership metadata.
        try_reserve_elements(&mut self.ranges, additional)?;

        if prefix != 0 {
            self.ranges[index] = VulkanMemoryRange {
                offset: start,
                size: prefix,
                allocated: false,
            };
            self.ranges.insert(index + 1, VulkanMemoryRange {
                offset: aligned,
                size,
                allocated: true,
            });
            if suffix != 0 {
                self.ranges.insert(index + 2, VulkanMemoryRange {
                    offset: allocation_end,
                    size: suffix,
                    allocated: false,
                });
            }
        } else {
            self.ranges[index] = VulkanMemoryRange {
                offset: aligned,
                size,
                allocated: true,
            };
            if suffix != 0 {
                self.ranges.insert(index + 1, VulkanMemoryRange {
                    offset: allocation_end,
                    size: suffix,
                    allocated: false,
                });
            }
        }

        Ok(Some(aligned))
    }

    /// Test-only compatibility helper. Production always uses the fallible API.
    #[cfg(test)]
    fn allocate_range(&mut self, size: u64, alignment: u64) -> Option<u64> {
        self.try_allocate_range(size, alignment).ok().flatten()
    }

    /// Release never allocates: it coalesces into an existing partition slot.
    fn release_range(&mut self, offset: u64, size: u64) -> bool {
        let Some(mut index) = self.ranges.iter().position(|range| range.offset == offset) else {
            return false;
        };
        if size == 0 || !self.ranges[index].allocated || self.ranges[index].size != size {
            return false;
        }

        self.ranges[index].allocated = false;

        if index > 0 {
            let previous = self.ranges[index - 1];
            let current = self.ranges[index];
            if !previous.allocated
                && previous.offset.checked_add(previous.size) == Some(current.offset)
            {
                self.ranges[index - 1].size += current.size;
                self.ranges.remove(index);
                index -= 1;
            }
        }

        if index + 1 < self.ranges.len() {
            let current = self.ranges[index];
            let next = self.ranges[index + 1];
            if !next.allocated
                && current.offset.checked_add(current.size) == Some(next.offset)
            {
                self.ranges[index].size += next.size;
                self.ranges.remove(index + 1);
            }
        }
        true
    }

    fn is_completely_free(&self) -> bool {
        self.allocation_size == 0 && self.ranges.is_empty()
            || self.ranges.len() == 1
                && self.ranges[0].offset == 0
                && self.ranges[0].size == self.allocation_size
                && !self.ranges[0].allocated
    }

    #[cfg(test)]
    fn partition_is_valid(&self) -> bool {
        let mut cursor = 0u64;
        for range in &self.ranges {
            if range.size == 0 || range.offset != cursor {
                return false;
            }
            let Some(end) = range.offset.checked_add(range.size) else {
                return false;
            };
            cursor = end;
        }
        cursor == self.allocation_size
    }
}

impl VulkanMemoryBlock {
    fn try_allocate_range(
        &self,
        size: u64,
        alignment: u64,
    ) -> Result<Option<u64>, AshVulkanMemoryError> {
        lock_recover(&self.free_ranges).try_allocate_range(size, alignment)
    }

    fn release_range(&self, offset: u64, size: u64) {
        let _ = lock_recover(&self.free_ranges).release_range(offset, size);
    }

    fn is_completely_free(&self) -> bool {
        lock_recover(&self.free_ranges).is_completely_free()
    }
}

impl Drop for VulkanMemoryBlock {
    fn drop(&mut self) {
        // The Arc and all allocator metadata are created before VkDeviceMemory.
        // Failed allocation/mapping therefore drops an uninitialized shell and
        // cannot leak a partially-created Vulkan memory object.
        if !self.initialized {
            return;
        }
        let _device = lock_recover(&self.device_gate);
        unsafe {
            self.device.unmap_memory(self.memory);
            self.device.free_memory(self.memory, None);
        }
    }
}

/// Buffer suballocation in a shared block. Cache maintenance uses absolute
/// VkDeviceMemory offsets; host accesses use the same offset from the base map.
pub struct AshVulkanBufferBacking {
    device_gate: FallibleArc<Mutex<()>>,
    buffer: vk::Buffer,
    block: FallibleArc<VulkanMemoryBlock>,
    memory_offset: u64,
    logical_size: u64,
    allocation_size: u64,
    reserved_size: u64,
    non_coherent_atom_size: u64,
    access: Mutex<()>,
}

// SAFETY: each backing owns a non-overlapping memory subrange and serializes
// mutable host access to that range.
unsafe impl Send for AshVulkanBufferBacking {}
unsafe impl Sync for AshVulkanBufferBacking {}

impl AshVulkanBufferBacking {
    pub fn buffer(&self) -> vk::Buffer { self.buffer }
    pub fn device_memory(&self) -> vk::DeviceMemory { self.block.memory }
    pub fn memory_offset(&self) -> u64 { self.memory_offset }
    pub fn logical_size(&self) -> u64 { self.logical_size }
    pub fn allocation_size(&self) -> u64 { self.allocation_size }
    pub fn memory_type_index(&self) -> u32 { self.block.memory_type_index }
    pub fn memory_properties(&self) -> vk::MemoryPropertyFlags { self.block.memory_properties }
    pub fn is_host_coherent(&self) -> bool {
        self.block.memory_properties.contains(vk::MemoryPropertyFlags::HOST_COHERENT)
    }
    pub fn is_device_local(&self) -> bool {
        self.block.memory_properties.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
    }

    fn validate_range(&self, offset: u64, size: u64) -> Result<(), AshVulkanMemoryError> {
        let end = offset.checked_add(size).ok_or(AshVulkanMemoryError::AddressSpaceOverflow)?;
        if size == 0 || end > self.logical_size {
            return Err(AshVulkanMemoryError::RangeOutOfBounds);
        }
        if usize::try_from(end).is_err() {
            return Err(AshVulkanMemoryError::AddressSpaceOverflow);
        }
        Ok(())
    }

    fn absolute_offset(&self, offset: u64) -> Result<u64, AshVulkanMemoryError> {
        self.memory_offset.checked_add(offset)
            .ok_or(AshVulkanMemoryError::AddressSpaceOverflow)
    }

    fn mapped_pointer_offset(&self, offset: u64) -> Result<usize, AshVulkanMemoryError> {
        usize::try_from(self.absolute_offset(offset)?)
            .map_err(|_| AshVulkanMemoryError::AddressSpaceOverflow)
    }

    fn mapped_range(
        &self,
        offset: u64,
        size: u64,
    ) -> Result<vk::MappedMemoryRange<'static>, AshVulkanMemoryError> {
        self.validate_range(offset, size)?;
        let aligned = align_non_coherent_range(
            self.absolute_offset(offset)?,
            size,
            self.block.allocation_size,
            self.non_coherent_atom_size,
        ).ok_or(AshVulkanMemoryError::RangeOutOfBounds)?;
        Ok(vk::MappedMemoryRange::default()
            .memory(self.block.memory)
            .offset(aligned.offset)
            .size(aligned.size))
    }
}

impl Drop for AshVulkanBufferBacking {
    fn drop(&mut self) {
        let _access = lock_recover(&self.access);
        {
            let _device = lock_recover(&self.device_gate);
            unsafe { self.block.device.destroy_buffer(self.buffer, None); }
        }
        self.block.release_range(self.memory_offset, self.reserved_size);
    }
}

fn align_up(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 { return None; }
    let remainder = value % alignment;
    if remainder == 0 { Some(value) } else { value.checked_add(alignment - remainder) }
}

fn gcd(mut left: u64, mut right: u64) -> u64 {
    while right != 0 {
        let remainder = left % right;
        left = right;
        right = remainder;
    }
    left
}

fn checked_lcm(left: u64, right: u64) -> Option<u64> {
    if left == 0 || right == 0 { return None; }
    (left / gcd(left, right)).checked_mul(right)
}

/// Ash-backed implementation of the shared GPU backing-memory contract.
/// The constructor receives physical-device memory properties and
/// nonCoherentAtomSize queried from the same device as the supplied VkDevice.
pub struct AshVulkanBufferMemoryBackend {
    device: FallibleArc<Device>,
    device_gate: FallibleArc<Mutex<()>>,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    non_coherent_atom_size: u64,
    config: VulkanBufferMemoryConfig,
    pool_max_bytes: u64,
    pool_blocks: Mutex<Vec<FallibleArc<VulkanMemoryBlock>>>,
    // Failure injection is scoped to this allocator/device, never process-global.
    next_allocation_failpoint: AtomicUsize,
}

fn trim_idle_pool_entry<T>(
    pool: &mut Vec<FallibleArc<T>>,
    block: &FallibleArc<T>,
    is_completely_free: impl FnOnce(&T) -> bool,
) -> bool {
    if !is_completely_free(&**block) {
        return false;
    }
    let Some(index) = pool.iter().position(|candidate| FallibleArc::ptr_eq(candidate, block)) else {
    return false;
    };
    pool.remove(index);
    true
}


impl AshVulkanBufferMemoryBackend {
    fn arm_allocation_failpoint(&self, stage: u32) -> bool {
        if !cfg!(debug_assertions) || stage == 0 || stage > VULKAN_ALLOC_FAILPOINT_MAX {
            return false;
        }
        self.next_allocation_failpoint.compare_exchange(
            0, stage as usize, Ordering::AcqRel, Ordering::Acquire,
        ).is_ok()
    }

    fn take_allocation_failpoint(&self, stage: u32) -> bool {
        self.next_allocation_failpoint.compare_exchange(
            stage as usize, 0, Ordering::AcqRel, Ordering::Acquire,
        ).is_ok()
    }

    fn create_memory_block(
        &self,
        choice: MemoryTypeChoice,
        allocation_size: u64,
        dedicated_buffer: Option<vk::Buffer>,
    ) -> Result<FallibleArc<VulkanMemoryBlock>, AshVulkanMemoryError> {
        if allocation_size == 0 {
            return Err(AshVulkanMemoryError::InvalidAllocation);
        }

        // Allocate the shared block shell fallibly before asking Vulkan for
        // device memory. OOM returns MetadataAllocationFailure without any
        // Vulkan handle having been acquired.
        let free_ranges = VulkanFreeRangeAllocator::try_new(allocation_size)?;
        let mut block = FallibleArc::try_new(VulkanMemoryBlock {
            device: FallibleArc::clone(&self.device),
            device_gate: FallibleArc::clone(&self.device_gate),
            memory: vk::DeviceMemory::null(),
            mapped: NonNull::dangling(),
            initialized: false,
            allocation_size,
            memory_type_index: choice.index,
            memory_properties: choice.properties,
            free_ranges: Mutex::new(free_ranges),
        }).map_err(|_| AshVulkanMemoryError::MetadataAllocationFailure)?;

        let _device = lock_recover(&self.device_gate);
        if self.take_allocation_failpoint(VULKAN_ALLOC_FAILPOINT_ALLOCATE_MEMORY) {
            return Err(injected_device_memory_error());
        }
        let memory = match dedicated_buffer {
            Some(buffer) => {
                let mut dedicated_info =
                    vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
                let allocation_info = vk::MemoryAllocateInfo::default()
                    .allocation_size(allocation_size)
                    .memory_type_index(choice.index)
                    .push_next(&mut dedicated_info);
                unsafe {
                    self.device.allocate_memory(&allocation_info, None)
                        .map_err(AshVulkanMemoryError::Vulkan)?
                }
            }
            None => {
                let allocation_info = vk::MemoryAllocateInfo::default()
                    .allocation_size(allocation_size)
                    .memory_type_index(choice.index);
                unsafe {
                    self.device.allocate_memory(&allocation_info, None)
                        .map_err(AshVulkanMemoryError::Vulkan)?
                }
            }
        };

        if self.take_allocation_failpoint(VULKAN_ALLOC_FAILPOINT_MAP_MEMORY) {
            unsafe { self.device.free_memory(memory, None); }
            return Err(injected_device_memory_error());
        }

        let mapped_ptr = match unsafe {
            self.device.map_memory(memory, 0, allocation_size, vk::MemoryMapFlags::empty())
        } {
            Ok(pointer) => pointer,
            Err(error) => {
                unsafe { self.device.free_memory(memory, None) };
                return Err(AshVulkanMemoryError::Vulkan(error));
            }
        };
        let mapped = match NonNull::new(mapped_ptr.cast::<u8>()) {
            Some(pointer) => pointer,
            None => {
                unsafe {
                    self.device.unmap_memory(memory);
                    self.device.free_memory(memory, None);
                }
                return Err(AshVulkanMemoryError::NullMappedPointer);
            }
        };

        if self.take_allocation_failpoint(VULKAN_ALLOC_FAILPOINT_MAPPED_BLOCK_READY) {
            unsafe {
                self.device.unmap_memory(memory);
                self.device.free_memory(memory, None);
            }
            return Err(injected_device_memory_error());
        }

        let Some(block_mut) = block.get_mut() else {
            // This is not expected for a newly-created owner, but keep the Vulkan
            // allocation transactional if ownership assumptions ever change.
            unsafe {
                self.device.unmap_memory(memory);
                self.device.free_memory(memory, None);
            }
            return Err(AshVulkanMemoryError::InvalidAllocation);
        };
        block_mut.memory = memory;
        block_mut.mapped = mapped;
        block_mut.initialized = true;
        Ok(block)
    }


/// Remove a fully returned pool block. The pool lock is deliberately
    /// acquired before inspecting its free ranges, matching allocation's
    /// pool -> range lock order and preventing a concurrent allocation from
    /// reusing the block between the empty check and removal.
    fn trim_idle_pool_block(&self, block: &FallibleArc<VulkanMemoryBlock>) {
        let mut pool = lock_recover(&self.pool_blocks);
        let _ = trim_idle_pool_entry(
            &mut pool,
            block,
            VulkanMemoryBlock::is_completely_free,
        );
    }

    fn reserve_memory_range(
        &self,
        choice: MemoryTypeChoice,
        reserved_size: u64,
        alignment: u64,
    ) -> Result<(FallibleArc<VulkanMemoryBlock>, u64), AshVulkanMemoryError> {
        if reserved_size == 0 || alignment == 0 {
            return Err(AshVulkanMemoryError::InvalidAllocation);
        }
        let mut pool = lock_recover(&self.pool_blocks);
        for block in pool.iter() {
            if block.memory_type_index == choice.index {
                if let Some(offset) = block.try_allocate_range(reserved_size, alignment)? {
                    return Ok((FallibleArc::clone(block), offset));
                }
            }
        }

        let pool_bytes = pool.iter().try_fold(0u64, |total, block| {
            total.checked_add(block.allocation_size)
        }).ok_or(AshVulkanMemoryError::AddressSpaceOverflow)?;
        let can_pool = reserved_size <= VULKAN_MEMORY_POOL_BLOCK_BYTES
            && alignment <= VULKAN_MEMORY_POOL_BLOCK_BYTES
            && can_add_pool_block(
                pool_bytes,
                VULKAN_MEMORY_POOL_BLOCK_BYTES,
                self.pool_max_bytes,
            );
        if can_pool {
            // Reserve before allocate_memory/map_memory: push below is now
            // guaranteed not to allocate after a Vulkan block has been created.
            reserve_pool_slot(&mut pool)?;
            let block = self.create_memory_block(
                choice, VULKAN_MEMORY_POOL_BLOCK_BYTES, None,
            )?;
            let Some(offset) = block.try_allocate_range(reserved_size, alignment)? else {
                return Err(AshVulkanMemoryError::InvalidAllocation);
            };
            pool.push(FallibleArc::clone(&block));
            return Ok((block, offset));
        }

        // Large or pressure-constrained requests get dedicated memory that is
        // destroyed with the backing instead of permanently expanding the pool.
        drop(pool);
        let dedicated_size = align_up(reserved_size, alignment)
            .ok_or(AshVulkanMemoryError::AddressSpaceOverflow)?;
        let block = self.create_memory_block(choice, dedicated_size, None)?;
        let Some(offset) = block.try_allocate_range(reserved_size, alignment)? else {
            return Err(AshVulkanMemoryError::InvalidAllocation);
        };
        Ok((block, offset))
    }

    pub(crate) fn new(
        device: FallibleArc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        config: VulkanBufferMemoryConfig,
    ) -> Result<Self, AshVulkanMemoryError> {
        if non_coherent_atom_size == 0 || !config.validate() {
            return Err(AshVulkanMemoryError::InvalidConfiguration);
        }
        Ok(Self {
            device,
            device_gate: FallibleArc::try_new(Mutex::new(()))
                .map_err(|_| AshVulkanMemoryError::MetadataAllocationFailure)?,
            memory_properties,
            non_coherent_atom_size,
            config,
            // Pooling stays disabled unless the manager factory reserves
            // a separate pool allowance from the caller's total GPU budget.
            pool_max_bytes: 0,
            pool_blocks: Mutex::new(Vec::new()),
            next_allocation_failpoint: AtomicUsize::new(0),
        })
    }

    /// Set the maximum whole-block memory reserve. The value is rounded down
    /// to full pool blocks; zero disables pooling and uses dedicated backing.
    pub fn with_pool_limit(mut self, max_bytes: u64) -> Self {
        self.pool_max_bytes = (max_bytes.min(VULKAN_MEMORY_POOL_MAX_BYTES)
            / VULKAN_MEMORY_POOL_BLOCK_BYTES) * VULKAN_MEMORY_POOL_BLOCK_BYTES;
        self
    }

    pub(crate) fn default_config(
        device: FallibleArc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
    ) -> Result<Self, AshVulkanMemoryError> {
        Self::new(
            device,
            memory_properties,
            non_coherent_atom_size,
            VulkanBufferMemoryConfig::default(),
        )
    }

    pub fn memory_type_for_requirements(
        &self,
        memory_type_bits: u32,
    ) -> Result<MemoryTypeChoice, AshVulkanMemoryError> {
        choose_memory_type(
            &self.memory_properties,
            memory_type_bits,
            self.config.required_memory,
            self.config.preferred_memory,
        )
        .ok_or(AshVulkanMemoryError::NoCompatibleMemoryType)
    }
}

/// Construct the live Ash-backed buffer allocator and bind it to one
/// generation-aware Tegra GPU address space. The returned manager owns every
/// VkBuffer/VkDeviceMemory backing and the metadata mappings that authorize it.
/// The caller must keep the VkDevice alive and retire queue submissions through
/// TegraGpuMemoryManager's prepare/commit/complete fence protocol.
pub(crate) fn create_ash_vulkan_tegra_gpu_memory_manager(
    device: FallibleArc<Device>,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    non_coherent_atom_size: u64,
    gpu_va_base: u64,
    page_size: u32,
    page_count: u64,
    budget_bytes: u64,
) -> Result<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>, AshVulkanMemoryError> {
    if page_size == 0
        || !page_size.is_power_of_two()
        || gpu_va_base % u64::from(page_size) != 0
        || page_count == 0
        || budget_bytes == 0
    {
        return Err(AshVulkanMemoryError::InvalidConfiguration);
    }
    // Account the maximum physical pool reserve separately from live
    // suballocation bytes. Since every shared block is bounded by this reserve
    // and dedicated blocks are charged at their exact rounded size, the sum of
    // physical VkDeviceMemory allocations cannot exceed the caller's budget.
    let (pool_reserve, live_backing_budget) = split_vulkan_memory_budget(budget_bytes)
        .ok_or(AshVulkanMemoryError::InvalidConfiguration)?;
    let backend = AshVulkanBufferMemoryBackend::default_config(
        device, memory_properties, non_coherent_atom_size,
    )?.with_pool_limit(pool_reserve);
    let address_space = TegraGpuAddressSpace::new();
    address_space.add_va_region(gpu_va_base, page_size, page_count)
        .map_err(AshVulkanMemoryError::AddressSpace)?;
    TegraGpuMemoryManager::new(backend, address_space, page_size, live_backing_budget)
        .ok_or(AshVulkanMemoryError::ManagerInitializationFailed)
}

impl GpuMemoryBackend for AshVulkanBufferMemoryBackend {
    type Backing = AshVulkanBufferBacking;
    type Error = AshVulkanMemoryError;

    fn allocate(
        &self,
        byte_len: u64,
        alignment: u64,
    ) -> Result<Self::Backing, Self::Error> {
        if byte_len == 0 || alignment == 0 {
            return Err(AshVulkanMemoryError::InvalidAllocation);
        }

        // Create and inspect the buffer under the device gate. Release the gate
        // before reserve_memory_range because pool-block creation takes it too.
        let (buffer, requirements, choice, requires_dedicated_allocation) = {
            let _device = lock_recover(&self.device_gate);
            if self.take_allocation_failpoint(VULKAN_ALLOC_FAILPOINT_CREATE_BUFFER) {
                return Err(injected_device_memory_error());
            }
            let create_info = vk::BufferCreateInfo::default()
                .size(byte_len)
                .usage(self.config.buffer_usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            let buffer = unsafe {
                self.device.create_buffer(&create_info, None)
                    .map_err(AshVulkanMemoryError::Vulkan)?
            };

            // Vulkan 1.1 requirements2 reports whether a resource must be bound
            // to a dedicated allocation. Such buffers must never enter a pool.
            let requirements_info =
                vk::BufferMemoryRequirementsInfo2::default().buffer(buffer);
            let mut dedicated_requirements = vk::MemoryDedicatedRequirements::default();
            let mut requirements2 =
                vk::MemoryRequirements2::default().push_next(&mut dedicated_requirements);
            unsafe {
                self.device.get_buffer_memory_requirements2(
                    &requirements_info, &mut requirements2,
                );
            }
            let requirements = requirements2.memory_requirements;
            if requirements.size < byte_len || requirements.alignment == 0 {
                unsafe { self.device.destroy_buffer(buffer, None) };
                return Err(AshVulkanMemoryError::InvalidAllocation);
            }
            let choice = match self.memory_type_for_requirements(requirements.memory_type_bits) {
                Ok(choice) => choice,
                Err(error) => {
                    unsafe { self.device.destroy_buffer(buffer, None) };
                    return Err(error);
                }
            };
            (
                buffer,
                requirements,
                choice,
                dedicated_requirements.requires_dedicated_allocation == vk::TRUE,
            )
        };

        // All three constraints matter: guest alignment, Vulkan binding
        // alignment, and nonCoherentAtomSize. Atom-aligned suballocation
        // boundaries prevent cache maintenance from touching adjacent buffers.
        let suballocation_alignment = match checked_lcm(requirements.alignment, alignment)
            .and_then(|value| checked_lcm(value, self.non_coherent_atom_size))
        {
            Some(value) => value,
            None => {
                let _device = lock_recover(&self.device_gate);
                unsafe { self.device.destroy_buffer(buffer, None) };
                return Err(AshVulkanMemoryError::AddressSpaceOverflow);
            }
        };
        let reserved_size = match align_up(requirements.size, suballocation_alignment) {
            Some(value) => value,
            None => {
                let _device = lock_recover(&self.device_gate);
                unsafe { self.device.destroy_buffer(buffer, None) };
                return Err(AshVulkanMemoryError::AddressSpaceOverflow);
            }
        };

        let (block, memory_offset) = if requires_dedicated_allocation {
            // Dedicated allocations are sized to the padded range so
            // non-coherent cache operations remain atom-safe at allocation end.
            let block = match self.create_memory_block(
                choice, reserved_size, Some(buffer),
            ) {
                Ok(block) => block,
                Err(error) => {
                    let _device = lock_recover(&self.device_gate);
                    unsafe { self.device.destroy_buffer(buffer, None) };
                    return Err(error);
                }
            };
            match block.try_allocate_range(reserved_size, suballocation_alignment) {
                Ok(Some(offset)) => (block, offset),
                Ok(None) => {
                    let _device = lock_recover(&self.device_gate);
                    unsafe { self.device.destroy_buffer(buffer, None) };
                    return Err(AshVulkanMemoryError::InvalidAllocation);
                }
                Err(error) => {
                    let _device = lock_recover(&self.device_gate);
                    unsafe { self.device.destroy_buffer(buffer, None) };
                    return Err(error);
                }
            }
        } else {
            match self.reserve_memory_range(
                choice, reserved_size, suballocation_alignment,
            ) {
                Ok(reservation) => reservation,
                Err(error) => {
                    let _device = lock_recover(&self.device_gate);
                    unsafe { self.device.destroy_buffer(buffer, None) };
                    return Err(error);
                }
            }
        };

        let bind_result = {
            let _device = lock_recover(&self.device_gate);
            if self.take_allocation_failpoint(VULKAN_ALLOC_FAILPOINT_BIND_BUFFER_MEMORY) {
                Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
            } else {
                unsafe { self.device.bind_buffer_memory(buffer, block.memory, memory_offset) }
            }
        };
        if let Err(error) = bind_result {
            {
                let _device = lock_recover(&self.device_gate);
                unsafe { self.device.destroy_buffer(buffer, None) };
            }
            block.release_range(memory_offset, reserved_size);
            self.trim_idle_pool_block(&block);
            return Err(AshVulkanMemoryError::Vulkan(error));
        }

        Ok(AshVulkanBufferBacking {
            device_gate: FallibleArc::clone(&self.device_gate),
            buffer,
            block,
            memory_offset,
            logical_size: byte_len,
            allocation_size: requirements.size,
            reserved_size,
            non_coherent_atom_size: self.non_coherent_atom_size,
            access: Mutex::new(()),
        })
    }
    fn release(&self, backing: Self::Backing) {
        let block = FallibleArc::clone(&backing.block);
        drop(backing);
        self.trim_idle_pool_block(&block);
    }

    fn backing_allocation_size(&self, backing: &Self::Backing, _logical_size: u64) -> u64 {
        backing.reserved_size
    }

    fn native_resource_info(&self, backing: &Self::Backing) -> Option<(u64, u64)> {
        // Match the manager's charged bytes and the C++ cache's accounting:
        // expose the atom/alignment-padded reserved range, not just Vulkan's
        // raw buffer requirement size.
        Some((backing.buffer.as_raw(), backing.reserved_size))
    }

    fn inject_allocation_failure_for_testing(&self, stage: u32) -> bool {
        self.arm_allocation_failpoint(stage)
    }

    fn backing_pool_stats(&self) -> Option<GpuBackingPoolStats> {
        let pool = lock_recover(&self.pool_blocks);
        let mut stats = GpuBackingPoolStats {
            block_count: pool.len(),
            allocated_bytes: 0,
            idle_block_count: 0,
        };
        for block in pool.iter() {
            stats.allocated_bytes = stats.allocated_bytes.saturating_add(block.allocation_size);
            if block.is_completely_free() {
                stats.idle_block_count += 1;
            }
        }
        Some(stats)
    }

    fn cpu_write(
        &self,
        backing: &Self::Backing,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), Self::Error> {
        let size = u64::try_from(bytes.len())
            .map_err(|_| AshVulkanMemoryError::AddressSpaceOverflow)?;
        backing.validate_range(offset, size)?;
        let mapped_offset = backing.mapped_pointer_offset(offset)?;
        let _access = lock_recover(&backing.access);
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                backing.block.mapped.as_ptr().add(mapped_offset),
                bytes.len(),
            );
        }
        Ok(())
    }

    fn cpu_write_with(
        &self,
        backing: &Self::Backing,
        offset: u64,
        size: u64,
        writer: impl FnOnce(&mut [u8]) -> Result<(), i32>,
    ) -> Result<Result<(), i32>, Self::Error> {
        backing.validate_range(offset, size)?;
        if size > isize::MAX as u64 {
            return Err(AshVulkanMemoryError::AddressSpaceOverflow);
        }
        let mapped_offset = backing.mapped_pointer_offset(offset)?;
        let size = usize::try_from(size)
            .map_err(|_| AshVulkanMemoryError::AddressSpaceOverflow)?;
        let _access = lock_recover(&backing.access);
        // SAFETY: the backing owns a non-overlapping subrange of the persistently
        // mapped block, validate_range checks the logical end, and the allocator
        // pads each reservation to a non-coherent atom boundary.
        let mapped = unsafe {
            core::slice::from_raw_parts_mut(
                backing.block.mapped.as_ptr().add(mapped_offset), size,
            )
        };
        Ok(writer(mapped))
    }

    fn cpu_read(
        &self,
        backing: &Self::Backing,
        offset: u64,
        output: &mut [u8],
    ) -> Result<(), Self::Error> {
        let size = u64::try_from(output.len())
            .map_err(|_| AshVulkanMemoryError::AddressSpaceOverflow)?;
        backing.validate_range(offset, size)?;
        let mapped_offset = backing.mapped_pointer_offset(offset)?;
        let _access = lock_recover(&backing.access);
        unsafe {
            core::ptr::copy_nonoverlapping(
                backing.block.mapped.as_ptr().add(mapped_offset),
                output.as_mut_ptr(),
                output.len(),
            );
        }
        Ok(())
    }

    fn flush_cpu_writes(
        &self,
        backing: &Self::Backing,
        offset: u64,
        size: u64,
    ) -> Result<(), Self::Error> {
        backing.validate_range(offset, size)?;
        if self.take_allocation_failpoint(VULKAN_ALLOC_FAILPOINT_FLUSH_UPLOAD) {
            return Err(injected_device_memory_error());
        }
        if backing.is_host_coherent() {
            return Ok(());
        }
        let range = backing.mapped_range(offset, size)?;
        let _access = lock_recover(&backing.access);
        let _device = lock_recover(&backing.device_gate);
        unsafe {
            self.device.flush_mapped_memory_ranges(&[range])
                .map_err(AshVulkanMemoryError::Vulkan)?;
        }
        Ok(())
    }

    fn invalidate_cpu_reads(
        &self,
        backing: &Self::Backing,
        offset: u64,
        size: u64,
    ) -> Result<(), Self::Error> {
        backing.validate_range(offset, size)?;
        if backing.is_host_coherent() {
            return Ok(());
        }
        let range = backing.mapped_range(offset, size)?;
        let _access = lock_recover(&backing.access);
        let _device = lock_recover(&backing.device_gate);
        unsafe {
            self.device.invalidate_mapped_memory_ranges(&[range])
                .map_err(AshVulkanMemoryError::Vulkan)?;
        }
        Ok(())
    }
}

pub const fn abi_self_check() -> bool {
    vk::WHOLE_SIZE == u64::MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_memory_properties() -> vk::PhysicalDeviceMemoryProperties {
        let mut properties = vk::PhysicalDeviceMemoryProperties::default();
        properties.memory_type_count = 3;
        properties.memory_types[0].property_flags = vk::MemoryPropertyFlags::HOST_VISIBLE;
        properties.memory_types[1].property_flags =
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        properties.memory_types[2].property_flags = vk::MemoryPropertyFlags::HOST_VISIBLE
            | vk::MemoryPropertyFlags::HOST_COHERENT
            | vk::MemoryPropertyFlags::DEVICE_LOCAL;
        properties
    }

    #[test]
    fn pool_reserve_is_budget_bounded_and_rounded_to_whole_blocks() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(vulkan_memory_pool_reserve_for_budget(64 * MIB), 0);
        assert_eq!(vulkan_memory_pool_reserve_for_budget(128 * MIB), 4 * MIB);
        assert_eq!(vulkan_memory_pool_reserve_for_budget(512 * MIB), 16 * MIB);
        assert_eq!(vulkan_memory_pool_reserve_for_budget(1024 * MIB), 32 * MIB);
        assert_eq!(vulkan_memory_pool_reserve_for_budget(4 * 1024 * MIB), 64 * MIB);
        assert!(vulkan_memory_pool_reserve_for_budget(u64::MAX) <= VULKAN_MEMORY_POOL_MAX_BYTES);
        assert_eq!(vulkan_memory_pool_reserve_for_budget(128 * MIB) % VULKAN_MEMORY_POOL_BLOCK_BYTES, 0);
    }

    #[test]
    fn free_range_allocator_splits_and_reuses_aligned_holes() {
        let mut allocator = VulkanFreeRangeAllocator::new(256);
        assert_eq!(allocator.allocate_range(48, 16), Some(0));
        assert_eq!(allocator.allocate_range(32, 64), Some(64));
        assert_eq!(allocator.allocate_range(64, 32), Some(96));
        assert!(allocator.release_range(64, 32));
        assert_eq!(allocator.allocate_range(32, 16), Some(48));
    }

    #[test]
    fn free_range_allocator_coalesces_both_neighbors() {
        let mut allocator = VulkanFreeRangeAllocator::new(256);
        let a = allocator.allocate_range(64, 1).unwrap();
        let b = allocator.allocate_range(64, 1).unwrap();
        let c = allocator.allocate_range(64, 1).unwrap();
        let d = allocator.allocate_range(64, 1).unwrap();
        assert_eq!((a, b, c, d), (0, 64, 128, 192));
        assert!(allocator.release_range(b, 64));
        assert!(allocator.release_range(d, 64));
        assert!(allocator.release_range(c, 64));
        assert!(allocator.release_range(a, 64));
        assert_eq!(allocator.allocate_range(256, 1), Some(0));
    }

    #[test]
    fn free_range_allocator_rejects_duplicate_and_overlapping_releases_atomically() {
        let mut allocator = VulkanFreeRangeAllocator::new(128);
        let start = allocator.allocate_range(64, 1).unwrap();
        assert_eq!(start, 0);
        assert!(allocator.release_range(start, 64));
        assert!(!allocator.release_range(start, 64));
        assert!(!allocator.release_range(32, 32));
        assert_eq!(allocator.allocate_range(128, 1), Some(0));
    }

    #[test]
    fn free_range_allocator_rejects_partial_or_wrong_sized_live_releases() {
        let mut allocator = VulkanFreeRangeAllocator::new(256);
        let first = allocator.allocate_range(64, 64).unwrap();
        let second = allocator.allocate_range(64, 64).unwrap();
        assert_eq!((first, second), (0, 64));

        // These ranges are inside live reservations but do not match their
        // original offset/size. They must not become visible as free space.
        assert!(!allocator.release_range(first + 16, 16));
        assert!(!allocator.release_range(first, 32));
        assert!(!allocator.release_range(second, 128));
        assert_eq!(allocator.allocate_range(129, 1), None);

        assert!(allocator.release_range(first, 64));
        assert!(allocator.release_range(second, 64));
        assert!(allocator.is_completely_free());
        assert_eq!(allocator.allocate_range(256, 1), Some(0));
    }

    #[test]
    fn free_range_allocator_rejects_overflow_and_out_of_bounds_ranges() {
        let mut allocator = VulkanFreeRangeAllocator::new(128);
        assert_eq!(allocator.allocate_range(0, 1), None);
        assert_eq!(allocator.allocate_range(1, 0), None);
        assert!(!allocator.release_range(0, 0));
        assert!(!allocator.release_range(u64::MAX, 2));
        assert!(!allocator.release_range(120, 16));
        assert_eq!(allocator.allocate_range(128, 1), Some(0));
        assert_eq!(allocator.allocate_range(1, 1), None);
    }

    #[test]
    fn free_range_allocator_reports_empty_only_after_every_backing_is_released() {
        let mut allocator = VulkanFreeRangeAllocator::new(256);
        assert!(allocator.is_completely_free());
        let first = allocator.allocate_range(64, 64).unwrap();
        let second = allocator.allocate_range(128, 64).unwrap();
        assert!(!allocator.is_completely_free());
        assert!(allocator.release_range(first, 64));
        assert!(!allocator.is_completely_free());
        assert!(allocator.release_range(second, 128));
        assert!(allocator.is_completely_free());
    }

    #[test]
    fn alignment_helpers_support_non_power_of_two_and_reject_overflow() {
        assert_eq!(align_up(17, 6), Some(18));
        assert_eq!(align_up(18, 6), Some(18));
        assert_eq!(align_up(u64::MAX, 2), None);
        assert_eq!(align_up(1, 0), None);
        assert_eq!(checked_lcm(4096, 64), Some(4096));
        assert_eq!(checked_lcm(6, 10), Some(30));
        assert_eq!(checked_lcm(u64::MAX, u64::MAX - 1), None);
    }

    #[test]
    fn chooses_the_best_compatible_host_visible_type() {
        let properties = test_memory_properties();
        let choice = choose_memory_type(
            &properties,
            0b111,
            vk::MemoryPropertyFlags::HOST_VISIBLE,
            vk::MemoryPropertyFlags::HOST_COHERENT | vk::MemoryPropertyFlags::DEVICE_LOCAL,
        ).unwrap();
        assert_eq!(choice.index, 2);
        assert!(choice.properties.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL));
    }

    #[test]
    fn rejects_memory_types_that_do_not_satisfy_required_flags() {
        let properties = test_memory_properties();
        assert_eq!(
            choose_memory_type(
                &properties, 0b001, vk::MemoryPropertyFlags::DEVICE_LOCAL,
                vk::MemoryPropertyFlags::HOST_VISIBLE,
            ),
            None
        );
        assert_eq!(
            choose_memory_type(
                &properties, 0, vk::MemoryPropertyFlags::HOST_VISIBLE,
                vk::MemoryPropertyFlags::HOST_COHERENT,
            ),
            None
        );
    }

    #[test]
    fn non_coherent_ranges_round_down_up_and_use_whole_size_at_end() {
        assert_eq!(
            align_non_coherent_range(65, 2, 4096, 64),
            Some(AlignedNonCoherentRange { offset: 64, size: 64 })
        );
        assert_eq!(
            align_non_coherent_range(4090, 6, 4096, 64),
            Some(AlignedNonCoherentRange { offset: 4032, size: vk::WHOLE_SIZE })
        );
        assert_eq!(
            align_non_coherent_range(128, 64, 4096, 64),
            Some(AlignedNonCoherentRange { offset: 128, size: 64 })
        );
    }

    #[test]
    fn non_coherent_ranges_reject_overflow_empty_and_out_of_bounds() {
        assert_eq!(align_non_coherent_range(0, 0, 4096, 64), None);
        assert_eq!(align_non_coherent_range(u64::MAX, 2, 4096, 64), None);
        assert_eq!(align_non_coherent_range(4095, 2, 4096, 64), None);
        assert_eq!(align_non_coherent_range(0, 1, 4096, 0), None);
    }

    #[test]
    fn backend_config_requires_host_visible_memory_and_buffer_usage() {
        let mut config = VulkanBufferMemoryConfig::default();
        assert!(config.validate());
        config.required_memory = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        assert!(!config.validate());
        config.required_memory = vk::MemoryPropertyFlags::HOST_VISIBLE;
        config.buffer_usage = vk::BufferUsageFlags::empty();
        assert!(!config.validate());
    }

    #[test]
    fn free_range_allocator_survives_deterministic_fragmentation_and_full_reclaim() {
        const BLOCK_BYTES: u64 = 64 * 1024;
        const ALIGNMENTS: [u64; 6] = [1, 3, 8, 24, 64, 256];
        let mut allocator = VulkanFreeRangeAllocator::new(BLOCK_BYTES);
        let mut live: Vec<(u64, u64)> = Vec::new();

        for step in 0..1024u64 {
            if step % 7 == 6 && !live.is_empty() {
                let release_index = (step as usize / 7) % live.len();
                let (offset, size) = live.remove(release_index);
                assert!(allocator.release_range(offset, size));
            }

            let size = 1 + ((step * 97) % 1024);
            let alignment = ALIGNMENTS[step as usize % ALIGNMENTS.len()];
            if let Some(offset) = allocator.allocate_range(size, alignment) {
                assert_eq!(offset % alignment, 0);
                assert!(offset.checked_add(size).is_some_and(|end| end <= BLOCK_BYTES));
                for (other_offset, other_size) in &live {
                    let end = offset + size;
                    let other_end = *other_offset + *other_size;
                    assert!(end <= *other_offset || other_end <= offset);
                }
                live.push((offset, size));
            }
        }

        for (offset, size) in live {
            assert!(allocator.release_range(offset, size));
        }
        assert!(allocator.is_completely_free());
        assert_eq!(allocator.allocate_range(BLOCK_BYTES, 1), Some(0));
        assert_eq!(allocator.allocate_range(1, 1), None);
    }


    #[test]
    fn free_range_allocator_keeps_a_canonical_ordered_partition() {
        let mut allocator = VulkanFreeRangeAllocator::new(1024);
        let a = allocator.allocate_range(128, 64).unwrap();
        let b = allocator.allocate_range(96, 128).unwrap();
        // 224 is not aligned to 64, so this request intentionally leaves
        // a 32-byte prefix and validates the three-way split.
        let c = allocator.allocate_range(256, 64).unwrap();
        assert_eq!((a, b, c), (0, 128, 256));
        assert!(allocator.partition_is_valid());

        assert!(allocator.release_range(b, 96));
        assert!(allocator.partition_is_valid());
        assert!(allocator.release_range(a, 128));
        assert!(allocator.partition_is_valid());
        assert!(allocator.release_range(c, 256));
        assert!(allocator.partition_is_valid());
        assert!(allocator.is_completely_free());
        assert_eq!(allocator.ranges.len(), 1);
    }

    #[test]
    fn free_range_release_is_allocation_free_and_coalesces_both_neighbours() {
        let mut allocator = VulkanFreeRangeAllocator::new(512);
        let a = allocator.allocate_range(128, 1).unwrap();
        let b = allocator.allocate_range(128, 1).unwrap();
        let c = allocator.allocate_range(128, 1).unwrap();
        assert_eq!((a, b, c), (0, 128, 256));

        assert!(allocator.release_range(a, 128));
        assert!(allocator.release_range(c, 128));
        let capacity_before_release = allocator.ranges.capacity();
        assert!(allocator.release_range(b, 128));
        assert_eq!(allocator.ranges.capacity(), capacity_before_release);
        assert!(allocator.is_completely_free());
    }

    #[test]
    fn allocator_metadata_reservation_reports_capacity_overflow() {
        let mut values = Vec::<u8>::new();
        assert_eq!(
            try_reserve_elements(&mut values, usize::MAX),
            Err(AshVulkanMemoryError::MetadataAllocationFailure)
        );
        assert!(values.is_empty());
    }

    #[test]
    fn fallible_owner_returns_value_when_control_block_allocation_fails() {
        use core::sync::atomic::AtomicBool;
        struct DropProbe<'a>(&'a AtomicBool);
        impl Drop for DropProbe<'_> {
            fn drop(&mut self) { self.0.store(true, Ordering::SeqCst); }
        }
        let dropped = AtomicBool::new(false);
        let failed = FallibleArc::try_new_with(
            DropProbe(&dropped), |_layout| core::ptr::null_mut(),
        );
        let value = match failed {
            Ok(_) => panic!("injected allocator failure unexpectedly succeeded"),
            Err(value) => value,
        };
        assert!(!dropped.load(Ordering::SeqCst));
        drop(value);
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn fallible_owner_clone_and_drop_preserve_single_final_destructor() {
        use std::sync::atomic::AtomicUsize;
        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        let first = match FallibleArc::try_new(DropCounter(Arc::clone(&drops))) {
            Ok(value) => value,
            Err(_) => panic!("FallibleArc allocation failed"),
        };
        assert_eq!(first.strong_count(), 1);
        let second = FallibleArc::clone(&first);
        assert_eq!(first.strong_count(), 2);
        drop(first);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(second);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fallible_owner_exposes_mutability_only_when_uniquely_owned() {
        let mut first = match FallibleArc::try_new(7u32) {
            Ok(value) => value,
            Err(_) => panic!("FallibleArc allocation failed"),
        };
        *first.get_mut().unwrap() = 11;
        let second = FallibleArc::clone(&first);
        assert!(first.get_mut().is_none());
        assert_eq!(*second, 11);
    }

    #[test]
    fn pool_eviction_keeps_fragmented_blocks_and_removes_only_fully_free_blocks() {
        let block = FallibleArc::try_new(Mutex::new(false)).unwrap();
        let other = FallibleArc::try_new(Mutex::new(true)).unwrap();
        let mut pool = vec![FallibleArc::clone(&block), FallibleArc::clone(&other)];

        assert!(!trim_idle_pool_entry(&mut pool, &block, |state| {
            *state.lock().unwrap()
        }));
        assert_eq!(pool.len(), 2);

        // A reclaimed fragmented block becomes evictable only when the last
        // live allocation has been returned and its neighbours coalesce.
        *block.lock().unwrap() = true;
        assert!(trim_idle_pool_entry(&mut pool, &block, |state| {
            *state.lock().unwrap()
        }));
        assert_eq!(pool.len(), 1);
        assert!(FallibleArc::ptr_eq(&pool[0], &other));
        assert!(!trim_idle_pool_entry(&mut pool, &block, |state| {
            *state.lock().unwrap()
        }));
    }

    #[test]
    fn pool_vector_capacity_is_reserved_before_insertion() {
        let mut pool = Vec::<u32>::new();
        reserve_pool_slot(&mut pool).unwrap();
        assert!(pool.capacity() >= 1);
        pool.push(7);
        assert_eq!(pool, vec![7]);
    }

    #[test]
    fn fragmented_pool_reuses_released_ranges_and_reclaims_the_whole_block() {
        const BLOCK: u64 = 4096;
        let mut allocator = VulkanFreeRangeAllocator::new(BLOCK);
        let first = allocator.allocate_range(1024, 256).unwrap();
        let second = allocator.allocate_range(1024, 256).unwrap();
        let third = allocator.allocate_range(1024, 256).unwrap();
        assert_eq!((first, second, third), (0, 1024, 2048));

        assert!(allocator.release_range(second, 1024));
        let reused = allocator.allocate_range(768, 256).unwrap();
        assert_eq!(reused, second);
        assert!(allocator.release_range(first, 1024));
        assert!(allocator.release_range(third, 1024));
        assert!(allocator.release_range(reused, 768));
        assert!(allocator.is_completely_free());
        assert_eq!(allocator.allocate_range(BLOCK, 1), Some(0));
    }

    #[test]
    fn concurrent_allocations_and_releases_remain_disjoint_and_reclaimable() {
        const THREADS: usize = 8;
        const PER_THREAD: usize = 32;
        const RANGE_SIZE: u64 = 16;
        let allocator = Arc::new(Mutex::new(VulkanFreeRangeAllocator::new(
            (THREADS * PER_THREAD) as u64 * RANGE_SIZE,
        )));

        let workers: Vec<_> = (0..THREADS).map(|_| {
            let allocator = Arc::clone(&allocator);
            std::thread::spawn(move || {
                let mut offsets = Vec::new();
                offsets.try_reserve_exact(PER_THREAD).unwrap();
                for _ in 0..PER_THREAD {
                    let offset = allocator.lock().unwrap()
                        .try_allocate_range(RANGE_SIZE, RANGE_SIZE).unwrap()
                        .expect("pool should have enough space for every worker");
                    offsets.push(offset);
                }
                offsets
            })
        }).collect();

        let mut all_offsets = Vec::new();
        all_offsets.try_reserve_exact(THREADS * PER_THREAD).unwrap();
        for worker in workers {
            all_offsets.extend(worker.join().unwrap());
        }
        all_offsets.sort_unstable();
        assert_eq!(all_offsets.len(), THREADS * PER_THREAD);
        for (index, offset) in all_offsets.iter().copied().enumerate() {
            assert_eq!(offset, index as u64 * RANGE_SIZE);
        }

        let release_workers: Vec<_> = all_offsets.chunks(PER_THREAD).map(|chunk| {
            let allocator = Arc::clone(&allocator);
            let offsets = chunk.to_vec();
            std::thread::spawn(move || {
                for offset in offsets {
                    assert!(allocator.lock().unwrap().release_range(offset, RANGE_SIZE));
                }
            })
        }).collect();
        for worker in release_workers {
            worker.join().unwrap();
        }
        assert!(allocator.lock().unwrap().is_completely_free());
    }

    #[test]
    fn physical_pool_reserve_and_live_budget_never_exceed_total_budget() {
        for total in [
            1u64,
            4 * 1024 * 1024,
            64 * 1024 * 1024,
            128 * 1024 * 1024,
            512 * 1024 * 1024,
            1024 * 1024 * 1024,
            u64::MAX,
        ] {
            let (pool_reserve, live_budget) =
                split_vulkan_memory_budget(total).expect("nonzero budget");
            assert_eq!(pool_reserve.checked_add(live_budget), Some(total));
            assert!(pool_reserve <= VULKAN_MEMORY_POOL_MAX_BYTES);
            assert_eq!(pool_reserve % VULKAN_MEMORY_POOL_BLOCK_BYTES, 0);
            assert!(live_budget > 0);
        }
        assert_eq!(split_vulkan_memory_budget(0), None);
    }

    #[test]
    fn pool_growth_uses_checked_budget_arithmetic() {
        const BLOCK: u64 = 4 * 1024 * 1024;
        assert!(can_add_pool_block(0, BLOCK, BLOCK));
        assert!(!can_add_pool_block(BLOCK, BLOCK, BLOCK));
        assert!(!can_add_pool_block(u64::MAX - 1, BLOCK, u64::MAX));
        assert!(!can_add_pool_block(0, BLOCK, BLOCK - 1));
    }

}
