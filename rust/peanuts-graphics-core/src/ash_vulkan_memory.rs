//! Production Vulkan buffer-memory backend for the Rust Tegra GPU memory manager.
//!
//! This backend owns one VkBuffer + VkDeviceMemory allocation per manager
//! allocation. It deliberately requires HOST_VISIBLE memory because the
//! GpuMemoryBackend contract exposes CPU read/write operations. Memory-type
//! selection prefers coherent, device-local memory when the physical device
//! exposes it, but falls back to any compatible HOST_VISIBLE type.
//!
//! Images, suballocation arenas, device-local staging copies and queue/fence
//! ownership remain separate integration work. A caller must provide a live
//! ash::Device whose lifetime extends through this backend and all backings.

use ash::{vk, Device};
use ash::vk::Handle;
use core::ptr::NonNull;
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

/// One host-visible Vulkan buffer allocation. Mapped pointer access is locked;
/// the memory manager separately guarantees that CPU access follows GPU fences.
pub struct AshVulkanBufferBacking {
    device: Arc<Device>,
    device_gate: Arc<Mutex<()>>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: NonNull<u8>,
    logical_size: u64,
    allocation_size: u64,
    memory_type_index: u32,
    memory_properties: vk::MemoryPropertyFlags,
    non_coherent_atom_size: u64,
    access: Mutex<()>,
}

// SAFETY: the mapped pointer is owned by VkDeviceMemory and every host
// read/write/cache operation is serialized by access. GPU completion ordering
// is supplied by the TegraGpuMemoryManager submission contract.
unsafe impl Send for AshVulkanBufferBacking {}
// SAFETY: see the Send rationale; concurrent host access is exclusively locked.
unsafe impl Sync for AshVulkanBufferBacking {}

impl AshVulkanBufferBacking {
    pub fn buffer(&self) -> vk::Buffer {
        self.buffer
    }

    pub fn device_memory(&self) -> vk::DeviceMemory {
        self.memory
    }

    pub fn logical_size(&self) -> u64 {
        self.logical_size
    }

    pub fn allocation_size(&self) -> u64 {
        self.allocation_size
    }

    pub fn memory_type_index(&self) -> u32 {
        self.memory_type_index
    }

    pub fn memory_properties(&self) -> vk::MemoryPropertyFlags {
        self.memory_properties
    }

    pub fn is_host_coherent(&self) -> bool {
        self.memory_properties.contains(vk::MemoryPropertyFlags::HOST_COHERENT)
    }

    pub fn is_device_local(&self) -> bool {
        self.memory_properties.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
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

    fn mapped_range(
        &self,
        offset: u64,
        size: u64,
    ) -> Result<vk::MappedMemoryRange<'static>, AshVulkanMemoryError> {
        self.validate_range(offset, size)?;
        let aligned = align_non_coherent_range(
            offset,
            size,
            self.allocation_size,
            self.non_coherent_atom_size,
        )
        .ok_or(AshVulkanMemoryError::RangeOutOfBounds)?;
        Ok(vk::MappedMemoryRange::default()
            .memory(self.memory)
            .offset(aligned.offset)
            .size(aligned.size))
    }
}

impl Drop for AshVulkanBufferBacking {
    fn drop(&mut self) {
        let _access = lock_recover(&self.access);
        let _device = lock_recover(&self.device_gate);
        unsafe {
            self.device.unmap_memory(self.memory);
            self.device.destroy_buffer(self.buffer, None);
            self.device.free_memory(self.memory, None);
        }
    }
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
}

impl AshVulkanBufferMemoryBackend {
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
        })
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
    let backend = AshVulkanBufferMemoryBackend::default_config(
        device, memory_properties, non_coherent_atom_size,
    )?;
    let address_space = TegraGpuAddressSpace::new();
    address_space.add_va_region(gpu_va_base, page_size, page_count)
        .map_err(AshVulkanMemoryError::AddressSpace)?;
    TegraGpuMemoryManager::new(backend, address_space, page_size, budget_bytes)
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

        let _device = lock_recover(&self.device_gate);
        let create_info = vk::BufferCreateInfo::default()
            .size(byte_len)
            .usage(self.config.buffer_usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe {
            self.device.create_buffer(&create_info, None)
                .map_err(AshVulkanMemoryError::Vulkan)?
        };

        let requirements = unsafe { self.device.get_buffer_memory_requirements(buffer) };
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

        let allocation_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(choice.index);
        let memory = match unsafe { self.device.allocate_memory(&allocation_info, None) } {
            Ok(memory) => memory,
            Err(error) => {
                unsafe { self.device.destroy_buffer(buffer, None) };
                return Err(AshVulkanMemoryError::Vulkan(error));
            }
        };

        if let Err(error) = unsafe { self.device.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                self.device.destroy_buffer(buffer, None);
                self.device.free_memory(memory, None);
            }
            return Err(AshVulkanMemoryError::Vulkan(error));
        }

        let mapped_ptr = match unsafe {
            self.device.map_memory(
                memory, 0, requirements.size, vk::MemoryMapFlags::empty(),
            )
        } {
            Ok(pointer) => pointer,
            Err(error) => {
                unsafe {
                    self.device.destroy_buffer(buffer, None);
                    self.device.free_memory(memory, None);
                }
                return Err(AshVulkanMemoryError::Vulkan(error));
            }
        };
        let mapped = match NonNull::new(mapped_ptr.cast::<u8>()) {
            Some(pointer) => pointer,
            None => {
                unsafe {
                    self.device.unmap_memory(memory);
                    self.device.destroy_buffer(buffer, None);
                    self.device.free_memory(memory, None);
                }
                return Err(AshVulkanMemoryError::NullMappedPointer);
            }
        };

        Ok(AshVulkanBufferBacking {
            device: Arc::clone(&self.device),
            device_gate: Arc::clone(&self.device_gate),
            buffer,
            memory,
            mapped,
            logical_size: byte_len,
            allocation_size: requirements.size,
            memory_type_index: choice.index,
            memory_properties: choice.properties,
            non_coherent_atom_size: self.non_coherent_atom_size,
            access: Mutex::new(()),
        })
    }

    fn release(&self, backing: Self::Backing) {
        drop(backing);
    }

    fn backing_allocation_size(&self, backing: &Self::Backing, _logical_size: u64) -> u64 {
        backing.allocation_size()
    }

    fn native_resource_info(&self, backing: &Self::Backing) -> Option<(u64, u64)> {
        Some((backing.buffer.as_raw(), backing.allocation_size))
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
        let offset = usize::try_from(offset)
            .map_err(|_| AshVulkanMemoryError::AddressSpaceOverflow)?;
        let _access = lock_recover(&backing.access);
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                backing.mapped.as_ptr().add(offset),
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
        let offset = usize::try_from(offset)
            .map_err(|_| AshVulkanMemoryError::AddressSpaceOverflow)?;
        let size = usize::try_from(size)
            .map_err(|_| AshVulkanMemoryError::AddressSpaceOverflow)?;
        let _access = lock_recover(&backing.access);
        // SAFETY: validate_range proves [offset, offset + size) is within the
        // persistently mapped VkDeviceMemory allocation. The access mutex
        // serializes this mutable host view against all other CPU accessors.
        let mapped = unsafe {
            core::slice::from_raw_parts_mut(backing.mapped.as_ptr().add(offset), size)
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
        let offset = usize::try_from(offset)
            .map_err(|_| AshVulkanMemoryError::AddressSpaceOverflow)?;
        let _access = lock_recover(&backing.access);
        unsafe {
            core::ptr::copy_nonoverlapping(
                backing.mapped.as_ptr().add(offset),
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
}
