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
use core::ptr::NonNull;
use std::collections::BTreeMap;
use std::convert::TryFrom;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::tegra_gpu_address_space::{GpuAddressSpaceError, TegraGpuAddressSpace};
use crate::tegra_gpu_memory::{GpuMemoryBackend, TegraGpuMemoryManager};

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
    device: Arc<Device>,
    device_gate: Arc<Mutex<()>>,
    memory: vk::DeviceMemory,
    mapped: NonNull<u8>,
    allocation_size: u64,
    memory_type_index: u32,
    memory_properties: vk::MemoryPropertyFlags,
    free_ranges: Mutex<VulkanFreeRangeAllocator>,
}

// SAFETY: mapped ranges are explicitly suballocated without overlap.
unsafe impl Send for VulkanMemoryBlock {}
unsafe impl Sync for VulkanMemoryBlock {}

#[derive(Debug)]
struct VulkanFreeRangeAllocator {
    allocation_size: u64,
    free_ranges: BTreeMap<u64, u64>,
    /// Exact live reservations. A release is valid only when it matches one
    /// of these entries, preventing partial or forged frees of owned bytes.
    allocated_ranges: BTreeMap<u64, u64>,
}

impl VulkanFreeRangeAllocator {
    fn new(allocation_size: u64) -> Self {
        let mut free_ranges = BTreeMap::new();
        if allocation_size != 0 {
            free_ranges.insert(0, allocation_size);
        }
        Self {
            allocation_size,
            free_ranges,
            allocated_ranges: BTreeMap::new(),
        }
    }

    fn allocate_range(&mut self, size: u64, alignment: u64) -> Option<u64> {
        if size == 0 || alignment == 0 {
            return None;
        }
        let candidate = self.free_ranges.iter().find_map(|(&start, &length)| {
            let aligned = align_up(start, alignment)?;
            let range_end = start.checked_add(length)?;
            let allocation_end = aligned.checked_add(size)?;
            (allocation_end <= range_end).then_some((start, aligned, range_end, allocation_end))
        })?;
        let (start, aligned, range_end, allocation_end) = candidate;
        // The free-range map and live-reservation ledger must agree. Check
        // the predecessor and successor before changing either map so stale
        // free metadata can never create an overlapping live allocation.
        if let Some((&live_start, &live_size)) =
            self.allocated_ranges.range(..=aligned).next_back()
        {
            let Some(live_end) = live_start.checked_add(live_size) else {
                return None;
            };
            if live_end > aligned {
                return None;
            }
        }
        if let Some((&live_start, _)) = self.allocated_ranges.range(aligned..).next() {
            if live_start < allocation_end {
                return None;
            }
        }
        self.free_ranges.remove(&start);
        if aligned > start {
            self.free_ranges.insert(start, aligned - start);
        }
        if allocation_end < range_end {
            self.free_ranges.insert(allocation_end, range_end - allocation_end);
        }
        self.allocated_ranges.insert(aligned, size);
        Some(aligned)
    }

    /// Rejects invalid, overlapping, and duplicate releases without mutation.
    fn is_completely_free(&self) -> bool {
        self.allocated_ranges.is_empty()
            && self.free_ranges.len() == 1
            && self.free_ranges.get(&0).copied() == Some(self.allocation_size)
    }

    fn release_range(&mut self, offset: u64, size: u64) -> bool {
        let Some(end) = offset.checked_add(size) else { return false; };
        if size == 0 || end > self.allocation_size
            || self.allocated_ranges.get(&offset).copied() != Some(size)
        {
            return false;
        }

        let previous = self.free_ranges.range(..=offset).next_back()
            .map(|(&start, &length)| (start, length));
        let next = self.free_ranges.range(offset..).next()
            .map(|(&start, &length)| (start, length));

        let previous_merge = if let Some((start, length)) = previous {
            let Some(previous_end) = start.checked_add(length) else { return false; };
            if previous_end > offset {
                return false;
            }
            (previous_end == offset).then_some(start)
        } else {
            None
        };
        let next_merge = if let Some((start, length)) = next {
            if start < end {
                return false;
            }
            if start == end {
                let Some(merged_end) = start.checked_add(length) else { return false; };
                Some((start, merged_end))
            } else {
                None
            }
        } else {
            None
        };

        let start = previous_merge.unwrap_or(offset);
        let mut merged_end = end;
        if let Some(previous_start) = previous_merge {
            self.free_ranges.remove(&previous_start);
        }
        if let Some((next_start, next_end)) = next_merge {
            self.free_ranges.remove(&next_start);
            merged_end = next_end;
        }
        self.free_ranges.insert(start, merged_end - start);
        self.allocated_ranges.remove(&offset);
        true
    }
}

impl VulkanMemoryBlock {
    fn allocate_range(&self, size: u64, alignment: u64) -> Option<u64> {
        lock_recover(&self.free_ranges).allocate_range(size, alignment)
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
    device_gate: Arc<Mutex<()>>,
    buffer: vk::Buffer,
    block: Arc<VulkanMemoryBlock>,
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
    device: Arc<Device>,
    device_gate: Arc<Mutex<()>>,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    non_coherent_atom_size: u64,
    config: VulkanBufferMemoryConfig,
    pool_max_bytes: u64,
    pool_blocks: Mutex<Vec<Arc<VulkanMemoryBlock>>>,
}

impl AshVulkanBufferMemoryBackend {
    fn create_memory_block(
        &self,
        choice: MemoryTypeChoice,
        allocation_size: u64,
        dedicated_buffer: Option<vk::Buffer>,
    ) -> Result<Arc<VulkanMemoryBlock>, AshVulkanMemoryError> {
        if allocation_size == 0 {
            return Err(AshVulkanMemoryError::InvalidAllocation);
        }
        let _device = lock_recover(&self.device_gate);
        let memory = match dedicated_buffer {
            Some(buffer) => {
                // A requiresDedicatedAllocation result must be honored by
                // chaining VkMemoryDedicatedAllocateInfo for this exact buffer.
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
        Ok(Arc::new(VulkanMemoryBlock {
            device: Arc::clone(&self.device),
            device_gate: Arc::clone(&self.device_gate),
            memory,
            mapped,
            allocation_size,
            memory_type_index: choice.index,
            memory_properties: choice.properties,
            free_ranges: Mutex::new(VulkanFreeRangeAllocator::new(allocation_size)),
        }))
    }

    /// Remove a fully returned pool block. The pool lock is deliberately
    /// acquired before inspecting its free ranges, matching allocation's
    /// pool -> range lock order and preventing a concurrent allocation from
    /// reusing the block between the empty check and removal.
    fn trim_idle_pool_block(&self, block: &Arc<VulkanMemoryBlock>) {
        let mut pool = lock_recover(&self.pool_blocks);
        if block.is_completely_free() {
            pool.retain(|candidate| !Arc::ptr_eq(candidate, block));
        }
    }

    fn reserve_memory_range(
        &self,
        choice: MemoryTypeChoice,
        reserved_size: u64,
        alignment: u64,
    ) -> Result<(Arc<VulkanMemoryBlock>, u64), AshVulkanMemoryError> {
        if reserved_size == 0 || alignment == 0 {
            return Err(AshVulkanMemoryError::InvalidAllocation);
        }
        let mut pool = lock_recover(&self.pool_blocks);
        for block in pool.iter() {
            if block.memory_type_index == choice.index {
                if let Some(offset) = block.allocate_range(reserved_size, alignment) {
                    return Ok((Arc::clone(block), offset));
                }
            }
        }

        let pool_bytes = pool.iter().fold(0u64, |total, block| {
            total.saturating_add(block.allocation_size)
        });
        let can_pool = reserved_size <= VULKAN_MEMORY_POOL_BLOCK_BYTES
            && alignment <= VULKAN_MEMORY_POOL_BLOCK_BYTES
            && pool_bytes.saturating_add(VULKAN_MEMORY_POOL_BLOCK_BYTES)
                <= self.pool_max_bytes;
        if can_pool {
            if let Ok(block) = self.create_memory_block(
                choice, VULKAN_MEMORY_POOL_BLOCK_BYTES, None,
            ) {
                if let Some(offset) = block.allocate_range(reserved_size, alignment) {
                    pool.push(Arc::clone(&block));
                    return Ok((block, offset));
                }
            }
        }

        // Large or pressure-constrained requests get a dedicated block. It is
        // destroyed with the backing instead of permanently expanding the pool.
        drop(pool);
        let dedicated_size = align_up(reserved_size, alignment)
            .ok_or(AshVulkanMemoryError::AddressSpaceOverflow)?;
        let block = self.create_memory_block(choice, dedicated_size, None)?;
        let offset = block.allocate_range(reserved_size, alignment)
            .ok_or(AshVulkanMemoryError::InvalidAllocation)?;
        Ok((block, offset))
    }

    pub fn new(
        device: Arc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        config: VulkanBufferMemoryConfig,
    ) -> Result<Self, AshVulkanMemoryError> {
        if non_coherent_atom_size == 0 || !config.validate() {
            return Err(AshVulkanMemoryError::InvalidConfiguration);
        }
        Ok(Self {
            device,
            device_gate: Arc::new(Mutex::new(())),
            memory_properties,
            non_coherent_atom_size,
            config,
            // Pooling stays disabled unless the manager factory reserves
            // a separate pool allowance from the caller's total GPU budget.
            pool_max_bytes: 0,
            pool_blocks: Mutex::new(Vec::new()),
        })
    }

    /// Set the maximum whole-block memory reserve. The value is rounded down
    /// to full pool blocks; zero disables pooling and uses dedicated backing.
    pub fn with_pool_limit(mut self, max_bytes: u64) -> Self {
        self.pool_max_bytes = (max_bytes.min(VULKAN_MEMORY_POOL_MAX_BYTES)
            / VULKAN_MEMORY_POOL_BLOCK_BYTES) * VULKAN_MEMORY_POOL_BLOCK_BYTES;
        self
    }

    pub fn default_config(
        device: Arc<Device>,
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
pub fn create_ash_vulkan_tegra_gpu_memory_manager(
    device: Arc<Device>,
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
    let pool_reserve = vulkan_memory_pool_reserve_for_budget(budget_bytes);
    let live_backing_budget = budget_bytes.checked_sub(pool_reserve)
        .filter(|remaining| *remaining != 0)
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
            match block.allocate_range(reserved_size, suballocation_alignment) {
                Some(offset) => (block, offset),
                None => {
                    {
                        let _device = lock_recover(&self.device_gate);
                        unsafe { self.device.destroy_buffer(buffer, None) };
                    }
                    return Err(AshVulkanMemoryError::InvalidAllocation);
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
            unsafe { self.device.bind_buffer_memory(buffer, block.memory, memory_offset) }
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
            device_gate: Arc::clone(&self.device_gate),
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
        let block = Arc::clone(&backing.block);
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
    fn free_range_allocator_preserves_live_ledger_on_internal_collision() {
        let mut allocator = VulkanFreeRangeAllocator::new(128);
        // Simulate corrupted free-map metadata: offset zero is still owned,
        // even though a stale free range claims it is available.
        allocator.allocated_ranges.insert(0, 64);

        assert_eq!(allocator.allocate_range(64, 1), None);
        assert_eq!(allocator.allocated_ranges.get(&0), Some(&64));
        assert_eq!(allocator.free_ranges.get(&0), Some(&128));
    }

    #[test]
    fn free_range_allocator_rejects_overlap_with_different_live_start() {
        let mut allocator = VulkanFreeRangeAllocator::new(128);
        // Simulate stale free metadata that overlaps an existing live range
        // whose start is not equal to the candidate allocation's start.
        allocator.allocated_ranges.insert(16, 64);

        assert_eq!(allocator.allocate_range(32, 1), None);
        assert_eq!(allocator.allocated_ranges.get(&16), Some(&64));
        assert_eq!(allocator.free_ranges.get(&0), Some(&128));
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

}
