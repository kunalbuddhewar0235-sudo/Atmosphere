//! Per-process software mapping from Tegra GPU virtual addresses to GuestMemory.
//!
//! This layer composes the bounded TegraGpuAddressSpace metadata model with
//! process-owned CPU guest memory. It resolves a GPU VA to a generation-safe
//! memory-object handle/offset, then validates and reads the corresponding
//! GuestMemory range. It does not construct hardware PTEs or emulate nvhost-AS.

use std::collections::HashMap;

use crate::guest_memory::{GuestMemory, GuestMemoryRegionIdentity, MemoryError};
use crate::horizon_physical_memory::PhysicalPageReferenceLease;
use crate::parallel_runtime_contracts::ResourceAccess;
use crate::tegra_gpu_address_space::{
    AddressSpaceStats, GpuAddressSpaceError, ResolvedGpuMapping, TegraGpuAddressSpace,
};

pub const MAX_GUEST_GPU_MEMORY_OBJECTS: usize = 65_536;

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestGpuMemoryObjectIdentity {
    pub memory_handle: u32,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestGpuMemoryObjectInfo {
    pub identity: GuestGpuMemoryObjectIdentity,
    pub guest_cpu_base: u64,
    pub guest_region_identity: GuestMemoryRegionIdentity,
    pub byte_len: u64,
    pub access: ResourceAccess,
}

/// Exact guest allocation/range identity for a resolved GPU virtual address.
/// Content revision is returned separately because bytes may change without
/// changing the mapping identity.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GuestGpuBufferIdentity {
    pub memory_handle: u32,
    pub allocation_generation: u64,
    pub allocation_offset: u64,
}

/// Cache identity for a guest-buffer snapshot. Guest memory handles and
/// generations are process-local, so the authenticated title-session handle is
/// part of the key as well as the exact mapping and byte range.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GuestGpuUploadCacheKey {
    session_handle: u64,
    identity: GuestGpuBufferIdentity,
    byte_len: u64,
}

impl GuestGpuUploadCacheKey {
    pub fn new(
        session_handle: u64,
        identity: GuestGpuBufferIdentity,
        byte_len: u64,
    ) -> Option<Self> {
        if session_handle == 0
            || identity.memory_handle == 0
            || identity.allocation_generation == 0
            || byte_len == 0
            || identity.allocation_offset.checked_add(byte_len).is_none()
        {
            return None;
        }
        Some(Self { session_handle, identity, byte_len })
    }
}

/// Revision-aware cache policy shared by host tests and the Android renderer.
/// A cached object is reusable only when session, guest mapping, byte length,
/// and content revision all match exactly.
pub struct GuestGpuUploadRevisionCache<T> {
    entries: HashMap<GuestGpuUploadCacheKey, (u64, T)>,
}

impl<T> Default for GuestGpuUploadRevisionCache<T> {
    fn default() -> Self {
        Self { entries: HashMap::new() }
    }
}

impl<T> GuestGpuUploadRevisionCache<T> {
    pub fn get_if_revision(
        &self,
        key: GuestGpuUploadCacheKey,
        content_revision: u64,
    ) -> Option<&T> {
        let (cached_revision, value) = self.entries.get(&key)?;
        (*cached_revision == content_revision).then_some(value)
    }

    /// Replaces the prior object for this key and returns it for fence-delayed
    /// retirement. The caller publishes only fully initialized values.
    pub fn try_insert(
        &mut self,
        key: GuestGpuUploadCacheKey,
        content_revision: u64,
        value: T,
    ) -> Result<Option<T>, (GuestGpuMemoryMapError, T)> {
        self.try_insert_with(key, content_revision, value, |entries, additional| {
            entries.try_reserve(additional).map_err(|_| ())
        })
    }

    fn try_insert_with(
        &mut self,
        key: GuestGpuUploadCacheKey,
        content_revision: u64,
        value: T,
        reserve: impl FnOnce(
            &mut HashMap<GuestGpuUploadCacheKey, (u64, T)>,
            usize,
        ) -> Result<(), ()>,
    ) -> Result<Option<T>, (GuestGpuMemoryMapError, T)> {
        if reserve(&mut self.entries, 1).is_err() {
            return Err((GuestGpuMemoryMapError::MetadataAllocationFailure, value));
        }
        Ok(self.entries.insert(key, (content_revision, value))
            .map(|(_, previous)| previous))
    }

    /// Compatibility wrapper for callers that cannot recover from allocator
    /// exhaustion. Recoverable callers must use try_insert().
    pub fn insert(
        &mut self,
        key: GuestGpuUploadCacheKey,
        content_revision: u64,
        value: T,
    ) -> Option<T> {
        self.try_insert(key, content_revision, value)
            .unwrap_or_else(|(_error, _value)| std::process::abort())
    }

    pub fn try_remove_other_sessions(
        &mut self,
        session_handle: u64,
    ) -> Result<Vec<T>, GuestGpuMemoryMapError> {
        let stale_count = self.entries.keys()
            .filter(|key| key.session_handle != session_handle)
            .count();
        let mut stale = Vec::new();
        stale.try_reserve_exact(stale_count)
            .map_err(|_| GuestGpuMemoryMapError::MetadataAllocationFailure)?;
        stale.extend(self.entries.keys()
            .filter(|key| key.session_handle != session_handle)
            .copied());
        let mut removed = Vec::new();
        removed.try_reserve_exact(stale_count)
            .map_err(|_| GuestGpuMemoryMapError::MetadataAllocationFailure)?;
        for key in stale {
            if let Some((_, value)) = self.entries.remove(&key) {
                removed.push(value);
            }
        }
        Ok(removed)
    }

    /// Compatibility wrapper; use try_remove_other_sessions in recoverable paths.
    pub fn remove_other_sessions(&mut self, session_handle: u64) -> Vec<T> {
        self.try_remove_other_sessions(session_handle)
            .unwrap_or_else(|_| std::process::abort())
    }

    /// Evict one oldest-by-key entry other than the key just inserted.
    pub fn remove_oldest_except(&mut self, keep: GuestGpuUploadCacheKey) -> Option<T> {
        let oldest = self.entries.keys()
            .filter(|candidate| **candidate != keep)
            .min()
            .copied()?;
        self.entries.remove(&oldest).map(|(_, value)| value)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuestGpuMemoryMapError {
    InvalidArgument,
    AccessDenied,
    GenerationExhausted,
    MetadataAllocationFailure,
    TooManyMemoryObjects,
    DuplicateMemoryHandle,
    MemoryObjectNotFound,
    StaleMemoryObject,
    StaleMappingIdentity,
    DeviceMappingBusy,
    GpuSubmissionBusy,
    AddressSpace(GpuAddressSpaceError),
    GuestMemory(MemoryError),
}

impl From<GpuAddressSpaceError> for GuestGpuMemoryMapError {
    fn from(error: GpuAddressSpaceError) -> Self {
        Self::AddressSpace(error)
    }
}

impl From<MemoryError> for GuestGpuMemoryMapError {
    fn from(error: MemoryError) -> Self {
        Self::GuestMemory(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GuestGpuMemoryObject {
    info: GuestGpuMemoryObjectInfo,
}

/// One GPU address space owned by one guest process. Numeric memory handles
/// may be reused only after unregister, and every registration receives a
/// monotonically increasing generation to reject stale mappings.
struct GuestGpuDeviceMappingPins {
    guest_mapping_id: u64,
    guest_address: u64,
    byte_len: usize,
    access: ResourceAccess,
    physical_pages: Vec<PhysicalPageReferenceLease>,
}

pub struct GuestGpuMemoryMap {
    address_space: TegraGpuAddressSpace,
    objects: HashMap<u32, GuestGpuMemoryObject>,
    /// DeviceMapping references and GuestMemory unmap guards per GPU VA.
    mapping_pins: HashMap<u64, GuestGpuDeviceMappingPins>,
    /// GuestMemory-owned backing-slot/PFN pins survive NvGPU unmap until
    /// the matching Vulkan frame fence has completed.
    submission_pins: HashMap<u64, Vec<u64>>,
    next_generation: u64,
}

impl Default for GuestGpuMemoryMap {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestGpuMemoryMap {
    pub fn new() -> Self {
        Self {
            address_space: TegraGpuAddressSpace::new(),
            objects: HashMap::new(),
            mapping_pins: HashMap::new(),
            submission_pins: HashMap::new(),
            next_generation: 1,
        }
    }

    pub fn add_va_region(
        &self,
        base: u64,
        page_size: u32,
        page_count: u64,
    ) -> Result<(), GuestGpuMemoryMapError> {
        self.address_space.add_va_region(base, page_size, page_count)?;
        Ok(())
    }

    pub fn add_va_regions(
        &self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), GuestGpuMemoryMapError> {
        self.address_space.add_va_regions(regions)?;
        Ok(())
    }

    pub fn reserve_gpu_va(
        &self,
        pages: u64,
        page_size: u32,
        alignment: u64,
    ) -> Result<u64, GuestGpuMemoryMapError> {
        Ok(self.address_space.allocate_space(pages, page_size, alignment)?)
    }

    pub fn reserve_gpu_va_at(
        &self,
        gpu_va: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<u64, GuestGpuMemoryMapError> {
        Ok(self.address_space.reserve_space_at(gpu_va, pages, page_size)?)
    }

    pub fn contains_gpu_va_reservation(
        &self,
        gpu_va: u64,
        byte_len: u64,
        page_size: u32,
    ) -> bool {
        self.address_space.contains_reservation(gpu_va, byte_len, page_size)
    }

    pub fn free_gpu_va(
        &self,
        gpu_va: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<(), GuestGpuMemoryMapError> {
        self.address_space.free_space(gpu_va, pages, page_size)?;
        Ok(())
    }

    /// Register a readable CPU GuestMemory range as a GPU memory object.
    /// The source GuestMemory region and read permissions are checked before
    /// publishing the object. Access describes the GPU's allowed direction.
    pub fn free_gpu_va_batch(
        &self,
        spaces: &[(u64, u64, u32)],
    ) -> Result<(), GuestGpuMemoryMapError> {
        self.address_space.free_spaces(spaces)?;
        Ok(())
    }

    pub fn remove_va_regions(
        &self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), GuestGpuMemoryMapError> {
        self.address_space.remove_va_regions(regions)?;
        Ok(())
    }

    pub fn register_guest_memory(
        &mut self,
        memory_handle: u32,
        guest_cpu_base: u64,
        byte_len: u64,
        access: ResourceAccess,
        guest_memory: &GuestMemory,
    ) -> Result<GuestGpuMemoryObjectIdentity, GuestGpuMemoryMapError> {
        self.register_guest_memory_with(memory_handle, guest_cpu_base, byte_len, access,
            guest_memory, |objects, additional| {
                objects.try_reserve(additional).map_err(|_| ())
            })
    }

    fn register_guest_memory_with(
        &mut self,
        memory_handle: u32,
        guest_cpu_base: u64,
        byte_len: u64,
        access: ResourceAccess,
        guest_memory: &GuestMemory,
        reserve_objects: impl FnOnce(&mut HashMap<u32, GuestGpuMemoryObject>, usize) -> Result<(), ()>,
    ) -> Result<GuestGpuMemoryObjectIdentity, GuestGpuMemoryMapError> {
        if memory_handle == 0
            || byte_len == 0
            || guest_cpu_base.checked_add(byte_len).is_none()
            || !access.permits(ResourceAccess::ReadOnly)
        {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        if self.objects.len() >= MAX_GUEST_GPU_MEMORY_OBJECTS {
            return Err(GuestGpuMemoryMapError::TooManyMemoryObjects);
        }
        if self.objects.contains_key(&memory_handle) {
            return Err(GuestGpuMemoryMapError::DuplicateMemoryHandle);
        }
        let read_len = usize::try_from(byte_len)
            .map_err(|_| GuestGpuMemoryMapError::InvalidArgument)?;
        let guest_region_identity = guest_memory.region_identity(guest_cpu_base, read_len)?;
        guest_memory.read_revision(guest_cpu_base, read_len)?;

        let generation = self.next_generation;
        if generation == 0 {
            return Err(GuestGpuMemoryMapError::GenerationExhausted);
        }
        // Reserve the owner-map slot before registering the corresponding VA
        // object. This prevents an allocation failure from publishing only one
        // half of the memory-object identity.
        reserve_objects(&mut self.objects, 1)
            .map_err(|_| GuestGpuMemoryMapError::MetadataAllocationFailure)?;
        self.address_space
            .register_memory(memory_handle, byte_len, generation)?;
        let identity = GuestGpuMemoryObjectIdentity {
            memory_handle,
            generation,
        };
        self.objects.insert(
            memory_handle,
            GuestGpuMemoryObject {
                info: GuestGpuMemoryObjectInfo {
                    identity,
                    guest_cpu_base,
                    guest_region_identity,
                    byte_len,
                    access,
                },
            },
        );
        self.next_generation = generation.checked_add(1).unwrap_or(0);
        Ok(identity)
    }

    fn checked_object(
        &self,
        identity: GuestGpuMemoryObjectIdentity,
    ) -> Result<&GuestGpuMemoryObject, GuestGpuMemoryMapError> {
        if identity.memory_handle == 0 || identity.generation == 0 {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        let object = self.objects.get(&identity.memory_handle)
            .ok_or(GuestGpuMemoryMapError::MemoryObjectNotFound)?;
        if object.info.identity != identity {
            return Err(GuestGpuMemoryMapError::StaleMemoryObject);
        }
        Ok(object)
    }

    pub fn map_buffer_at(
        &self,
        identity: GuestGpuMemoryObjectIdentity,
        buffer_offset: u64,
        mapping_size: u64,
        gpu_va: u64,
    ) -> Result<(), GuestGpuMemoryMapError> {
        let object = self.checked_object(identity)?;
        let end = buffer_offset.checked_add(mapping_size)
            .ok_or(GuestGpuMemoryMapError::InvalidArgument)?;
        if mapping_size == 0 || end > object.info.byte_len {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        self.address_space.map_buffer_at(
            identity.memory_handle,
            buffer_offset,
            mapping_size,
            gpu_va,
        )?;
        Ok(())
    }


    /// Production mapping path: retain the same committed guest physical pages
    /// while the corresponding Tegra GPU VA mapping exists. New guest writes
    /// still keep their backing through the normal GuestMemory owner lease.
    pub fn map_buffer_at_with_memory(
        &mut self,
        guest_memory: &mut GuestMemory,
        identity: GuestGpuMemoryObjectIdentity,
        buffer_offset: u64,
        mapping_size: u64,
        gpu_va: u64,
    ) -> Result<(), GuestGpuMemoryMapError> {
        let (object_byte_len, object_cpu_base, access) = {
            let object = self.checked_object(identity)?;
            (object.info.byte_len, object.info.guest_cpu_base, object.info.access)
        };
        let end = buffer_offset.checked_add(mapping_size)
            .ok_or(GuestGpuMemoryMapError::InvalidArgument)?;
        if mapping_size == 0 || end > object_byte_len
            || self.mapping_pins.contains_key(&gpu_va)
        {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        self.mapping_pins.try_reserve(1)
            .map_err(|_| GuestGpuMemoryMapError::MetadataAllocationFailure)?;
        let guest_address = object_cpu_base
            .checked_add(buffer_offset)
            .ok_or(GuestGpuMemoryMapError::InvalidArgument)?;
        let size = usize::try_from(mapping_size)
            .map_err(|_| GuestGpuMemoryMapError::InvalidArgument)?;
        let (guest_mapping_id, physical_pages) =
            guest_memory.register_device_mapping(guest_address, size)?;
        if let Err(error) = self.address_space.map_buffer_at(
            identity.memory_handle,
            buffer_offset,
            mapping_size,
            gpu_va,
        ) {
            let _ = guest_memory.release_device_mapping(guest_mapping_id);
            drop(physical_pages);
            return Err(error.into());
        }
        self.mapping_pins.insert(gpu_va, GuestGpuDeviceMappingPins {
            guest_mapping_id,
            guest_address,
            byte_len: size,
            access,
            physical_pages,
        });
        Ok(())
    }

    /// Retain the actual guest backing slots for every active NvGPU mapping.
    /// This preserves host bytes across CPU unmap and blocks guest CPU writes
    /// through aliases for resources that the GPU may modify.
    pub fn retain_gpu_submission(
        &mut self,
        submission_id: u64,
        guest_memory: &mut GuestMemory,
    ) -> Result<(), GuestGpuMemoryMapError> {
        if submission_id == 0 || self.submission_pins.contains_key(&submission_id) {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        self.submission_pins.try_reserve(1)
            .map_err(|_| GuestGpuMemoryMapError::MetadataAllocationFailure)?;
        let mut retained_pin_ids = Vec::new();
        retained_pin_ids.try_reserve_exact(self.mapping_pins.len())
            .map_err(|_| GuestGpuMemoryMapError::MetadataAllocationFailure)?;

        for mapping in self.mapping_pins.values() {
            // The current GPFIFO decoder does not expose exact per-command
            // resource read/write sets. Every active mapping may be referenced
            // by the submitted work, so block CPU writes for all access modes:
            // writes would race GPU reads as well as overwrite GPU writes.
            let blocks_cpu_writes = match mapping.access {
                ResourceAccess::ReadOnly
                | ResourceAccess::WriteOnly
                | ResourceAccess::ReadWrite => true,
            };
            match guest_memory.retain_gpu_submission_range(
                mapping.guest_address,
                mapping.byte_len,
                blocks_cpu_writes,
            ) {
                Ok(pin_id) => retained_pin_ids.push(pin_id),
                Err(error) => {
                    for pin_id in retained_pin_ids.drain(..) {
                        guest_memory.release_gpu_submission_range(pin_id);
                    }
                    return Err(error.into());
                }
            }
        }
        self.submission_pins.insert(submission_id, retained_pin_ids);
        Ok(())
    }

    /// Release GuestMemory-owned page-slot and PFN references after the Vulkan
    /// fence has signaled or after a successful device-idle recovery boundary.
    pub fn retire_gpu_submission(
        &mut self,
        submission_id: u64,
        guest_memory: &mut GuestMemory,
    ) -> bool {
        let Some(pin_ids) = self.submission_pins.remove(&submission_id) else {
            return false;
        };
        for pin_id in pin_ids {
            guest_memory.release_gpu_submission_range(pin_id);
        }
        true
    }

    /// Emergency retirement is legal only after vkDeviceWaitIdle succeeds.
    pub fn retire_all_gpu_submissions_after_device_idle(
        &mut self,
        guest_memory: &mut GuestMemory,
    ) {
        let pending = core::mem::take(&mut self.submission_pins);
        for (_, pin_ids) in pending {
            for pin_id in pin_ids {
                guest_memory.release_gpu_submission_range(pin_id);
            }
        }
    }

    pub fn pending_gpu_submission_count(&self) -> usize {
        self.submission_pins.len()
    }

    pub fn unmap_buffer(&mut self, gpu_va: u64) -> Result<(), GuestGpuMemoryMapError> {
        if self.mapping_pins.contains_key(&gpu_va) {
            return Err(GuestGpuMemoryMapError::DeviceMappingBusy);
        }
        self.address_space.unmap_buffer(gpu_va)?;
        Ok(())
    }

    pub fn unmap_buffer_with_memory(
        &mut self,
        guest_memory: &mut GuestMemory,
        gpu_va: u64,
    ) -> Result<(), GuestGpuMemoryMapError> {
        self.address_space.unmap_buffer(gpu_va)?;
        if let Some(pins) = self.mapping_pins.remove(&gpu_va) {
            drop(pins.physical_pages);
            guest_memory.release_device_mapping(pins.guest_mapping_id)?;
        }
        Ok(())
    }

    pub fn unregister_guest_memory(
        &mut self,
        identity: GuestGpuMemoryObjectIdentity,
    ) -> Result<(), GuestGpuMemoryMapError> {
        let _ = self.checked_object(identity)?;
        // The address-space manager refuses unregistration until all mappings
        // for this handle have been removed.
        self.address_space.unregister_memory(identity.memory_handle)?;
        self.objects.remove(&identity.memory_handle);
        Ok(())
    }

    fn resolve_read(
        &self,
        gpu_va: u64,
        byte_len: u64,
    ) -> Result<(GuestGpuMemoryObjectInfo, ResolvedGpuMapping, u64), GuestGpuMemoryMapError> {
        let mapping = self.address_space.resolve(gpu_va, byte_len)?;
        let object = self.objects.get(&mapping.memory_handle)
            .ok_or(GuestGpuMemoryMapError::MemoryObjectNotFound)?;
        if object.info.identity.generation != mapping.allocation_generation {
            return Err(GuestGpuMemoryMapError::StaleMemoryObject);
        }
        if !object.info.access.permits(ResourceAccess::ReadOnly) {
            return Err(GuestGpuMemoryMapError::AccessDenied);
        }
        let guest_cpu_address = object.info.guest_cpu_base
            .checked_add(mapping.buffer_offset)
            .ok_or(GuestGpuMemoryMapError::InvalidArgument)?;
        let object_end = mapping.buffer_offset.checked_add(byte_len)
            .ok_or(GuestGpuMemoryMapError::InvalidArgument)?;
        if object_end > object.info.byte_len {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        Ok((object.info, mapping, guest_cpu_address))
    }

    /// Return the readable byte extent remaining in the exact current GPU
    /// mapping. This is a strict upper bound, not an inferred shader length.
    pub fn readable_contiguous_extent(
        &self,
        gpu_va: u64,
    ) -> Result<(GuestGpuBufferIdentity, u64), GuestGpuMemoryMapError> {
        if gpu_va == 0 {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        let mapping = self.address_space.resolve(gpu_va, 1)?;
        let object = self.objects.get(&mapping.memory_handle)
            .ok_or(GuestGpuMemoryMapError::MemoryObjectNotFound)?;
        if object.info.identity.generation != mapping.allocation_generation {
            return Err(GuestGpuMemoryMapError::StaleMemoryObject);
        }
        if !object.info.access.permits(ResourceAccess::ReadOnly) {
            return Err(GuestGpuMemoryMapError::AccessDenied);
        }
        let allocation_remaining = object.info.byte_len
            .checked_sub(mapping.buffer_offset)
            .ok_or(GuestGpuMemoryMapError::InvalidArgument)?;
        let contiguous_bytes = mapping.contiguous_bytes.min(allocation_remaining);
        if contiguous_bytes == 0 {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        Ok((
            GuestGpuBufferIdentity {
                memory_handle: mapping.memory_handle,
                allocation_generation: mapping.allocation_generation,
                allocation_offset: mapping.buffer_offset,
            },
            contiguous_bytes,
        ))
    }

    /// Resolve one guest GPU-VA range to its exact allocation identity and
    /// content revision without copying guest bytes.
    pub fn is_uncached_guest_range(
        &self,
        guest_memory: &GuestMemory,
        guest_cpu_base: u64,
        byte_len: usize,
    ) -> Result<bool, GuestGpuMemoryMapError> {
        Ok(guest_memory.is_uncached_gpu_range(guest_cpu_base, byte_len)?)
    }

    pub fn read_revision_with_identity(
        &self,
        guest_memory: &GuestMemory,
        gpu_va: u64,
        byte_len: usize,
    ) -> Result<(GuestGpuBufferIdentity, u64), GuestGpuMemoryMapError> {
        if byte_len == 0 {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        let byte_len_u64 = u64::try_from(byte_len)
            .map_err(|_| GuestGpuMemoryMapError::InvalidArgument)?;
        let (object, mapping, guest_cpu_address) = self.resolve_read(gpu_va, byte_len_u64)?;
        let revision = guest_memory.read_revision_in_region(
            object.guest_region_identity,
            guest_cpu_address,
            byte_len,
        )?;
        Ok((
            GuestGpuBufferIdentity {
                memory_handle: mapping.memory_handle,
                allocation_generation: mapping.allocation_generation,
                allocation_offset: mapping.buffer_offset,
            },
            revision,
        ))
    }

    /// Read a mapped GPU-VA range and return the identity/revision captured by
    /// the same process-memory operation. The identity is suitable for an
    /// exact C++ guest-buffer cache key.
    pub fn read_with_identity_and_revision(
        &self,
        guest_memory: &GuestMemory,
        gpu_va: u64,
        output: &mut [u8],
    ) -> Result<(GuestGpuBufferIdentity, u64), GuestGpuMemoryMapError> {
        if output.is_empty() {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        let byte_len = u64::try_from(output.len())
            .map_err(|_| GuestGpuMemoryMapError::InvalidArgument)?;
        let (object, mapping, guest_cpu_address) = self.resolve_read(gpu_va, byte_len)?;
        let revision = guest_memory.read_with_revision_in_region(
            object.guest_region_identity,
            guest_cpu_address,
            output,
        )?;
        Ok((
            GuestGpuBufferIdentity {
                memory_handle: mapping.memory_handle,
                allocation_generation: mapping.allocation_generation,
                allocation_offset: mapping.buffer_offset,
            },
            revision,
        ))
    }

    /// Read only if the current GPU mapping still matches the identity that
    /// was validated by the caller. The check and GuestMemory copy are both
    /// performed while the owning title-session registry is locked.
    pub fn read_with_expected_identity_and_revision(
        &self,
        guest_memory: &GuestMemory,
        gpu_va: u64,
        expected: GuestGpuBufferIdentity,
        output: &mut [u8],
    ) -> Result<u64, GuestGpuMemoryMapError> {
        if output.is_empty() {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        let byte_len = u64::try_from(output.len())
            .map_err(|_| GuestGpuMemoryMapError::InvalidArgument)?;
        let (object, mapping, guest_cpu_address) = self.resolve_read(gpu_va, byte_len)?;
        let actual = GuestGpuBufferIdentity {
            memory_handle: mapping.memory_handle,
            allocation_generation: mapping.allocation_generation,
            allocation_offset: mapping.buffer_offset,
        };
        if actual != expected {
            output.fill(0);
            return Err(GuestGpuMemoryMapError::StaleMappingIdentity);
        }
        Ok(guest_memory.read_with_revision_in_region(
            object.guest_region_identity,
            guest_cpu_address,
            output,
        )?)
    }

    /// Read one completely mapped GPU-VA range from the exact process's
    /// GuestMemory and capture its logical-region write revision.
    pub fn read_with_revision(
        &self,
        guest_memory: &GuestMemory,
        gpu_va: u64,
        output: &mut [u8],
    ) -> Result<u64, GuestGpuMemoryMapError> {
        self.read_with_identity_and_revision(guest_memory, gpu_va, output)
            .map(|(_, revision)| revision)
    }

    pub fn read_revision(
        &self,
        guest_memory: &GuestMemory,
        gpu_va: u64,
        byte_len: usize,
    ) -> Result<u64, GuestGpuMemoryMapError> {
        if byte_len == 0 {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        let byte_len_u64 = u64::try_from(byte_len)
            .map_err(|_| GuestGpuMemoryMapError::InvalidArgument)?;
        let (object, _, guest_cpu_address) = self.resolve_read(gpu_va, byte_len_u64)?;
        Ok(guest_memory.read_revision_in_region(
            object.guest_region_identity,
            guest_cpu_address,
            byte_len,
        )?)
    }

    pub fn object_info(
        &self,
        identity: GuestGpuMemoryObjectIdentity,
    ) -> Result<GuestGpuMemoryObjectInfo, GuestGpuMemoryMapError> {
        Ok(self.checked_object(identity)?.info)
    }

    pub fn stats(&self) -> AddressSpaceStats {
        self.address_space.stats()
    }

    /// Drop all GPU-VA metadata at process teardown. Vulkan buffers already
    /// produced from snapshots retain their independent fence-governed leases.
    /// Retire every guest-backed NVGPU mapping before destroying the process
    /// address space. This releases physical page pins before GuestMemory's
    /// unmap guards, preserving the same order as an explicit NVGPU unmap.
    pub fn clear_with_memory(
        &mut self,
        guest_memory: &mut GuestMemory,
    ) -> Result<(), GuestGpuMemoryMapError> {
        if !self.submission_pins.is_empty() {
            return Err(GuestGpuMemoryMapError::GpuSubmissionBusy);
        }
        while let Some(gpu_va) = self.mapping_pins.keys().next().copied() {
            self.unmap_buffer_with_memory(guest_memory, gpu_va)?;
        }
        self.address_space.clear();
        self.objects.clear();
        Ok(())
    }

    /// Clear a map which has no registered GuestMemory-backed mappings.
    /// Process teardown must use clear_with_memory() instead.
    pub fn clear(&mut self) {
        debug_assert!(self.mapping_pins.is_empty());
        debug_assert!(self.submission_pins.is_empty());
        self.address_space.clear();
        self.objects.clear();
    }
}

pub const fn abi_self_check() -> bool {
    MAX_GUEST_GPU_MEMORY_OBJECTS == 65_536
        && core::mem::size_of::<GuestGpuMemoryObjectIdentity>() == 16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};
    use crate::guest_memory_pools::{
        GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
    };
    use crate::horizon_physical_memory::{
        HorizonMemoryPool, HorizonPhysicalMemory, HorizonPoolRegion, PhysicalPageRange,
    };

    fn guest_memory() -> GuestMemory {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        memory
    }

    fn map() -> GuestGpuMemoryMap {
        let map = GuestGpuMemoryMap::new();
        map.add_va_region(0x4000_0000, PAGE_SIZE as u32, 64).unwrap();
        map
    }

    #[test]
    fn guest_gpu_upload_cache_reservation_failure_preserves_previous_revision() {
        let identity = GuestGpuBufferIdentity {
            memory_handle: 7,
            allocation_generation: 3,
            allocation_offset: 0x80,
        };
        let key = GuestGpuUploadCacheKey::new(101, identity, 0x100).unwrap();
        let mut cache = GuestGpuUploadRevisionCache::default();
        cache.insert(key, 11, 0xA0u64);
        let result = cache.try_insert_with(key, 12, 0xB0u64, |_entries, _additional| Err(()));
        assert!(matches!(
            result,
            Err((GuestGpuMemoryMapError::MetadataAllocationFailure, 0xB0))
        ));
        assert_eq!(cache.get_if_revision(key, 11), Some(&0xA0));
        assert_eq!(cache.get_if_revision(key, 12), None);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn guest_memory_registration_reserve_failure_publishes_nothing() {
        let memory = guest_memory();
        let mut gpu_map = map();
        let result = gpu_map.register_guest_memory_with(
            7, 0x1000, PAGE_SIZE as u64, ResourceAccess::ReadWrite, &memory,
            |_objects, _additional| Err(()),
        );
        assert_eq!(result, Err(GuestGpuMemoryMapError::MetadataAllocationFailure));
        assert!(gpu_map.objects.is_empty());
        assert_eq!(gpu_map.next_generation, 1);
        assert_eq!(gpu_map.address_space.stats().memory_objects, 0);
        assert_eq!(gpu_map.address_space.stats().reservations, 0);
    }

    #[test]
    fn guest_gpu_upload_cache_reuses_only_exact_session_mapping_range_and_revision() {
        let identity = GuestGpuBufferIdentity {
            memory_handle: 7,
            allocation_generation: 3,
            allocation_offset: 0x80,
        };
        let key = GuestGpuUploadCacheKey::new(101, identity, 0x100).unwrap();
        let mut cache = GuestGpuUploadRevisionCache::default();
        assert!(cache.is_empty());

        assert_eq!(cache.insert(key, 11, 0xA0u64), None);
        assert_eq!(cache.get_if_revision(key, 11), Some(&0xA0));
        assert_eq!(cache.get_if_revision(key, 12), None);

        // A content revision change is a miss and replacement returns the old
        // backing token so the caller can keep it pinned until its fence retires.
        assert_eq!(cache.insert(key, 12, 0xB0), Some(0xA0));
        assert_eq!(cache.get_if_revision(key, 11), None);
        assert_eq!(cache.get_if_revision(key, 12), Some(&0xB0));

        // Identical process-local handles in another title session never alias.
        let other_session = GuestGpuUploadCacheKey::new(202, identity, 0x100).unwrap();
        assert_eq!(cache.get_if_revision(other_session, 12), None);
        assert_eq!(cache.insert(other_session, 12, 0xC0), None);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.remove_other_sessions(202), vec![0xB0]);
        assert!(cache.get_if_revision(key, 12).is_none());
        assert_eq!(cache.get_if_revision(other_session, 12), Some(&0xC0));
    }

    #[test]
    fn guest_gpu_upload_cache_key_rejects_invalid_and_distinct_ranges() {
        let identity = GuestGpuBufferIdentity {
            memory_handle: 9,
            allocation_generation: 4,
            allocation_offset: 0x100,
        };
        assert!(GuestGpuUploadCacheKey::new(0, identity, 16).is_none());
        assert!(GuestGpuUploadCacheKey::new(1, identity, 0).is_none());
        assert!(GuestGpuUploadCacheKey::new(1, GuestGpuBufferIdentity {
            memory_handle: 0,
            ..identity
        }, 16).is_none());

        let first = GuestGpuUploadCacheKey::new(1, identity, 16).unwrap();
        let second = GuestGpuUploadCacheKey::new(1, identity, 32).unwrap();
        let third = GuestGpuUploadCacheKey::new(1, GuestGpuBufferIdentity {
            allocation_offset: 0x110,
            ..identity
        }, 16).unwrap();
        assert_ne!(first, second);
        assert_ne!(first, third);

        let mut cache = GuestGpuUploadRevisionCache::default();
        cache.insert(first, 1, 10u32);
        cache.insert(second, 1, 20u32);
        assert_eq!(cache.remove_oldest_except(second), Some(10));
        assert_eq!(cache.get_if_revision(second, 1), Some(&20));
    }

    #[test]
    fn resolves_gpu_va_to_process_guest_memory_and_revision() {
        let memory = guest_memory();
        let mut gpu_map = map();
        let identity = gpu_map.register_guest_memory(
            7,
            0x1000,
            (PAGE_SIZE * 2) as u64,
            ResourceAccess::ReadOnly,
            &memory,
        ).unwrap();
        let gpu_va = gpu_map.reserve_gpu_va(2, PAGE_SIZE as u32, PAGE_SIZE as u64).unwrap();
        gpu_map.map_buffer_at(identity, 0, (PAGE_SIZE * 2) as u64, gpu_va).unwrap();

        let mut snapshot = [0u8; 4];
        let initial_revision = gpu_map.read_with_revision(&memory, gpu_va + 0x20, &mut snapshot).unwrap();
        assert_eq!(snapshot, [0; 4]);
        memory.read_revision(0x1020, 4).unwrap();
        let mut memory = memory;
        memory.write(0x1020, &[0xde, 0xad, 0xbe, 0xef]).unwrap();
        let updated_revision = gpu_map.read_with_revision(&memory, gpu_va + 0x20, &mut snapshot).unwrap();
        assert!(updated_revision > initial_revision);
        assert_eq!(snapshot, [0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(gpu_map.read_revision(&memory, gpu_va + 0x20, 4), Ok(updated_revision));
    }

    #[test]
    fn stale_generation_unmapped_gpu_va_and_unregister_while_mapped_fail_closed() {
        let memory = guest_memory();
        let mut gpu_map = map();
        let first = gpu_map.register_guest_memory(
            9, 0x1000, PAGE_SIZE as u64, ResourceAccess::ReadOnly, &memory,
        ).unwrap();
        let gpu_va = gpu_map.reserve_gpu_va(1, PAGE_SIZE as u32, PAGE_SIZE as u64).unwrap();
        gpu_map.map_buffer_at(first, 0, PAGE_SIZE as u64, gpu_va).unwrap();

        assert_eq!(
            gpu_map.unregister_guest_memory(first),
            Err(GuestGpuMemoryMapError::AddressSpace(
                GpuAddressSpaceError::MemoryObjectStillMapped,
            ))
        );
        gpu_map.unmap_buffer(gpu_va).unwrap();
        gpu_map.free_gpu_va(gpu_va, 1, PAGE_SIZE as u32).unwrap();
        gpu_map.unregister_guest_memory(first).unwrap();

        let second = gpu_map.register_guest_memory(
            9, 0x1000, PAGE_SIZE as u64, ResourceAccess::ReadOnly, &memory,
        ).unwrap();
        assert!(second.generation > first.generation);
        assert_eq!(
            gpu_map.map_buffer_at(first, 0, PAGE_SIZE as u64, 0x4000_0000),
            Err(GuestGpuMemoryMapError::StaleMemoryObject)
        );
        let mut output = [0u8; 4];
        assert!(matches!(
            gpu_map.read_with_revision(&memory, 0x4000_0000, &mut output),
            Err(GuestGpuMemoryMapError::AddressSpace(
                GpuAddressSpaceError::GpuMappingNotFoundForAddress,
            ))
        ));
    }

    #[test]
    fn guest_unreadable_ranges_and_cross_region_reads_are_rejected() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(
            0x2000,
            PAGE_SIZE,
            Permissions { read: false, write: true, execute: false },
            None,
        ).unwrap();
        let mut gpu_map = map();
        assert_eq!(
            gpu_map.register_guest_memory(
                11, 0x2000, PAGE_SIZE as u64, ResourceAccess::ReadOnly, &memory,
            ),
            Err(GuestGpuMemoryMapError::GuestMemory(MemoryError::PermissionDenied))
        );
    }
    #[test]
    fn cpu_guest_region_remap_at_same_address_does_not_retarget_gpu_mapping() {
        let mut memory = guest_memory();
        memory.write(0x1000, &[0x11; 4]).unwrap();

        let mut gpu_map = map();
        let identity = gpu_map.register_guest_memory(
            17,
            0x1000,
            (PAGE_SIZE * 2) as u64,
            ResourceAccess::ReadOnly,
            &memory,
        ).unwrap();
        let gpu_va = gpu_map.reserve_gpu_va(2, PAGE_SIZE as u32, PAGE_SIZE as u64).unwrap();
        gpu_map.map_buffer_at(identity, 0, (PAGE_SIZE * 2) as u64, gpu_va).unwrap();

        // Reuse exactly the same CPU address for a different logical region.
        memory.unmap(0x1000).unwrap();
        memory.map(
            0x1000,
            PAGE_SIZE * 2,
            Permissions::READ_WRITE,
            Some(&[0x22; 4]),
        ).unwrap();

        let mut output = [0u8; 4];
        assert_eq!(
            gpu_map.read_with_revision(&memory, gpu_va, &mut output),
            Err(GuestGpuMemoryMapError::GuestMemory(MemoryError::StaleMappingIdentity))
        );
        assert_eq!(
            gpu_map.read_revision(&memory, gpu_va, 4),
            Err(GuestGpuMemoryMapError::GuestMemory(MemoryError::StaleMappingIdentity))
        );
        assert_eq!(output, [0; 4]);
    }

    #[test]
    fn resolved_gpu_buffer_identity_tracks_mapping_generation_offset_and_revision() {
        let mut memory = guest_memory();
        // The GPU mapping starts at allocation offset 128, so seed the CPU
        // bytes at the exact mapped backing range rather than at allocation base.
        memory.write(0x1000 + 128, &[0x31; 32]).unwrap();
        let mut gpu_map = map();
        let first = gpu_map.register_guest_memory(
            21,
            0x1000,
            (PAGE_SIZE * 2) as u64,
            ResourceAccess::ReadOnly,
            &memory,
        ).unwrap();
        let gpu_va = gpu_map.reserve_gpu_va(1, PAGE_SIZE as u32, PAGE_SIZE as u64).unwrap();
        gpu_map.map_buffer_at(first, 128, 256, gpu_va).unwrap();

        let (identity, revision) =
            gpu_map.read_revision_with_identity(&memory, gpu_va, 16).unwrap();
        assert_eq!(identity.memory_handle, 21);
        assert_eq!(identity.allocation_generation, first.generation);
        assert_eq!(identity.allocation_offset, 128);
        assert!(revision > 0);

        let mut output = [0u8; 16];
        let (copied_identity, copied_revision) =
            gpu_map.read_with_identity_and_revision(&memory, gpu_va, &mut output).unwrap();
        assert_eq!(copied_identity, identity);
        assert_eq!(copied_revision, revision);
        assert_eq!(output, [0x31; 16]);

        assert_eq!(
            gpu_map.read_with_expected_identity_and_revision(
                &memory,
                gpu_va,
                GuestGpuBufferIdentity {
                    memory_handle: identity.memory_handle,
                    allocation_generation: identity.allocation_generation + 1,
                    allocation_offset: identity.allocation_offset,
                },
                &mut output,
            ),
            Err(GuestGpuMemoryMapError::StaleMappingIdentity)
        );
        assert_eq!(output, [0; 16]);
    }

    #[test]
    fn maximum_u32_memory_handle_is_valid_and_resolvable() {
        let mut memory = guest_memory();
        memory.write(0x1000, &[0xa5; 16]).unwrap();
        let mut gpu_map = map();
        let identity = gpu_map.register_guest_memory(
            u32::MAX,
            0x1000,
            PAGE_SIZE as u64,
            ResourceAccess::ReadOnly,
            &memory,
        ).unwrap();
        let gpu_va = gpu_map.reserve_gpu_va(1, PAGE_SIZE as u32, PAGE_SIZE as u64).unwrap();
        gpu_map.map_buffer_at(identity, 0, PAGE_SIZE as u64, gpu_va).unwrap();

        let mut output = [0u8; 16];
        let (resolved, _) = gpu_map
            .read_with_identity_and_revision(&memory, gpu_va, &mut output)
            .unwrap();
        assert_eq!(resolved.memory_handle, u32::MAX);
        assert_eq!(output, [0xa5; 16]);
    }


    fn guest_memory_with_horizon_pages() -> (GuestMemory, crate::horizon_physical_memory::SharedHorizonPhysicalMemory) {
        let plan = GuestMemoryPoolPlan::calculate(
            1024 * 1024 * 1024,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).expect("test host-backed pool plan");
        let physical = HorizonPhysicalMemory::new(64, &[
            HorizonPoolRegion {
                pool: HorizonMemoryPool::Application,
                range: PhysicalPageRange { start_page: 0, page_count: 32 },
            },
            HorizonPoolRegion {
                pool: HorizonMemoryPool::Applet,
                range: PhysicalPageRange { start_page: 32, page_count: 16 },
            },
            HorizonPoolRegion {
                pool: HorizonMemoryPool::System,
                range: PhysicalPageRange { start_page: 48, page_count: 16 },
            },
        ]).expect("test Horizon physical regions")
            .into_shared().expect("test shared Horizon page manager");
        let memory = GuestMemory::new_with_pools_and_horizon_memory(
            plan.application_gameplay_bytes,
            GuestMemoryPools::new(plan),
            physical.clone(),
            77,
        ).expect("guest memory with physical pools");
        (memory, physical)
    }

    #[test]
    fn production_gpu_mapping_pins_committed_pfns_until_explicit_nvgpu_unmap() {
        let (mut memory, physical) = guest_memory_with_horizon_pages();
        memory.map(0x10000, PAGE_SIZE * 2, Permissions::READ_WRITE, None)
            .expect("guest page range");
        memory.write(0x10000, &[0x7b]).expect("commit first page");

        let mut gpu_map = map();
        let identity = gpu_map.register_guest_memory(
            31,
            0x10000,
            (PAGE_SIZE * 2) as u64,
            ResourceAccess::ReadWrite,
            &memory,
        ).expect("register GPU memory object");
        gpu_map.reserve_gpu_va_at(0x4000_0000, 2, PAGE_SIZE as u32)
            .expect("reserve guest GPU VA");
        gpu_map.map_buffer_at_with_memory(
            &mut memory,
            identity,
            0,
            (PAGE_SIZE * 2) as u64,
            0x4000_0000,
        ).expect("map guest memory into GPU VA");

        assert_eq!(memory.active_device_mapping_count(), 1);
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            1,
        );
        assert_eq!(memory.unmap(0x10000), Err(MemoryError::DeviceMappingBusy));

        gpu_map.unmap_buffer_with_memory(&mut memory, 0x4000_0000)
            .expect("NVGPU unmap retires page pins first");
        assert_eq!(memory.active_device_mapping_count(), 0);
        memory.unmap(0x10000).expect("guest unmap after NVGPU unmap");
        memory.trim_cached_backing_pages();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
    }

    #[test]
    fn gpu_submission_pins_pfns_after_nvgpu_unmap_until_fence_retirement() {
        let (mut memory, physical) = guest_memory_with_horizon_pages();
        memory.map(0x18000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .expect("guest page range");
        memory.write(0x18000, &[0x9d]).expect("commit guest PFN");

        let mut gpu_map = map();
        let identity = gpu_map.register_guest_memory(
            39,
            0x18000,
            PAGE_SIZE as u64,
            ResourceAccess::ReadWrite,
            &memory,
        ).expect("register GPU object");
        gpu_map.reserve_gpu_va_at(0x4000_0000, 1, PAGE_SIZE as u32)
            .expect("reserve GPU VA");
        gpu_map.map_buffer_at_with_memory(
            &mut memory,
            identity,
            0,
            PAGE_SIZE as u64,
            0x4000_0000,
        ).expect("map guest PFN into NvGPU VA");

        gpu_map.retain_gpu_submission(77, &mut memory)
            .expect("retain backing slots and PFNs for GPU submission");
        assert_eq!(gpu_map.pending_gpu_submission_count(), 1);
        assert_eq!(memory.write(0x18000, &[0x2a]), Err(MemoryError::GpuWriteBusy));
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            1,
        );

        // The guest can unmap its NvGPU VA and CPU mapping, but the queued
        // submission still owns a GPU reference to the committed PFN.
        gpu_map.unmap_buffer_with_memory(&mut memory, 0x4000_0000)
            .expect("NVGPU unmap");
        memory.unmap(0x18000).expect("guest CPU unmap");
        memory.trim_cached_backing_pages();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            1,
        );
        assert_eq!(
            gpu_map.clear_with_memory(&mut memory),
            Err(GuestGpuMemoryMapError::GpuSubmissionBusy),
        );

        assert!(gpu_map.retire_gpu_submission(77, &mut memory));
        assert!(!gpu_map.retire_gpu_submission(77, &mut memory));
        assert_eq!(gpu_map.pending_gpu_submission_count(), 0);
        // The now-unmapped page is eligible for the bounded GuestMemory reuse
        // cache. Trimming that cache releases its Switch PFN owner.
        memory.trim_cached_backing_pages();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
        gpu_map.clear_with_memory(&mut memory)
            .expect("clear after fence-retired PFN pin");
    }

    #[test]
    fn process_gpu_map_clear_releases_guest_mapping_guards_before_address_space_teardown() {
        let (mut memory, physical) = guest_memory_with_horizon_pages();
        memory.map(0x20000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .expect("guest page range");
        memory.write(0x20000, &[0x41]).expect("commit guest page");

        let mut gpu_map = map();
        let identity = gpu_map.register_guest_memory(
            32,
            0x20000,
            PAGE_SIZE as u64,
            ResourceAccess::ReadWrite,
            &memory,
        ).expect("register GPU object");
        gpu_map.reserve_gpu_va_at(0x4000_0000, 1, PAGE_SIZE as u32)
            .expect("reserve GPU VA");
        gpu_map.map_buffer_at_with_memory(
            &mut memory, identity, 0, PAGE_SIZE as u64, 0x4000_0000,
        ).expect("map GPU object");

        gpu_map.clear_with_memory(&mut memory)
            .expect("teardown clears GPU mappings with guest pins");
        assert_eq!(memory.active_device_mapping_count(), 0);
        memory.unmap(0x20000).expect("guest unmap after map clear");
        memory.trim_cached_backing_pages();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
    }


}
