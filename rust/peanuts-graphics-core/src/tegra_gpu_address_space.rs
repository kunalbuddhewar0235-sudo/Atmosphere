//! Rust-owned metadata model of Tegra GPU virtual-address-space operations.
//!
//! This ports the bounded, fixed-offset nvhost-as-gpu subset previously kept
//! in the native address-space manager. It deliberately does not model Tegra
//! page tables, PTE permission encodings, compression kinds, auto-placement,
//! physical memory residency or cache policy. The caller supplies region and
//! page geometry from independently validated guest evidence.
//!
//! All mutations and resolves are serialized through one mutex. This gives
//! readers an atomic view of mapping replacement and prevents partially
//! published reservation/allocation state.

use std::sync::{Mutex, MutexGuard};

pub const MAX_VA_REGIONS: usize = 256;
pub const MAX_MEMORY_OBJECTS: usize = 65_536;
pub const MAX_RESERVATIONS: usize = 65_536;
pub const MAX_GPU_MAPPINGS: usize = 65_536;

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VaRegion {
    pub base: u64,
    pub page_size: u32,
    pub page_count: u64,
}

impl VaRegion {
    pub fn byte_len(self) -> Option<u64> {
        u64::from(self.page_size).checked_mul(self.page_count)
    }

    pub fn end(self) -> Option<u64> {
        checked_end(self.base, self.byte_len()?)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ResolvedGpuMapping {
    pub memory_handle: u32,
    pub buffer_offset: u64,
    pub contiguous_bytes: u64,
    /// Zero denotes an explicitly registered metadata-only memory object.
    pub allocation_generation: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AddressSpaceStats {
    pub va_regions: usize,
    pub memory_objects: usize,
    pub reservations: usize,
    pub mappings: usize,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GpuAddressSpaceError {
    InvalidVaRegionGeometry,
    VaRegionOverflow,
    OverlappingVaRegion,
    TooManyVaRegions,
    BackedMemoryGenerationRequired,
    InvalidMemoryObject,
    DuplicateMemoryHandle,
    TooManyMemoryObjects,
    MemoryObjectStillMapped,
    MemoryHandleNotFound,
    InvalidAllocationGeometry,
    TooManyReservations,
    NoVaRegionSpaceAvailable,
    InvalidFreeGeometry,
    ReservationStillMapped,
    ReservationNotFound,
    InvalidBufferMappingRange,
    GpuVaNotReserved,
    TooManyMappings,
    GpuVaMappingOverlap,
    ReservationOverlap,
    MetadataAllocationFailure,
    GpuMappingNotFound,
    InvalidResolveRange,
    GpuMappingNotFoundForAddress,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Reservation {
    base: u64,
    size: u64,
    page_size: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MemoryObject {
    handle: u32,
    size: u64,
    allocation_generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Mapping {
    gpu_va: u64,
    size: u64,
    memory_handle: u32,
    buffer_offset: u64,
    allocation_generation: u64,
}

#[derive(Default)]
struct State {
    va_regions: Vec<VaRegion>,
    reservations: Vec<Reservation>,
    memory_objects: Vec<MemoryObject>,
    mappings: Vec<Mapping>,
}

pub struct TegraGpuAddressSpace {
    state: Mutex<State>,
}

impl Default for TegraGpuAddressSpace {
    fn default() -> Self {
        Self::new()
    }
}

impl TegraGpuAddressSpace {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Add one non-overlapping guest GPU-VA region.
    pub fn add_va_region(
        &self,
        base: u64,
        page_size: u32,
        page_count: u64,
    ) -> Result<(), GpuAddressSpaceError> {
        self.add_va_regions(&[(base, page_size, page_count)])
    }

    /// Atomically publish a set of VA regions. ALLOC_AS_EX uses this to install
    /// distinct small- and big-page ranges; malformed splits never leave only
    /// one range visible to guest commands.
    pub fn add_va_regions(
        &self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), GpuAddressSpaceError> {
        if regions.is_empty() {
            return Err(GpuAddressSpaceError::InvalidVaRegionGeometry);
        }
        let mut proposed = Vec::new();
        proposed.try_reserve_exact(regions.len())
            .map_err(|_| GpuAddressSpaceError::MetadataAllocationFailure)?;
        for &(base, page_size, page_count) in regions {
            if page_size == 0 || page_count == 0 {
                return Err(GpuAddressSpaceError::InvalidVaRegionGeometry);
            }
            let byte_len = u64::from(page_size).checked_mul(page_count)
                .ok_or(GpuAddressSpaceError::InvalidVaRegionGeometry)?;
            let end = checked_end(base, byte_len)
                .ok_or(GpuAddressSpaceError::VaRegionOverflow)?;
            proposed.push((VaRegion { base, page_size, page_count }, end));
        }

        let mut state = self.lock();
        if state.va_regions.len().checked_add(proposed.len())
            .filter(|count| *count <= MAX_VA_REGIONS).is_none()
        {
            return Err(GpuAddressSpaceError::TooManyVaRegions);
        }
        for (index, (candidate, candidate_end)) in proposed.iter().enumerate() {
            for existing in &state.va_regions {
                let existing_end = existing.end()
                    .ok_or(GpuAddressSpaceError::VaRegionOverflow)?;
                if candidate.base < existing_end && existing.base < *candidate_end {
                    return Err(GpuAddressSpaceError::OverlappingVaRegion);
                }
            }
            for (other, other_end) in proposed.iter().take(index) {
                if candidate.base < *other_end && other.base < *candidate_end {
                    return Err(GpuAddressSpaceError::OverlappingVaRegion);
                }
            }
        }
        state.va_regions.try_reserve(proposed.len())
            .map_err(|_| GpuAddressSpaceError::MetadataAllocationFailure)?;
        for (region, _) in proposed {
            state.va_regions.push(region);
        }
        Ok(())
    }

    /// Register a real backing allocation. A nonzero generation prevents a
    /// stale numeric memory handle from resolving to replacement storage.
    pub fn register_memory(
        &self,
        handle: u32,
        allocation_size: u64,
        allocation_generation: u64,
    ) -> Result<(), GpuAddressSpaceError> {
        if allocation_generation == 0 {
            return Err(GpuAddressSpaceError::BackedMemoryGenerationRequired);
        }
        self.register_memory_internal(handle, allocation_size, allocation_generation)
    }

    /// Register metadata only. Such mappings are useful for pure address-space
    /// tests but must not be used for generation-qualified backing reads.
    pub fn register_metadata_memory(
        &self,
        handle: u32,
        allocation_size: u64,
    ) -> Result<(), GpuAddressSpaceError> {
        self.register_memory_internal(handle, allocation_size, 0)
    }

    fn register_memory_internal(
        &self,
        handle: u32,
        allocation_size: u64,
        allocation_generation: u64,
    ) -> Result<(), GpuAddressSpaceError> {
        if handle == 0 || allocation_size == 0 {
            return Err(GpuAddressSpaceError::InvalidMemoryObject);
        }
        let mut state = self.lock();
        if state.memory_objects.len() >= MAX_MEMORY_OBJECTS {
            return Err(GpuAddressSpaceError::TooManyMemoryObjects);
        }
        if state.memory_objects.iter().any(|object| object.handle == handle) {
            return Err(GpuAddressSpaceError::DuplicateMemoryHandle);
        }
        state.memory_objects.push(MemoryObject {
            handle,
            size: allocation_size,
            allocation_generation,
        });
        Ok(())
    }

    /// A memory object cannot be unregistered while any GPU-VA mapping refers
    /// to it. Callers must unmap first.
    pub fn unregister_memory(&self, handle: u32) -> Result<(), GpuAddressSpaceError> {
        let mut state = self.lock();
        if state
            .mappings
            .iter()
            .any(|mapping| mapping.memory_handle == handle)
        {
            return Err(GpuAddressSpaceError::MemoryObjectStillMapped);
        }
        let index = state
            .memory_objects
            .iter()
            .position(|object| object.handle == handle)
            .ok_or(GpuAddressSpaceError::MemoryHandleNotFound)?;
        state.memory_objects.remove(index);
        Ok(())
    }

    /// First-fit ALLOC_SPACE subset. Region order is preserved, alignment may
    /// be any nonzero integer, and failure never publishes a partial reserve.
    pub fn allocate_space(
        &self,
        pages: u64,
        page_size: u32,
        alignment: u64,
    ) -> Result<u64, GpuAddressSpaceError> {
        if pages == 0 || page_size == 0 || alignment == 0 {
            return Err(GpuAddressSpaceError::InvalidAllocationGeometry);
        }
        let size = u64::from(page_size)
            .checked_mul(pages)
            .ok_or(GpuAddressSpaceError::InvalidAllocationGeometry)?;

        let mut state = self.lock();
        if state.reservations.len() >= MAX_RESERVATIONS {
            return Err(GpuAddressSpaceError::TooManyReservations);
        }

        for region in &state.va_regions {
            if region.page_size != page_size {
                continue;
            }
            let region_end = region
                .end()
                .ok_or(GpuAddressSpaceError::VaRegionOverflow)?;
            let mut candidate = align_up(region.base, alignment)
                .ok_or(GpuAddressSpaceError::NoVaRegionSpaceAvailable)?;

            while candidate <= region_end && size <= region_end - candidate {
                let candidate_end = checked_end(candidate, size)
                    .ok_or(GpuAddressSpaceError::NoVaRegionSpaceAvailable)?;
                let collision_end = state.reservations.iter().find_map(|reservation| {
                    let reservation_end = checked_end(reservation.base, reservation.size)?;
                    (candidate < reservation_end && reservation.base < candidate_end)
                        .then_some(reservation_end)
                });

                match collision_end {
                    None => {
                        state.reservations.push(Reservation {
                            base: candidate,
                            size,
                            page_size,
                        });
                        return Ok(candidate);
                    }
                    Some(next) => {
                        candidate = match align_up(next, alignment) {
                            Some(aligned) => aligned,
                            None => break,
                        };
                    }
                }
            }
        }
        Err(GpuAddressSpaceError::NoVaRegionSpaceAvailable)
    }

    /// Reserve an exact guest GPU-VA interval. The complete range must be
    /// contained in a matching page-size VA region and must not overlap any
    /// other reservation. This is the fixed-offset ALLOC_SPACE path.
    pub fn reserve_space_at(
        &self,
        gpu_va: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<u64, GpuAddressSpaceError> {
        if pages == 0 || page_size == 0 || gpu_va % u64::from(page_size) != 0 {
            return Err(GpuAddressSpaceError::InvalidAllocationGeometry);
        }
        let size = u64::from(page_size).checked_mul(pages)
            .ok_or(GpuAddressSpaceError::InvalidAllocationGeometry)?;
        let end = checked_end(gpu_va, size)
            .ok_or(GpuAddressSpaceError::InvalidAllocationGeometry)?;

        let mut state = self.lock();
        if state.reservations.len() >= MAX_RESERVATIONS {
            return Err(GpuAddressSpaceError::TooManyReservations);
        }
        let contained = state.va_regions.iter().any(|region| {
            if region.page_size != page_size { return false; }
            region.end().is_some_and(|region_end| {
                gpu_va >= region.base && end <= region_end
            })
        });
        if !contained {
            return Err(GpuAddressSpaceError::GpuVaNotReserved);
        }
        if state.reservations.iter().any(|reservation| {
            checked_end(reservation.base, reservation.size).is_some_and(|other_end| {
                gpu_va < other_end && reservation.base < end
            })
        }) {
            return Err(GpuAddressSpaceError::ReservationOverlap);
        }
        state.reservations.try_reserve(1)
            .map_err(|_| GpuAddressSpaceError::MetadataAllocationFailure)?;
        state.reservations.push(Reservation { base: gpu_va, size, page_size });
        Ok(gpu_va)
    }

    /// Release an exact reservation. Any overlapping mapping prevents release.
    pub fn free_space(
        &self,
        gpu_va: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<(), GpuAddressSpaceError> {
        if pages == 0 || page_size == 0 {
            return Err(GpuAddressSpaceError::InvalidFreeGeometry);
        }
        let size = u64::from(page_size)
            .checked_mul(pages)
            .ok_or(GpuAddressSpaceError::InvalidFreeGeometry)?;
        let end = checked_end(gpu_va, size).ok_or(GpuAddressSpaceError::InvalidFreeGeometry)?;

        let mut state = self.lock();
        if state.mappings.iter().any(|mapping| {
            let Some(mapping_end) = checked_end(mapping.gpu_va, mapping.size) else {
                return false;
            };
            gpu_va < mapping_end && mapping.gpu_va < end
        }) {
            return Err(GpuAddressSpaceError::ReservationStillMapped);
        }
        let index = state
            .reservations
            .iter()
            .position(|reservation| {
                reservation.base == gpu_va
                    && reservation.size == size
                    && reservation.page_size == page_size
            })
            .ok_or(GpuAddressSpaceError::ReservationNotFound)?;
        state.reservations.remove(index);
        Ok(())
    }

    /// Atomically release a batch of exact reservations. No reservation is
    /// removed if any requested interval is invalid, still mapped, duplicated,
    /// or missing. Used when a GPU address-space file descriptor is closed.
    pub fn free_spaces(
        &self,
        spaces: &[(u64, u64, u32)],
    ) -> Result<(), GpuAddressSpaceError> {
        if spaces.is_empty() {
            return Err(GpuAddressSpaceError::InvalidFreeGeometry);
        }
        let mut proposed = Vec::new();
        proposed.try_reserve_exact(spaces.len())
            .map_err(|_| GpuAddressSpaceError::MetadataAllocationFailure)?;
        for &(gpu_va, pages, page_size) in spaces {
            if pages == 0 || page_size == 0 {
                return Err(GpuAddressSpaceError::InvalidFreeGeometry);
            }
            let size = u64::from(page_size).checked_mul(pages)
                .ok_or(GpuAddressSpaceError::InvalidFreeGeometry)?;
            let end = checked_end(gpu_va, size)
                .ok_or(GpuAddressSpaceError::InvalidFreeGeometry)?;
            proposed.push((Reservation { base: gpu_va, size, page_size }, end));
        }
        let mut state = self.lock();
        for (index, (candidate, candidate_end)) in proposed.iter().enumerate() {
            if state.mappings.iter().any(|mapping| {
                checked_end(mapping.gpu_va, mapping.size).is_some_and(|end| {
                    candidate.base < end && mapping.gpu_va < *candidate_end
                })
            }) {
                return Err(GpuAddressSpaceError::ReservationStillMapped);
            }
            if !state.reservations.contains(candidate) {
                return Err(GpuAddressSpaceError::ReservationNotFound);
            }
            if proposed.iter().take(index).any(|(other, other_end)| {
                candidate.base < *other_end && other.base < *candidate_end
            }) {
                return Err(GpuAddressSpaceError::ReservationOverlap);
            }
        }
        state.reservations.retain(|existing| {
            !proposed.iter().any(|(candidate, _)| candidate == existing)
        });
        Ok(())
    }

    /// Remove exact VA-region descriptors after all their reservations and
    /// mappings have been released. This restores the per-process manager
    /// when the owning nvhost-as-gpu descriptor is closed.
    pub fn remove_va_regions(
        &self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), GpuAddressSpaceError> {
        if regions.is_empty() {
            return Err(GpuAddressSpaceError::InvalidVaRegionGeometry);
        }
        let mut proposed = Vec::new();
        proposed.try_reserve_exact(regions.len())
            .map_err(|_| GpuAddressSpaceError::MetadataAllocationFailure)?;
        for &(base, page_size, page_count) in regions {
            if page_size == 0 || page_count == 0 {
                return Err(GpuAddressSpaceError::InvalidVaRegionGeometry);
            }
            let size = u64::from(page_size).checked_mul(page_count)
                .ok_or(GpuAddressSpaceError::InvalidVaRegionGeometry)?;
            let end = checked_end(base, size).ok_or(GpuAddressSpaceError::VaRegionOverflow)?;
            proposed.push((VaRegion { base, page_size, page_count }, end));
        }
        let mut state = self.lock();
        for (index, (candidate, candidate_end)) in proposed.iter().enumerate() {
            if !state.va_regions.contains(candidate) {
                return Err(GpuAddressSpaceError::OverlappingVaRegion);
            }
            if state.reservations.iter().any(|reservation| {
                checked_end(reservation.base, reservation.size).is_some_and(|end| {
                    candidate.base < end && reservation.base < *candidate_end
                })
            }) || state.mappings.iter().any(|mapping| {
                checked_end(mapping.gpu_va, mapping.size).is_some_and(|end| {
                    candidate.base < end && mapping.gpu_va < *candidate_end
                })
            }) {
                return Err(GpuAddressSpaceError::ReservationStillMapped);
            }
            if proposed.iter().take(index).any(|(other, other_end)| {
                candidate.base < *other_end && other.base < *candidate_end
            }) {
                return Err(GpuAddressSpaceError::OverlappingVaRegion);
            }
        }
        state.va_regions.retain(|existing| {
            !proposed.iter().any(|(candidate, _)| candidate == existing)
        });
        Ok(())
    }

    /// Fixed-offset MAP_BUFFER_EX subset. Auto-placement, compression types,
    /// cache policy and physical page-table construction are not implemented.
    pub fn map_buffer_at(
        &self,
        memory_handle: u32,
        buffer_offset: u64,
        mapping_size: u64,
        gpu_va: u64,
    ) -> Result<(), GpuAddressSpaceError> {
        let mut state = self.lock();
        let object = state
            .memory_objects
            .iter()
            .find(|object| object.handle == memory_handle)
            .copied()
            .ok_or(GpuAddressSpaceError::MemoryHandleNotFound)?;

        checked_end(buffer_offset, mapping_size)
            .filter(|end| *end <= object.size)
            .ok_or(GpuAddressSpaceError::InvalidBufferMappingRange)?;
        let gpu_end = checked_end(gpu_va, mapping_size)
            .ok_or(GpuAddressSpaceError::InvalidBufferMappingRange)?;

        if !state.reservations.iter().any(|reservation| {
            checked_end(reservation.base, reservation.size)
                .is_some_and(|end| gpu_va >= reservation.base && gpu_end <= end)
        }) {
            return Err(GpuAddressSpaceError::GpuVaNotReserved);
        }

        for mapping in &state.mappings {
            if let Some(existing_end) = checked_end(mapping.gpu_va, mapping.size) {
                if gpu_va < existing_end && mapping.gpu_va < gpu_end {
                    return Err(GpuAddressSpaceError::GpuVaMappingOverlap);
                }
            }
        }
        if state.mappings.len() >= MAX_GPU_MAPPINGS {
            return Err(GpuAddressSpaceError::TooManyMappings);
        }

        state.mappings.push(Mapping {
            gpu_va,
            size: mapping_size,
            memory_handle,
            buffer_offset,
            allocation_generation: object.allocation_generation,
        });
        Ok(())
    }

    /// Check whether one complete range is covered by a reservation with
    /// the requested page geometry. NVHost MapBufferEx may map inside a
    /// reservation created earlier by ALLOC_SPACE.
    pub fn contains_reservation(
        &self,
        gpu_va: u64,
        size: u64,
        page_size: u32,
    ) -> bool {
        let Some(end) = checked_end(gpu_va, size) else { return false; };
        self.lock().reservations.iter().any(|reservation| {
            reservation.page_size == page_size
                && checked_end(reservation.base, reservation.size).is_some_and(|limit| {
                    gpu_va >= reservation.base && end <= limit
                })
        })
    }

    /// Remove the mapping whose base exactly equals gpu_va.
    pub fn unmap_buffer(&self, gpu_va: u64) -> Result<(), GpuAddressSpaceError> {
        let mut state = self.lock();
        let index = state
            .mappings
            .iter()
            .position(|mapping| mapping.gpu_va == gpu_va)
            .ok_or(GpuAddressSpaceError::GpuMappingNotFound)?;
        state.mappings.remove(index);
        Ok(())
    }

    /// Resolve a complete range contained in one mapping. The returned
    /// generation is copied from the mapping, not re-read from a mutable handle.
    pub fn resolve(
        &self,
        gpu_va: u64,
        size: u64,
    ) -> Result<ResolvedGpuMapping, GpuAddressSpaceError> {
        let end = checked_end(gpu_va, size)
            .ok_or(GpuAddressSpaceError::InvalidResolveRange)?;
        let state = self.lock();
        for mapping in &state.mappings {
            let mapping_end = checked_end(mapping.gpu_va, mapping.size)
                .ok_or(GpuAddressSpaceError::InvalidBufferMappingRange)?;
            if gpu_va >= mapping.gpu_va && end <= mapping_end {
                let delta = gpu_va - mapping.gpu_va;
                let buffer_offset = mapping
                    .buffer_offset
                    .checked_add(delta)
                    .ok_or(GpuAddressSpaceError::InvalidBufferMappingRange)?;
                return Ok(ResolvedGpuMapping {
                    memory_handle: mapping.memory_handle,
                    buffer_offset,
                    contiguous_bytes: mapping_end - gpu_va,
                    allocation_generation: mapping.allocation_generation,
                });
            }
        }
        Err(GpuAddressSpaceError::GpuMappingNotFoundForAddress)
    }

    pub fn reservation_count(&self) -> usize {
        self.lock().reservations.len()
    }

    pub fn mapping_count(&self) -> usize {
        self.lock().mappings.len()
    }

    pub fn stats(&self) -> AddressSpaceStats {
        let state = self.lock();
        AddressSpaceStats {
            va_regions: state.va_regions.len(),
            memory_objects: state.memory_objects.len(),
            reservations: state.reservations.len(),
            mappings: state.mappings.len(),
        }
    }

    /// Clear all metadata. The owning runtime must first ensure no in-flight
    /// GPU operation can still dereference mappings represented by this space.
    pub fn clear(&self) {
        *self.lock() = State::default();
    }

    pub const fn abi_self_check() -> bool {
        core::mem::size_of::<VaRegion>() == 24
            && core::mem::size_of::<ResolvedGpuMapping>() == 32
            && core::mem::size_of::<GpuAddressSpaceError>() == 1
    }
}

fn checked_end(base: u64, size: u64) -> Option<u64> {
    if size == 0 {
        return None;
    }
    base.checked_add(size)
}

fn align_up(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 {
        return None;
    }
    let remainder = value % alignment;
    if remainder == 0 {
        Some(value)
    } else {
        value.checked_add(alignment - remainder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    fn address_space(base: u64, page_size: u32, page_count: u64) -> TegraGpuAddressSpace {
        let space = TegraGpuAddressSpace::new();
        space.add_va_region(base, page_size, page_count).unwrap();
        space
    }

    #[test]
    fn reports_stable_layouts() {
        assert!(TegraGpuAddressSpace::abi_self_check());
    }

    #[test]
    fn adds_regions_and_rejects_invalid_geometry_overlap_and_overflow() {
        let space = address_space(0x1000_0000, 0x1000, 8);
        assert_eq!(
            space.add_va_region(0x1000_7000, 0x1000, 2),
            Err(GpuAddressSpaceError::OverlappingVaRegion)
        );
        assert_eq!(
            space.add_va_region(0, 0, 1),
            Err(GpuAddressSpaceError::InvalidVaRegionGeometry)
        );
        assert_eq!(
            space.add_va_region(u64::MAX - 0xFFF, 0x1000, 2),
            Err(GpuAddressSpaceError::VaRegionOverflow)
        );
        assert_eq!(
            space.add_va_region(0x2000_0000, u32::MAX, u64::MAX),
            Err(GpuAddressSpaceError::InvalidVaRegionGeometry)
        );
        assert_eq!(space.stats().va_regions, 1);
    }

    #[test]
    fn registers_backed_and_metadata_memory_with_distinct_generation_rules() {
        let space = address_space(0x1000, 0x1000, 4);
        assert_eq!(
            space.register_memory(7, 0x4000, 0),
            Err(GpuAddressSpaceError::BackedMemoryGenerationRequired)
        );
        assert_eq!(
            space.register_memory(0, 0x1000, 1),
            Err(GpuAddressSpaceError::InvalidMemoryObject)
        );
        assert_eq!(
            space.register_metadata_memory(8, 0),
            Err(GpuAddressSpaceError::InvalidMemoryObject)
        );
        space.register_memory(7, 0x4000, 101).unwrap();
        assert_eq!(
            space.register_metadata_memory(7, 0x4000),
            Err(GpuAddressSpaceError::DuplicateMemoryHandle)
        );
        space.register_metadata_memory(8, 0x4000).unwrap();
        assert_eq!(space.stats().memory_objects, 2);
    }

    #[test]
    fn allocation_is_first_fit_aligned_and_skips_existing_reservations() {
        let space = address_space(0x1000_0000, 0x1000, 16);
        assert_eq!(space.allocate_space(4, 0x1000, 0x1000), Ok(0x1000_0000));
        assert_eq!(space.allocate_space(2, 0x1000, 0x2000), Ok(0x1000_4000));
        assert_eq!(space.allocate_space(1, 0x1000, 0x1000), Ok(0x1000_6000));
        assert_eq!(
            space.allocate_space(1, 0x2000, 0x1000),
            Err(GpuAddressSpaceError::NoVaRegionSpaceAvailable)
        );
        assert_eq!(space.reservation_count(), 3);
    }

    #[test]
    fn allocation_failure_does_not_leave_partial_reservation() {
        let space = address_space(0x4000_0000, 0x1000, 2);
        assert_eq!(
            space.allocate_space(3, 0x1000, 0x1000),
            Err(GpuAddressSpaceError::NoVaRegionSpaceAvailable)
        );
        assert_eq!(space.allocate_space(0, 0x1000, 0x1000), Err(GpuAddressSpaceError::InvalidAllocationGeometry));
        assert_eq!(space.allocate_space(1, 0x1000, 0), Err(GpuAddressSpaceError::InvalidAllocationGeometry));
        assert_eq!(space.reservation_count(), 0);
    }

    #[test]
    fn mapping_resolves_offset_contiguous_length_and_allocation_generation() {
        let space = address_space(0x1000_0000, 0x10000, 64);
        space.register_memory(7, 0x40000, 101).unwrap();
        assert_eq!(space.allocate_space(4, 0x10000, 0x10000), Ok(0x1000_0000));
        space.map_buffer_at(7, 0x2000, 0x8000, 0x1000_0000).unwrap();

        let resolved = space.resolve(0x1000_1000, 0x100).unwrap();
        assert_eq!(resolved.memory_handle, 7);
        assert_eq!(resolved.buffer_offset, 0x3000);
        assert_eq!(resolved.contiguous_bytes, 0x7000);
        assert_eq!(resolved.allocation_generation, 101);
    }

    #[test]
    fn overlapping_mappings_are_rejected_and_memory_cannot_be_unregistered_early() {
        let space = address_space(0x1000_0000, 0x1000, 8);
        space.register_memory(7, 0x8000, 11).unwrap();
        space.allocate_space(8, 0x1000, 0x1000).unwrap();
        space.map_buffer_at(7, 0, 0x4000, 0x1000_0000).unwrap();
        assert_eq!(
            space.map_buffer_at(7, 0x1000, 0x1000, 0x1000_1000),
            Err(GpuAddressSpaceError::GpuVaMappingOverlap)
        );
        assert_eq!(
            space.unregister_memory(7),
            Err(GpuAddressSpaceError::MemoryObjectStillMapped)
        );
        assert_eq!(
            space.free_space(0x1000_0000, 8, 0x1000),
            Err(GpuAddressSpaceError::ReservationStillMapped)
        );
        assert_eq!(space.unmap_buffer(0x1000_0000), Ok(()));
        assert_eq!(space.free_space(0x1000_0000, 8, 0x1000), Ok(()));
        assert_eq!(space.unregister_memory(7), Ok(()));
    }

    #[test]
    fn mapping_rejects_bad_ranges_unreserved_va_and_missing_memory() {
        let space = address_space(0x2000_0000, 0x1000, 8);
        space.register_metadata_memory(8, 0x4000).unwrap();
        let va = space.allocate_space(4, 0x1000, 0x1000).unwrap();
        assert_eq!(
            space.map_buffer_at(99, 0, 0x1000, va),
            Err(GpuAddressSpaceError::MemoryHandleNotFound)
        );
        assert_eq!(
            space.map_buffer_at(8, 0x3000, 0x2000, va),
            Err(GpuAddressSpaceError::InvalidBufferMappingRange)
        );
        assert_eq!(
            space.map_buffer_at(8, 0, 0x1000, va + 0x4000),
            Err(GpuAddressSpaceError::GpuVaNotReserved)
        );
        assert_eq!(
            space.map_buffer_at(8, 0, u64::MAX, va),
            Err(GpuAddressSpaceError::InvalidBufferMappingRange)
        );
        assert_eq!(space.mapping_count(), 0);
    }

    #[test]
    fn resolve_rejects_zero_cross_mapping_and_unmapped_ranges() {
        let space = address_space(0x3000_0000, 0x1000, 4);
        space.register_memory(9, 0x4000, 9).unwrap();
        let va = space.allocate_space(4, 0x1000, 0x1000).unwrap();
        space.map_buffer_at(9, 0, 0x4000, va).unwrap();
        assert_eq!(space.resolve(va + 0x3FFF, 1).unwrap().contiguous_bytes, 1);
        assert_eq!(
            space.resolve(va + 0x3FFF, 2),
            Err(GpuAddressSpaceError::GpuMappingNotFoundForAddress)
        );
        assert_eq!(
            space.resolve(va, 0),
            Err(GpuAddressSpaceError::InvalidResolveRange)
        );
        assert_eq!(
            space.resolve(u64::MAX - 1, 8),
            Err(GpuAddressSpaceError::InvalidResolveRange)
        );
    }

    #[test]
    fn metadata_mapping_has_zero_generation_but_backed_mapping_preserves_generation() {
        let space = address_space(0x5000_0000, 0x1000, 8);
        space.register_metadata_memory(1, 0x4000).unwrap();
        space.register_memory(2, 0x4000, 0x1234).unwrap();
        let va1 = space.allocate_space(4, 0x1000, 0x1000).unwrap();
        let va2 = space.allocate_space(4, 0x1000, 0x1000).unwrap();
        space.map_buffer_at(1, 0, 0x4000, va1).unwrap();
        space.map_buffer_at(2, 0, 0x4000, va2).unwrap();
        assert_eq!(space.resolve(va1, 4).unwrap().allocation_generation, 0);
        assert_eq!(space.resolve(va2, 4).unwrap().allocation_generation, 0x1234);
    }

    #[test]
    fn reused_numeric_handle_and_gpu_va_cannot_authorize_old_generation() {
        let space = address_space(0x6000_0000, 0x1000, 16);
        space.register_memory(17, 0x4000, 101).unwrap();
        let va = space.allocate_space(4, 0x1000, 0x1000).unwrap();
        space.map_buffer_at(17, 0, 0x4000, va).unwrap();
        let stale_snapshot = space.resolve(va + 0x100, 0x100).unwrap();
        assert_eq!(stale_snapshot.allocation_generation, 101);

        space.unmap_buffer(va).unwrap();
        space.free_space(va, 4, 0x1000).unwrap();
        space.unregister_memory(17).unwrap();
        space.register_memory(17, 0x2000, 202).unwrap();
        let new_va = space.allocate_space(2, 0x1000, 0x1000).unwrap();
        assert_eq!(new_va, va);
        space.map_buffer_at(17, 0, 0x2000, new_va).unwrap();
        let current = space.resolve(new_va + 0x100, 0x100).unwrap();
        assert_eq!(current.allocation_generation, 202);
        assert_ne!(stale_snapshot.allocation_generation, current.allocation_generation);
    }

    #[test]
    fn free_requires_exact_base_size_and_page_size() {
        let space = address_space(0x7000_0000, 0x1000, 8);
        let va = space.allocate_space(4, 0x1000, 0x1000).unwrap();
        assert_eq!(
            space.free_space(va, 2, 0x1000),
            Err(GpuAddressSpaceError::ReservationNotFound)
        );
        assert_eq!(
            space.free_space(va, 4, 0x2000),
            Err(GpuAddressSpaceError::ReservationNotFound)
        );
        assert_eq!(
            space.free_space(va, 0, 0x1000),
            Err(GpuAddressSpaceError::InvalidFreeGeometry)
        );
        assert_eq!(space.free_space(va, 4, 0x1000), Ok(()));
    }

    #[test]
    fn fixed_reservations_are_contained_aligned_and_non_overlapping() {
        let space = address_space(0xA000_0000, 0x1000, 16);
        assert_eq!(space.reserve_space_at(0xA000_2000, 2, 0x1000), Ok(0xA000_2000));
        assert_eq!(
            space.reserve_space_at(0xA000_3000, 2, 0x1000),
            Err(GpuAddressSpaceError::ReservationOverlap)
        );
        assert_eq!(
            space.reserve_space_at(0xA000_1001, 1, 0x1000),
            Err(GpuAddressSpaceError::InvalidAllocationGeometry)
        );
        assert_eq!(
            space.reserve_space_at(0xA100_0000, 1, 0x1000),
            Err(GpuAddressSpaceError::GpuVaNotReserved)
        );
        assert_eq!(space.reservation_count(), 1);
    }

    #[test]
    fn batch_free_is_atomic_and_rejects_mapped_or_duplicate_reservations() {
        let space = address_space(0xB000_0000, 0x1000, 16);
        space.register_memory(3, 0x4000, 30).unwrap();
        let first = space.reserve_space_at(0xB000_0000, 2, 0x1000).unwrap();
        let second = space.reserve_space_at(0xB000_2000, 2, 0x1000).unwrap();

        assert_eq!(
            space.free_spaces(&[(first, 2, 0x1000), (0xB000_4000, 1, 0x1000)]),
            Err(GpuAddressSpaceError::ReservationNotFound)
        );
        assert_eq!(space.reservation_count(), 2);

        assert_eq!(
            space.free_spaces(&[(first, 2, 0x1000), (first, 2, 0x1000)]),
            Err(GpuAddressSpaceError::ReservationOverlap)
        );
        assert_eq!(space.reservation_count(), 2);

        space.map_buffer_at(3, 0, 0x1000, first).unwrap();
        assert_eq!(
            space.free_spaces(&[(first, 2, 0x1000), (second, 2, 0x1000)]),
            Err(GpuAddressSpaceError::ReservationStillMapped)
        );
        assert_eq!(space.reservation_count(), 2);

        space.unmap_buffer(first).unwrap();
        assert_eq!(space.free_spaces(&[(first, 2, 0x1000), (second, 2, 0x1000)]), Ok(()));
        assert_eq!(space.reservation_count(), 0);
    }

    #[test]
    fn va_region_removal_is_atomic_and_requires_no_reservations_or_mappings() {
        let space = TegraGpuAddressSpace::new();
        space.add_va_regions(&[
            (0xC000_0000, 0x1000, 8),
            (0xD000_0000, 0x10000, 4),
        ]).unwrap();
        let reservation = space.reserve_space_at(0xC000_0000, 2, 0x1000).unwrap();

        assert_eq!(
            space.remove_va_regions(&[
                (0xC000_0000, 0x1000, 8),
                (0xE000_0000, 0x1000, 8),
            ]),
            Err(GpuAddressSpaceError::OverlappingVaRegion)
        );
        assert_eq!(space.stats().va_regions, 2);

        assert_eq!(
            space.remove_va_regions(&[(0xC000_0000, 0x1000, 8)]),
            Err(GpuAddressSpaceError::ReservationStillMapped)
        );
        assert_eq!(space.stats().va_regions, 2);

        space.free_space(reservation, 2, 0x1000).unwrap();
        assert_eq!(
            space.remove_va_regions(&[
                (0xC000_0000, 0x1000, 8),
                (0xD000_0000, 0x10000, 4),
            ]),
            Ok(())
        );
        assert_eq!(space.stats().va_regions, 0);
    }

    #[test]
    fn clear_removes_all_address_space_metadata() {
        let space = address_space(0x8000_0000, 0x1000, 4);
        space.register_metadata_memory(1, 0x4000).unwrap();
        let va = space.allocate_space(4, 0x1000, 0x1000).unwrap();
        space.map_buffer_at(1, 0, 0x4000, va).unwrap();
        space.clear();
        assert_eq!(
            space.stats(),
            AddressSpaceStats {
                va_regions: 0,
                memory_objects: 0,
                reservations: 0,
                mappings: 0,
            }
        );
    }

    #[test]
    fn concurrent_resolve_and_mapping_replacement_observe_atomic_states() {
        let space = Arc::new(address_space(0x9000_0000, 0x1000, 4));
        space.register_memory(9, 0x4000, 9).unwrap();
        let va = space.allocate_space(4, 0x1000, 0x1000).unwrap();
        space.map_buffer_at(9, 0, 0x4000, va).unwrap();

        let reader_space = Arc::clone(&space);
        let reader = thread::spawn(move || {
            let mut successful = 0usize;
            for _ in 0..5_000 {
                if let Ok(mapping) = reader_space.resolve(va, 16) {
                    assert_eq!(mapping.memory_handle, 9);
                    assert_eq!(mapping.allocation_generation, 9);
                    successful += 1;
                }
            }
            successful
        });

        let writer_space = Arc::clone(&space);
        let writer = thread::spawn(move || {
            for _ in 0..1_000 {
                writer_space.unmap_buffer(va).unwrap();
                writer_space.map_buffer_at(9, 0, 0x4000, va).unwrap();
            }
        });
        let successful = reader.join().unwrap();
        writer.join().unwrap();
        assert!(successful > 0);
        assert_eq!(space.mapping_count(), 1);
    }
}
