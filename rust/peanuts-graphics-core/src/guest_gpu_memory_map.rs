//! Per-process software mapping from Tegra GPU virtual addresses to GuestMemory.
//!
//! This layer composes the bounded TegraGpuAddressSpace metadata model with
//! process-owned CPU guest memory. It resolves a GPU VA to a generation-safe
//! memory-object handle/offset, then validates and reads the corresponding
//! GuestMemory range. It does not construct hardware PTEs or emulate nvhost-AS.

use std::collections::BTreeMap;

use crate::guest_memory::{GuestMemory, GuestMemoryRegionIdentity, MemoryError};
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
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct GuestGpuBufferIdentity {
    pub memory_handle: u32,
    pub allocation_generation: u64,
    pub allocation_offset: u64,
}

/// One validated-after-fence guest GPU memory write request. Batch writers
/// must prevalidate every mapping/generation/revision before committing any
/// member so a stale second target cannot leave the first target half-committed.
#[derive(Clone, Copy, Debug)]
pub struct GuestGpuMemoryWriteRequest<'a> {
    pub gpu_virtual_address: u64,
    pub identity: GuestGpuBufferIdentity,
    pub expected_revision: u64,
    pub bytes: &'a [u8],
}

/// Cache identity for a guest-buffer snapshot. Guest memory handles and
/// generations are process-local, so the authenticated title-session handle is
/// part of the key as well as the exact mapping and byte range.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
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
    entries: BTreeMap<GuestGpuUploadCacheKey, (u64, T)>,
}

impl<T> Default for GuestGpuUploadRevisionCache<T> {
    fn default() -> Self {
        Self { entries: BTreeMap::new() }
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
    pub fn insert(
        &mut self,
        key: GuestGpuUploadCacheKey,
        content_revision: u64,
        value: T,
    ) -> Option<T> {
        self.entries.insert(key, (content_revision, value))
            .map(|(_, previous)| previous)
    }

    pub fn remove_other_sessions(&mut self, session_handle: u64) -> Vec<T> {
        let stale: Vec<_> = self.entries.keys()
            .filter(|key| key.session_handle != session_handle)
            .copied()
            .collect();
        stale.into_iter()
            .filter_map(|key| self.entries.remove(&key).map(|(_, value)| value))
            .collect()
    }

    /// Evict one oldest-by-key entry other than the key just inserted.
    pub fn remove_oldest_except(&mut self, keep: GuestGpuUploadCacheKey) -> Option<T> {
        let oldest = self.entries.keys()
            .find(|candidate| **candidate != keep)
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
    AllocationFailure,
    AccessDenied,
    GenerationExhausted,
    TooManyMemoryObjects,
    DuplicateMemoryHandle,
    MemoryObjectNotFound,
    StaleMemoryObject,
    StaleMappingIdentity,
    StaleContentRevision { expected: u64, actual: u64 },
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
pub struct GuestGpuMemoryMap {
    address_space: TegraGpuAddressSpace,
    objects: BTreeMap<u32, GuestGpuMemoryObject>,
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
            objects: BTreeMap::new(),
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
        if memory_handle == 0
            || byte_len == 0
            || guest_cpu_base.checked_add(byte_len).is_none()
            || (!access.permits(ResourceAccess::ReadOnly)
                && !access.permits(ResourceAccess::WriteOnly))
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
        let guest_region_identity = guest_memory.mapped_region_identity(guest_cpu_base, read_len)?;
        if access.permits(ResourceAccess::ReadOnly) {
            guest_memory.read_revision(guest_cpu_base, read_len)?;
        }
        if access.permits(ResourceAccess::WriteOnly) && !guest_memory.validate_write(guest_cpu_base, read_len) {
            return Err(GuestGpuMemoryMapError::GuestMemory(crate::guest_memory::MemoryError::PermissionDenied));
        }

        let generation = self.next_generation;
        if generation == 0 {
            return Err(GuestGpuMemoryMapError::GenerationExhausted);
        }
        self.next_generation = generation.checked_add(1).unwrap_or(0);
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

    pub fn unmap_buffer(&self, gpu_va: u64) -> Result<(), GuestGpuMemoryMapError> {
        self.address_space.unmap_buffer(gpu_va)?;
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

    fn resolve_write(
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
        if !object.info.access.permits(ResourceAccess::WriteOnly) {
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

    /// Write a guest GPU range only when the exact registered memory-object
    /// identity/generation and current VA mapping still match. This is used
    /// for GPU render-target readback and is never available for read-only
    /// registered buffers.
    /// Prevalidate every target range before mutating GuestMemory, then
    /// commit all validated writes while the caller holds the process/session
    /// lock. This prevents a later stale attachment from leaving earlier
    /// attachments updated while the overall GPU submission remains pending.
    pub fn write_batch_with_expected_identity_and_revision(
        &self,
        guest_memory: &mut GuestMemory,
        writes: &[GuestGpuMemoryWriteRequest<'_>],
    ) -> Result<(), GuestGpuMemoryMapError> {
        if writes.is_empty() {
            return Ok(());
        }
        let mut resolved = Vec::new();
        resolved.try_reserve_exact(writes.len())
            .map_err(|_| GuestGpuMemoryMapError::AllocationFailure)?;
        for write in writes {
            if write.bytes.is_empty() {
                return Err(GuestGpuMemoryMapError::InvalidArgument);
            }
            let byte_len = u64::try_from(write.bytes.len())
                .map_err(|_| GuestGpuMemoryMapError::InvalidArgument)?;
            let (object, mapping, guest_cpu_address) =
                self.resolve_write(write.gpu_virtual_address, byte_len)?;
            let actual = GuestGpuBufferIdentity {
                memory_handle: mapping.memory_handle,
                allocation_generation: mapping.allocation_generation,
                allocation_offset: mapping.buffer_offset,
            };
            if actual != write.identity {
                return Err(GuestGpuMemoryMapError::StaleMappingIdentity);
            }
            if guest_memory.mapped_region_identity(guest_cpu_address, write.bytes.len())?
                != object.guest_region_identity
            {
                return Err(GuestGpuMemoryMapError::GuestMemory(
                    crate::guest_memory::MemoryError::StaleMappingIdentity,
                ));
            }
            let actual_revision = guest_memory.mapped_region_revision(
                object.guest_region_identity,
                guest_cpu_address,
                write.bytes.len(),
            )?;
            if actual_revision != write.expected_revision {
                return Err(GuestGpuMemoryMapError::StaleContentRevision {
                    expected: write.expected_revision,
                    actual: actual_revision,
                });
            }
            resolved.push((object.guest_region_identity, guest_cpu_address));
        }

        // Build the complete transaction before GuestMemory is mutated.
        // GuestMemory reserves every missing backing page and checks all
        // revision increments before committing any attachment bytes.
        let mut batch = Vec::new();
        batch.try_reserve_exact(writes.len())
            .map_err(|_| GuestGpuMemoryMapError::AllocationFailure)?;
        for (write, (region_identity, guest_cpu_address)) in
            writes.iter().zip(resolved.into_iter())
        {
            batch.push((region_identity, guest_cpu_address, write.bytes));
        }
        guest_memory.write_batch_in_regions(&batch)?;
        Ok(())
    }

    pub fn write_with_expected_identity_and_revision(
        &self,
        guest_memory: &mut GuestMemory,
        gpu_va: u64,
        expected: GuestGpuBufferIdentity,
        expected_revision: u64,
        input: &[u8],
    ) -> Result<u64, GuestGpuMemoryMapError> {
        if input.is_empty() {
            return Err(GuestGpuMemoryMapError::InvalidArgument);
        }
        let byte_len = u64::try_from(input.len())
            .map_err(|_| GuestGpuMemoryMapError::InvalidArgument)?;
        let (object, mapping, guest_cpu_address) = self.resolve_write(gpu_va, byte_len)?;
        let actual = GuestGpuBufferIdentity {
            memory_handle: mapping.memory_handle,
            allocation_generation: mapping.allocation_generation,
            allocation_offset: mapping.buffer_offset,
        };
        if actual != expected {
            return Err(GuestGpuMemoryMapError::StaleMappingIdentity);
        }
        if guest_memory.mapped_region_identity(guest_cpu_address, input.len())? != object.guest_region_identity {
            return Err(GuestGpuMemoryMapError::GuestMemory(crate::guest_memory::MemoryError::StaleMappingIdentity));
        }
        let actual_revision = guest_memory.mapped_region_revision(
            object.guest_region_identity,
            guest_cpu_address,
            input.len(),
        )?;
        if actual_revision != expected_revision {
            return Err(GuestGpuMemoryMapError::StaleContentRevision {
                expected: expected_revision,
                actual: actual_revision,
            });
        }
        Ok(guest_memory.write_with_revision_in_region(
            object.guest_region_identity,
            guest_cpu_address,
            input,
        )?)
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
    pub fn clear(&mut self) {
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
    #[test]
    fn generation_checked_writeback_requires_explicit_gpu_write_permission() {
        let mut memory = guest_memory();
        let mut read_only_map = map();
        let read_only = read_only_map.register_guest_memory(
            31, 0x1000, PAGE_SIZE as u64, ResourceAccess::ReadOnly, &memory,
        ).unwrap();
        let read_va = read_only_map.reserve_gpu_va(1, PAGE_SIZE as u32, PAGE_SIZE as u64).unwrap();
        read_only_map.map_buffer_at(read_only, 0, PAGE_SIZE as u64, read_va).unwrap();
        assert_eq!(
            read_only_map.write_with_expected_identity_and_revision(
                &mut memory, read_va,
                GuestGpuBufferIdentity { memory_handle: 31, allocation_generation: read_only.generation, allocation_offset: 0 },
                0,
                &[1, 2, 3, 4],
            ),
            Err(GuestGpuMemoryMapError::AccessDenied)
        );

        let mut write_only_map = map();
        let write_only = write_only_map.register_guest_memory(
            33, 0x1000, PAGE_SIZE as u64, ResourceAccess::WriteOnly, &memory,
        ).unwrap();
        let write_only_va = write_only_map.reserve_gpu_va(1, PAGE_SIZE as u32, PAGE_SIZE as u64).unwrap();
        write_only_map.map_buffer_at(write_only, 0, PAGE_SIZE as u64, write_only_va).unwrap();
        let write_only_identity = GuestGpuBufferIdentity {
            memory_handle: 33,
            allocation_generation: write_only.generation,
            allocation_offset: 0,
        };
        let guest_region = memory.mapped_region_identity(0x1000, 4).unwrap();
        let write_only_revision = memory.mapped_region_revision(guest_region, 0x1000, 4).unwrap();
        write_only_map.write_with_expected_identity_and_revision(
            &mut memory, write_only_va, write_only_identity, write_only_revision, &[4, 3, 2, 1],
        ).unwrap();

        let mut write_map = map();
        let writable = write_map.register_guest_memory(
            32, 0x1000, PAGE_SIZE as u64, ResourceAccess::ReadWrite, &memory,
        ).unwrap();
        let write_va = write_map.reserve_gpu_va(1, PAGE_SIZE as u32, PAGE_SIZE as u64).unwrap();
        write_map.map_buffer_at(writable, 0, PAGE_SIZE as u64, write_va).unwrap();
        let expected = GuestGpuBufferIdentity {
            memory_handle: 32,
            allocation_generation: writable.generation,
            allocation_offset: 0,
        };
        let initial_revision = memory.read_revision(0x1000, 4).unwrap();
        let revision = write_map.write_with_expected_identity_and_revision(
            &mut memory, write_va, expected, initial_revision, &[0xde, 0xad, 0xbe, 0xef],
        ).unwrap();
        let mut bytes = [0u8; 4];
        memory.read(0x1000, &mut bytes).unwrap();
        assert_eq!(bytes, [0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(memory.read_revision_in_region(
            memory.region_identity(0x1000, 4).unwrap(), 0x1000, 4,
        ).unwrap(), revision);

        let stale = GuestGpuBufferIdentity { allocation_generation: writable.generation + 1, ..expected };
        assert_eq!(
            write_map.write_with_expected_identity_and_revision(
                &mut memory, write_va, stale, revision, &[0, 0, 0, 0],
            ),
            Err(GuestGpuMemoryMapError::StaleMappingIdentity)
        );
        memory.write(0x1000, &[0x11, 0x22, 0x33, 0x44]).unwrap();
        let current_revision = memory.read_revision(0x1000, 4).unwrap();
        assert_ne!(current_revision, revision);
        assert_eq!(
            write_map.write_with_expected_identity_and_revision(
                &mut memory, write_va, expected, revision, &[0; 4],
            ),
            Err(GuestGpuMemoryMapError::StaleContentRevision {
                expected: revision,
                actual: current_revision,
            })
        );
        let mut unchanged = [0u8; 4];
        memory.read(0x1000, &mut unchanged).unwrap();
        assert_eq!(unchanged, [0x11, 0x22, 0x33, 0x44]);
    }


    use super::*;
    use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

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

}
