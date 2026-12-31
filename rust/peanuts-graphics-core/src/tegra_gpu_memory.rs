//! Rust-owned backing-memory lifecycle joining GPU VA, resource pins and submissions.
//!
//! A Vulkan backend implements the allocation, host mapping, flush and invalidate
//! methods. Non-coherent implementations must round maintenance ranges to the
//! device's nonCoherentAtomSize and clamp them to the allocation. This module
//! provides the lifecycle contract and deterministic tests; it does not itself
//! instantiate VkDeviceMemory/VkBuffer or claim a live Android Vulkan adapter.

use crate::memory::{VramChargeLease, VramManager, DEFAULT_SOFT_LIMIT_PERCENT};
use crate::parallel_runtime_contracts::{GpuAllocationIdentity, PreparedGpuSubmission, ResourceAccess};
use crate::resource_registry::{ResourceRegistry, PIN_KIND_GPU_MAPPING, PIN_KIND_IN_FLIGHT};
use crate::submission_tracker::SubmissionTracker;
use crate::tegra_gpu_address_space::{GpuAddressSpaceError, TegraGpuAddressSpace};
use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

pub const GPU_MEMORY_RESOURCE_KIND: u32 = 1;
pub const MAX_GPU_MEMORY_ALLOCATIONS: usize = 65_536;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GpuByteRange {
    pub offset: u64,
    pub size: u64,
}
impl GpuByteRange {
    fn end(self) -> Option<u64> {
        if self.size == 0 { None } else { self.offset.checked_add(self.size) }
    }

    fn overlaps(self, other: Self) -> bool {
        match (self.end(), other.end()) {
            (Some(self_end), Some(other_end)) => {
                self.offset < other_end && other.offset < self_end
            }
            _ => false,
        }
    }
}

/// Owned device backing and its host-visible cache-maintenance boundary.
/// Coherent backends may implement flush/invalidate as no-ops. cpu_read/write
/// must fail for allocations that are not actually host visible.
pub trait GpuMemoryBackend: Send + Sync {
    type Backing: Send + Sync + 'static;
    type Error: Copy + Debug + Eq + PartialEq;

    fn allocate(&self, byte_len: u64, alignment: u64) -> Result<Self::Backing, Self::Error>;
    fn release(&self, backing: Self::Backing);
    fn cpu_write(&self, backing: &Self::Backing, offset: u64, bytes: &[u8]) -> Result<(), Self::Error>;
    /// Fill a host-visible backing range in place. The nested result is the
    /// caller's source-read result; the outer result reports backend failure.
    /// Implementations must not expose the mapped slice beyond this call.
    fn cpu_write_with(
        &self,
        backing: &Self::Backing,
        offset: u64,
        size: u64,
        writer: impl FnOnce(&mut [u8]) -> Result<(), i32>,
    ) -> Result<Result<(), i32>, Self::Error>;
    fn cpu_read(&self, backing: &Self::Backing, offset: u64, output: &mut [u8]) -> Result<(), Self::Error>;
    fn flush_cpu_writes(&self, backing: &Self::Backing, offset: u64, size: u64) -> Result<(), Self::Error>;
    fn invalidate_cpu_reads(&self, backing: &Self::Backing, offset: u64, size: u64) -> Result<(), Self::Error>;

    /// Actual bytes reserved by the backend, including Vulkan requirement
    /// padding/alignment. The default preserves exact-size host test backends.
    fn backing_allocation_size(&self, _backing: &Self::Backing, logical_size: u64) -> u64 {
        logical_size
    }

    /// Return a backend-native resource handle and its actual backing size when
    /// the backend can safely expose them to a trusted in-process adapter.
    /// Guest-visible addresses and opaque resource IDs never replace this handle.
    fn native_resource_info(&self, _backing: &Self::Backing) -> Option<(u64, u64)> {
        None
    }

    /// Physical backend pool metrics, when the backend supports shared blocks.
    /// These do not replace logical live-byte accounting.
    fn backing_pool_stats(&self) -> Option<GpuBackingPoolStats> {
        None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GpuMemoryError<E: Copy + Debug + Eq + PartialEq> {
    InvalidConfiguration,
    InvalidAllocation,
    AllocationLimitReached,
    MemoryHandleExhausted,
    AccountingIdExhausted,
    StaleAllocation,
    AllocationInUse,
    InvalidRange,
    AccessDenied,
    PendingGpuWrite,
    PendingGpuAccess,
    IncompleteUpload,
    MissingNativeBacking,
    NativeBackingTooSmall,
    SubmissionNotFound,
    SubmissionAlreadyCommitted,
    InvalidGpuWriteSet,
    AddressSpace(GpuAddressSpaceError),
    ResourceRegistry(i32),
    SubmissionTracker(i32),
    VramAccounting(i32),
    MetadataAllocationFailure,
    Backend(E),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GpuBackingPoolStats {
    pub block_count: usize,
    pub allocated_bytes: u64,
    pub idle_block_count: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GpuMemoryStats {
    pub allocation_count: usize,
    pub prepared_submission_count: usize,
    pub submitted_resource_references: usize,
    pub used_bytes: u64,
    /// Admission ceiling for live suballocation bytes after pool reserve.
    pub budget_bytes: u64,
    /// Aggregate GPU share supplied by the Android guest-memory policy.
    pub total_budget_bytes: u64,
    /// Fixed physical shared-block reserve included in total_budget_bytes.
    pub pool_reserve_bytes: u64,
    pub completed_submission_serial: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedGpuMemoryRange {
    pub allocation: GpuAllocationIdentity,
    pub allocation_offset: u64,
    pub contiguous_bytes: u64,
}

/// A fully validated native Vulkan backing range for a guest GPU address.
/// `native_handle` is opaque and may only be interpreted by the trusted Vulkan adapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedNativeGpuMemoryRange {
    pub allocation: GpuAllocationIdentity,
    pub allocation_offset: u64,
    pub requested_bytes: u64,
    pub contiguous_bytes: u64,
    pub native_handle: u64,
    pub native_byte_len: u64,
}

struct AllocationRecord<T> {
    identity: GpuAllocationIdentity,
    memory_handle: u32,
    page_count: u64,
    accounting_id: u64,
    backing: T,
    dirty_cpu_ranges: Vec<GpuByteRange>,
    /// Ranges touched by uploads that did not finish successfully. They cannot
    /// be submitted until a later successful write fully repairs the range.
    invalid_cpu_ranges: Vec<GpuByteRange>,
    /// Every prepared or committed GPU access pins the contents against CPU
    /// writes until its actual completion fence enters the contiguous watermark.
    pending_gpu_access_serials: HashSet<u64>,
    /// Prepared GPU writes block CPU reads before queue submission is committed.
    pending_gpu_write_serials: HashSet<u64>,
    last_gpu_write_serial: u64,
}
struct SubmissionRecord {
    resource_ids: Vec<u64>,
    gpu_write_resource_ids: Vec<u64>,
    committed: bool,
}
struct ManagerState<T> {
    next_memory_handle: u32,
    allocations: HashMap<u64, AllocationRecord<T>>,
    submissions: HashMap<u64, SubmissionRecord>,
}
impl<T> Default for ManagerState<T> {
    fn default() -> Self {
        Self { next_memory_handle: 1, allocations: HashMap::new(), submissions: HashMap::new() }
    }
}

/// One Rust owner for backing storage, guest GPU VA and submission lifetimes.
/// Pins are retained until the contiguous completion watermark advances. This
/// is conservative for out-of-order fences but prevents premature destruction.
pub struct TegraGpuMemoryManager<B: GpuMemoryBackend> {
    backend: B,
    address_space: TegraGpuAddressSpace,
    resource_registry: ResourceRegistry,
    submission_tracker: SubmissionTracker,
    vram: Arc<VramManager>,
    page_size: u32,
    pool_reserve_bytes: u64,
    total_budget_bytes: AtomicU64,
    state: Mutex<ManagerState<B::Backing>>,
}
impl<B: GpuMemoryBackend> TegraGpuMemoryManager<B> {
    /// Construct a manager whose full GPU share includes a separately bounded
    /// physical shared-block reserve. Live suballocations receive only the
    /// remainder; the two limits can never add up to more than the total share.
    pub(crate) fn new_with_pool_reserve(
        backend: B,
        address_space: TegraGpuAddressSpace,
        page_size: u32,
        total_budget_bytes: u64,
        pool_reserve_bytes: u64,
    ) -> Option<Self> {
        if page_size == 0
            || total_budget_bytes == 0
            || pool_reserve_bytes >= total_budget_bytes
        {
            return None;
        }
        let live_budget_bytes = total_budget_bytes.checked_sub(pool_reserve_bytes)?;
        Some(Self {
            backend,
            address_space,
            resource_registry: ResourceRegistry::new(),
            submission_tracker: SubmissionTracker::new(),
            vram: Arc::new(VramManager::new(live_budget_bytes, DEFAULT_SOFT_LIMIT_PERCENT)?),
            page_size,
            pool_reserve_bytes,
            total_budget_bytes: AtomicU64::new(total_budget_bytes),
            state: Mutex::new(ManagerState::default()),
        })
    }

    /// Construct a manager without a separately accounted backend pool reserve.
    pub fn new(
        backend: B,
        address_space: TegraGpuAddressSpace,
        page_size: u32,
        budget_bytes: u64,
    ) -> Option<Self> {
        if page_size == 0 || budget_bytes == 0 { return None; }
        Some(Self {
            backend,
            address_space,
            resource_registry: ResourceRegistry::new(),
            submission_tracker: SubmissionTracker::new(),
            vram: Arc::new(VramManager::new(budget_bytes, DEFAULT_SOFT_LIMIT_PERCENT)?),
            page_size,
            pool_reserve_bytes: 0,
            total_budget_bytes: AtomicU64::new(budget_bytes),
            state: Mutex::new(ManagerState::default()),
        })
    }
    fn lock(&self) -> MutexGuard<'_, ManagerState<B::Backing>> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn checked_record<'a>(
        state: &'a mut ManagerState<B::Backing>,
        identity: GpuAllocationIdentity,
    ) -> Result<&'a mut AllocationRecord<B::Backing>, GpuMemoryError<B::Error>> {
        identity.validate().map_err(|_| GpuMemoryError::InvalidAllocation)?;
        let record = state.allocations.get_mut(&identity.resource_id).ok_or(GpuMemoryError::StaleAllocation)?;
        if record.identity != identity { return Err(GpuMemoryError::StaleAllocation); }
        Ok(record)
    }

    /// Returns an opaque backend handle only for a still-live exact generation.
    /// This is intended for a trusted renderer adapter; guest code must never
    /// receive or interpret the native handle directly.
    pub fn native_resource_info(
        &self,
        identity: GpuAllocationIdentity,
    ) -> Result<Option<(u64, u64)>, GpuMemoryError<B::Error>> {
        identity.validate().map_err(|_| GpuMemoryError::InvalidAllocation)?;
        let state = self.lock();
        let record = state.allocations.get(&identity.resource_id)
            .ok_or(GpuMemoryError::StaleAllocation)?;
        if record.identity != identity {
            return Err(GpuMemoryError::StaleAllocation);
        }
        Ok(self.backend.native_resource_info(&record.backing))
    }

    /// Require an actual backend-native resource. Production Vulkan draw paths
    /// must not reinterpret a staging-only or opaque guest allocation as a
    /// bindable VkBuffer.
    pub fn require_native_resource_info(
        &self,
        identity: GpuAllocationIdentity,
    ) -> Result<(u64, u64), GpuMemoryError<B::Error>> {
        let (handle, byte_len) = self.native_resource_info(identity)?
            .ok_or(GpuMemoryError::MissingNativeBacking)?;
        if handle == 0 {
            return Err(GpuMemoryError::MissingNativeBacking);
        }
        if byte_len < identity.byte_len {
            return Err(GpuMemoryError::NativeBackingTooSmall);
        }
        Ok((handle, byte_len))
    }

    /// Resolve and validate the complete requested guest GPU-VA range and
    /// require a bindable native backing before the renderer records commands.
    pub fn resolve_native_gpu_address(
        &self,
        gpu_va: u64,
        size: u64,
        requested_access: ResourceAccess,
    ) -> Result<ResolvedNativeGpuMemoryRange, GpuMemoryError<B::Error>> {
        if size == 0 {
            return Err(GpuMemoryError::InvalidRange);
        }
        let resolved = self.resolve_gpu_address(gpu_va, size, requested_access)?;
        let end = resolved.allocation_offset
            .checked_add(size)
            .ok_or(GpuMemoryError::InvalidRange)?;
        if size > resolved.contiguous_bytes || end > resolved.allocation.byte_len {
            return Err(GpuMemoryError::InvalidRange);
        }
        let (native_handle, native_byte_len) =
            self.require_native_resource_info(resolved.allocation)?;
        if end > native_byte_len {
            return Err(GpuMemoryError::NativeBackingTooSmall);
        }
        Ok(ResolvedNativeGpuMemoryRange {
            allocation: resolved.allocation,
            allocation_offset: resolved.allocation_offset,
            requested_bytes: size,
            contiguous_bytes: resolved.contiguous_bytes,
            native_handle,
            native_byte_len,
        })
    }

    /// Allocates storage, reserves/maps guest VA, registers a resource generation,
    /// pins the mapping and charges the VRAM budget transactionally.
    pub fn allocate(
        &self,
        byte_len: u64,
        alignment: u64,
        access: ResourceAccess,
    ) -> Result<GpuAllocationIdentity, GpuMemoryError<B::Error>> {
        if byte_len == 0 || alignment == 0 { return Err(GpuMemoryError::InvalidAllocation); }
        let page_size = u64::from(self.page_size);
        let page_count = byte_len.checked_add(page_size - 1).ok_or(GpuMemoryError::InvalidAllocation)? / page_size;
        if page_count == 0 { return Err(GpuMemoryError::InvalidAllocation); }

        let mut state = self.lock();
        if state.allocations.len() >= MAX_GPU_MEMORY_ALLOCATIONS { return Err(GpuMemoryError::AllocationLimitReached); }
        // Reserve the final owner slot before acquiring any backend, VA, pin or
        // accounting resources. The final insertion cannot allocate.
        state.allocations.try_reserve(1)
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        let memory_handle = state.next_memory_handle;
        if memory_handle == 0 { return Err(GpuMemoryError::MemoryHandleExhausted); }
        state.next_memory_handle = memory_handle.checked_add(1).unwrap_or(0);

        let backing = self.backend.allocate(byte_len, alignment).map_err(GpuMemoryError::Backend)?;
        let backing_size = self.backend.backing_allocation_size(&backing, byte_len);
        if backing_size < byte_len || backing_size == 0 {
            self.backend.release(backing);
            return Err(GpuMemoryError::InvalidAllocation);
        }
        let gpu_va = match self.address_space.allocate_space(page_count, self.page_size, alignment.max(page_size)) {
            Ok(va) => va,
            Err(error) => { self.backend.release(backing); return Err(GpuMemoryError::AddressSpace(error)); }
        };
        let resource_id = match self.resource_registry.register(GPU_MEMORY_RESOURCE_KIND, &[]) {
            Ok(id) => id,
            Err(status) => {
                let _ = self.address_space.free_space(gpu_va, page_count, self.page_size);
                self.backend.release(backing);
                return Err(GpuMemoryError::ResourceRegistry(status));
            }
        };
        let generation = (resource_id >> 32) as u32;
        if generation == 0 {
            let _ = self.resource_registry.release(resource_id);
            let _ = self.address_space.free_space(gpu_va, page_count, self.page_size);
            self.backend.release(backing);
            return Err(GpuMemoryError::InvalidAllocation);
        }
        if let Err(error) = self.address_space.register_memory(memory_handle, byte_len, u64::from(generation)) {
            let _ = self.resource_registry.release(resource_id);
            let _ = self.address_space.free_space(gpu_va, page_count, self.page_size);
            self.backend.release(backing);
            return Err(GpuMemoryError::AddressSpace(error));
        }
        if let Err(error) = self.address_space.map_buffer_at(memory_handle, 0, byte_len, gpu_va) {
            let _ = self.address_space.unregister_memory(memory_handle);
            let _ = self.address_space.free_space(gpu_va, page_count, self.page_size);
            let _ = self.resource_registry.release(resource_id);
            self.backend.release(backing);
            return Err(GpuMemoryError::AddressSpace(error));
        }
        let pin_status = self.resource_registry.pin_many(&[resource_id], PIN_KIND_GPU_MAPPING);
        if pin_status != crate::resource_registry::STATUS_OK {
            let _ = self.address_space.unmap_buffer(gpu_va);
            let _ = self.address_space.unregister_memory(memory_handle);
            let _ = self.address_space.free_space(gpu_va, page_count, self.page_size);
            let _ = self.resource_registry.release(resource_id);
            self.backend.release(backing);
            return Err(GpuMemoryError::ResourceRegistry(pin_status));
        }
        let accounting_id = self.vram.allocate_id();
        if accounting_id == 0 {
            let _ = self.resource_registry.unpin_many(&[resource_id], PIN_KIND_GPU_MAPPING);
            let _ = self.address_space.unmap_buffer(gpu_va);
            let _ = self.address_space.unregister_memory(memory_handle);
            let _ = self.address_space.free_space(gpu_va, page_count, self.page_size);
            let _ = self.resource_registry.release(resource_id);
            self.backend.release(backing);
            return Err(GpuMemoryError::AccountingIdExhausted);
        }
        // Charge the actual backend allocation rather than the guest-visible
        // logical range. Vulkan's memory requirements can be larger than size.
        let accounting_status = self.vram.track(accounting_id, backing_size, 0, false);
        if accounting_status != crate::memory::STATUS_OK {
            let _ = self.resource_registry.unpin_many(&[resource_id], PIN_KIND_GPU_MAPPING);
            let _ = self.address_space.unmap_buffer(gpu_va);
            let _ = self.address_space.unregister_memory(memory_handle);
            let _ = self.address_space.free_space(gpu_va, page_count, self.page_size);
            let _ = self.resource_registry.release(resource_id);
            self.backend.release(backing);
            return Err(GpuMemoryError::VramAccounting(accounting_status));
        }
        let identity = GpuAllocationIdentity { resource_id, gpu_virtual_address: gpu_va, byte_len, generation, access };
        if identity.validate().is_err() {
            let _ = self.vram.forget(accounting_id);
            let _ = self.resource_registry.unpin_many(&[resource_id], PIN_KIND_GPU_MAPPING);
            let _ = self.address_space.unmap_buffer(gpu_va);
            let _ = self.address_space.unregister_memory(memory_handle);
            let _ = self.address_space.free_space(gpu_va, page_count, self.page_size);
            let _ = self.resource_registry.release(resource_id);
            self.backend.release(backing);
            return Err(GpuMemoryError::InvalidAllocation);
        }
        state.allocations.insert(resource_id, AllocationRecord {
            identity, memory_handle, page_count, accounting_id, backing,
            dirty_cpu_ranges: Vec::new(), invalid_cpu_ranges: Vec::new(),
            pending_gpu_access_serials: HashSet::new(),
            pending_gpu_write_serials: HashSet::new(), last_gpu_write_serial: 0,
        });
        Ok(identity)
    }

    /// Resolve guest VA to its owned allocation, checking mapping generation and
    /// shader/command access rights instead of trusting a recycled numeric handle.
    pub fn resolve_gpu_address(
        &self,
        gpu_va: u64,
        size: u64,
        requested_access: ResourceAccess,
    ) -> Result<ResolvedGpuMemoryRange, GpuMemoryError<B::Error>> {
        if size == 0 {
            return Err(GpuMemoryError::InvalidRange);
        }
        let state = self.lock();
        let mapping = self.address_space.resolve(gpu_va, size).map_err(GpuMemoryError::AddressSpace)?;
        let record = state.allocations.values().find(|r| r.memory_handle == mapping.memory_handle)
            .ok_or(GpuMemoryError::StaleAllocation)?;
        if u64::from(record.identity.generation) != mapping.allocation_generation {
            return Err(GpuMemoryError::StaleAllocation);
        }
        if !record.identity.access.permits(requested_access) { return Err(GpuMemoryError::AccessDenied); }
        let allocation_end = mapping.buffer_offset.checked_add(size)
            .ok_or(GpuMemoryError::InvalidRange)?;
        if size > mapping.contiguous_bytes || allocation_end > record.identity.byte_len {
            return Err(GpuMemoryError::InvalidRange);
        }
        Ok(ResolvedGpuMemoryRange {
            allocation: record.identity,
            allocation_offset: mapping.buffer_offset,
            contiguous_bytes: mapping.contiguous_bytes,
        })
    }

    /// Host write; waits for prior GPU writes, invalidates stale cache lines,
    /// updates mapped bytes and tracks the range for a later flush.
    pub fn write_cpu(
        &self,
        identity: GpuAllocationIdentity,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), GpuMemoryError<B::Error>> {
        if bytes.is_empty() { return Err(GpuMemoryError::InvalidRange); }
        let size = u64::try_from(bytes.len()).map_err(|_| GpuMemoryError::InvalidRange)?;
        let range = GpuByteRange { offset, size };
        let end = range.end().ok_or(GpuMemoryError::InvalidRange)?;
        let completed = self.submission_tracker.stats().completed_serial;
        let mut state = self.lock();
        let record = Self::checked_record(&mut state, identity)?;
        if end > identity.byte_len { return Err(GpuMemoryError::InvalidRange); }
        if !record.pending_gpu_access_serials.is_empty() {
            return Err(GpuMemoryError::PendingGpuAccess);
        }
        if !record.pending_gpu_write_serials.is_empty()
            || record.last_gpu_write_serial > completed
        {
            return Err(GpuMemoryError::PendingGpuWrite);
        }
        if record.last_gpu_write_serial != 0 {
            self.backend.invalidate_cpu_reads(&record.backing, offset, size).map_err(GpuMemoryError::Backend)?;
        }
        // Poison the entire destination before touching mapped memory. A backend
        // may fail after a partial write; only a successful complete write clears
        // this poison and makes the bytes eligible for GPU submission.
        let mut staged_dirty = Vec::new();
        staged_dirty.try_reserve_exact(record.dirty_cpu_ranges.len().saturating_add(1))
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        staged_dirty.extend_from_slice(&record.dirty_cpu_ranges);
        insert_dirty_range(&mut staged_dirty, range)
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        let mut staged_invalid = Vec::new();
        staged_invalid.try_reserve_exact(record.invalid_cpu_ranges.len().saturating_add(1))
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        staged_invalid.extend_from_slice(&record.invalid_cpu_ranges);
        insert_dirty_range(&mut staged_invalid, range)
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        record.dirty_cpu_ranges = staged_dirty;
        record.invalid_cpu_ranges = staged_invalid;
        self.backend.cpu_write(&record.backing, offset, bytes)
            .map_err(|error| GpuMemoryError::Backend(error))?;
        subtract_dirty_range(&mut record.invalid_cpu_ranges, range)
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        Ok(())
    }

    /// Populate a guest GPU allocation directly from a trusted source callback.
    ///
    /// Vulkan backends can copy from process-owned guest memory straight into
    /// persistently mapped VkDeviceMemory, avoiding a temporary snapshot Vec.
    /// The callback's error is kept separate from backend errors. The range is
    /// marked dirty even when the callback fails because it may have written a
    /// prefix before reporting its failure; callers should retire failed uploads.
    pub fn write_cpu_with(
        &self,
        identity: GpuAllocationIdentity,
        offset: u64,
        size: u64,
        writer: impl FnOnce(&mut [u8]) -> Result<(), i32>,
    ) -> Result<Result<(), i32>, GpuMemoryError<B::Error>> {
        let range = GpuByteRange { offset, size };
        let end = range.end().ok_or(GpuMemoryError::InvalidRange)?;
        let completed = self.submission_tracker.stats().completed_serial;
        let mut state = self.lock();
        let record = Self::checked_record(&mut state, identity)?;
        if end > identity.byte_len {
            return Err(GpuMemoryError::InvalidRange);
        }
        if !record.pending_gpu_access_serials.is_empty() {
            return Err(GpuMemoryError::PendingGpuAccess);
        }
        if !record.pending_gpu_write_serials.is_empty()
            || record.last_gpu_write_serial > completed
        {
            return Err(GpuMemoryError::PendingGpuWrite);
        }
        if record.last_gpu_write_serial != 0 {
            self.backend.invalidate_cpu_reads(&record.backing, offset, size)
                .map_err(GpuMemoryError::Backend)?;
        }
        let mut staged_dirty = Vec::new();
        staged_dirty.try_reserve_exact(record.dirty_cpu_ranges.len().saturating_add(1))
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        staged_dirty.extend_from_slice(&record.dirty_cpu_ranges);
        insert_dirty_range(&mut staged_dirty, range)
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        let mut staged_invalid = Vec::new();
        staged_invalid.try_reserve_exact(record.invalid_cpu_ranges.len().saturating_add(1))
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        staged_invalid.extend_from_slice(&record.invalid_cpu_ranges);
        insert_dirty_range(&mut staged_invalid, range)
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        record.dirty_cpu_ranges = staged_dirty;
        record.invalid_cpu_ranges = staged_invalid;
        match self.backend.cpu_write_with(&record.backing, offset, size, writer) {
            Ok(Ok(())) => {
                subtract_dirty_range(&mut record.invalid_cpu_ranges, range)
                    .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
                Ok(Ok(()))
            }
            Ok(Err(source_error)) => Ok(Err(source_error)),
            // The backend may have modified a prefix before reporting failure.
            // Keep the range poisoned and dirty so it cannot be submitted.
            Err(backend_error) => Err(GpuMemoryError::Backend(backend_error)),
        }
    }

    /// Explicit range flush. Unflushed portions remain dirty and are flushed
    /// automatically before a submission references the allocation.
    pub fn flush_cpu_writes(
        &self,
        identity: GpuAllocationIdentity,
        offset: u64,
        size: u64,
    ) -> Result<(), GpuMemoryError<B::Error>> {
        let range = GpuByteRange { offset, size };
        let end = range.end().ok_or(GpuMemoryError::InvalidRange)?;
        let mut state = self.lock();
        let record = Self::checked_record(&mut state, identity)?;
        if end > identity.byte_len { return Err(GpuMemoryError::InvalidRange); }
        if !record.pending_gpu_access_serials.is_empty() {
            return Err(GpuMemoryError::PendingGpuAccess);
        }
        self.backend.flush_cpu_writes(&record.backing, offset, size).map_err(GpuMemoryError::Backend)?;
        subtract_dirty_range(&mut record.dirty_cpu_ranges, range)
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        Ok(())
    }

    /// Invalidate then read CPU-visible bytes. GPU writes cannot be observed until
    /// their fence is covered by the tracker's contiguous completion watermark.
    pub fn read_cpu(
        &self,
        identity: GpuAllocationIdentity,
        offset: u64,
        size: usize,
    ) -> Result<Vec<u8>, GpuMemoryError<B::Error>> {
        if size == 0 { return Err(GpuMemoryError::InvalidRange); }
        let byte_len = u64::try_from(size).map_err(|_| GpuMemoryError::InvalidRange)?;
        let end = offset.checked_add(byte_len).ok_or(GpuMemoryError::InvalidRange)?;
        let completed = self.submission_tracker.stats().completed_serial;
        let mut state = self.lock();
        let record = Self::checked_record(&mut state, identity)?;
        if end > identity.byte_len { return Err(GpuMemoryError::InvalidRange); }
        if !record.pending_gpu_write_serials.is_empty()
            || record.last_gpu_write_serial > completed
        {
            return Err(GpuMemoryError::PendingGpuWrite);
        }
        // On non-coherent Vulkan memory, invalidating a range with unflushed
        // host writes can discard those writes. Flush every dirty host range
        // that overlaps this read before invalidating device-written cache lines.
        let read_range = GpuByteRange { offset, size: byte_len };
        let mut dirty_overlaps = Vec::new();
        dirty_overlaps.try_reserve_exact(record.dirty_cpu_ranges.len())
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        dirty_overlaps.extend(record.dirty_cpu_ranges.iter().copied()
            .filter(|dirty| dirty.overlaps(read_range)));
        let mut output = Vec::new();
        output.try_reserve_exact(size)
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        output.resize(size, 0);
        for dirty in dirty_overlaps {
            self.backend.flush_cpu_writes(
                &record.backing, dirty.offset, dirty.size,
            ).map_err(GpuMemoryError::Backend)?;
            subtract_dirty_range(&mut record.dirty_cpu_ranges, dirty)
                .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        }
        self.backend.invalidate_cpu_reads(&record.backing, offset, byte_len).map_err(GpuMemoryError::Backend)?;
        self.backend.cpu_read(&record.backing, offset, &mut output).map_err(GpuMemoryError::Backend)?;
        Ok(output)
    }

    /// Pin referenced allocations and flush CPU-dirty ranges before queue submit.
    /// The caller then invokes commit_submission only after queue submission succeeds.
    pub fn prepare_submission(
        &self,
        submission: &PreparedGpuSubmission,
        gpu_write_resource_ids: &[u64],
    ) -> Result<(), GpuMemoryError<B::Error>> {
        submission.validate().map_err(|_| GpuMemoryError::InvalidGpuWriteSet)?;
        let mut writes = Vec::new();
        writes.try_reserve_exact(gpu_write_resource_ids.len())
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        writes.extend_from_slice(gpu_write_resource_ids);
        writes.sort_unstable();
        writes.dedup();
        if writes.len() != gpu_write_resource_ids.len()
            || writes.iter().any(|id| !submission.resource_ids.contains(id)) {
            return Err(GpuMemoryError::InvalidGpuWriteSet);
        }
        let mut resource_ids = Vec::new();
        resource_ids.try_reserve_exact(submission.resource_ids.len())
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        resource_ids.extend_from_slice(&submission.resource_ids);

        let mut state = self.lock();
        if state.submissions.contains_key(&submission.serial) {
            return Err(GpuMemoryError::SubmissionTracker(crate::submission_tracker::STATUS_SERIAL_ALREADY_RESERVED));
        }
        state.submissions.try_reserve(1)
            .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;

        // Validate all identities and reserve every pending-set slot before the
        // first flush, pin, or tracker mutation. Subsequent inserts are allocation-free.
        for id in &resource_ids {
            let record = state.allocations.get_mut(id).ok_or(GpuMemoryError::StaleAllocation)?;
            if !record.invalid_cpu_ranges.is_empty() {
                return Err(GpuMemoryError::IncompleteUpload);
            }
            record.pending_gpu_access_serials.try_reserve(1)
                .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        }
        for id in &writes {
            let record = state.allocations.get_mut(id).ok_or(GpuMemoryError::StaleAllocation)?;
            if !record.identity.access.permits(ResourceAccess::WriteOnly) {
                return Err(GpuMemoryError::AccessDenied);
            }
            record.pending_gpu_write_serials.try_reserve(1)
                .map_err(|_| GpuMemoryError::MetadataAllocationFailure)?;
        }

        // Flush first, but retain dirty-range metadata until every validation,
        // pin and submission-tracker operation has succeeded.
        for id in &resource_ids {
            let record = state.allocations.get(id).ok_or(GpuMemoryError::StaleAllocation)?;
            for range in &record.dirty_cpu_ranges {
                self.backend.flush_cpu_writes(&record.backing, range.offset, range.size)
                    .map_err(GpuMemoryError::Backend)?;
            }
        }

        let pin_status = self.resource_registry.pin_many(&resource_ids, PIN_KIND_IN_FLIGHT);
        if pin_status != crate::resource_registry::STATUS_OK {
            return Err(GpuMemoryError::ResourceRegistry(pin_status));
        }
        let tracker_status = self.submission_tracker.prepare(submission.serial);
        if tracker_status != crate::submission_tracker::STATUS_OK {
            let _ = self.resource_registry.unpin_many(&resource_ids, PIN_KIND_IN_FLIGHT);
            return Err(GpuMemoryError::SubmissionTracker(tracker_status));
        }

        for id in &resource_ids {
            let record = state.allocations.get_mut(id).ok_or(GpuMemoryError::StaleAllocation)?;
            record.pending_gpu_access_serials.insert(submission.serial);
            record.dirty_cpu_ranges.clear();
        }
        for id in &writes {
            let record = state.allocations.get_mut(id).ok_or(GpuMemoryError::StaleAllocation)?;
            record.pending_gpu_write_serials.insert(submission.serial);
        }
        state.submissions.insert(submission.serial, SubmissionRecord {
            resource_ids,
            gpu_write_resource_ids: writes,
            committed: false,
        });
        Ok(())
    }

    /// Publish GPU-write serials only after the Vulkan queue accepts the work.
    pub fn commit_submission(&self, serial: u64) -> Result<(), GpuMemoryError<B::Error>> {
        let mut state = self.lock();
        {
            let state_ref = &mut *state;
            let (allocations, submissions) = (&mut state_ref.allocations, &mut state_ref.submissions);
            let record = submissions.get(&serial).ok_or(GpuMemoryError::SubmissionNotFound)?;
            if record.committed {
                return Err(GpuMemoryError::SubmissionAlreadyCommitted);
            }
            let tracker_status = self.submission_tracker.commit(serial);
            if tracker_status != crate::submission_tracker::STATUS_OK {
                return Err(GpuMemoryError::SubmissionTracker(tracker_status));
            }
            for id in &record.resource_ids {
                if let Some(allocation) = allocations.get_mut(id) {
                    let _ = self.vram.touch(allocation.accounting_id, serial);
                }
            }
            for id in &record.gpu_write_resource_ids {
                if let Some(allocation) = allocations.get_mut(id) {
                    allocation.pending_gpu_write_serials.remove(&serial);
                    allocation.last_gpu_write_serial = allocation.last_gpu_write_serial.max(serial);
                }
            }
            if let Some(record) = submissions.get_mut(&serial) {
                record.committed = true;
            }
        }
        Ok(())
    }

    /// Cancel a prepared (not submitted) workload and release its resource pins.
    pub fn cancel_submission(&self, serial: u64) -> Result<u64, GpuMemoryError<B::Error>> {
        self.cancel_submission_with(serial, |tracker, serial| tracker.cancel(serial))
    }

    /// Keep the resource pin and serial ledgers transactional. Rust tracker
    /// cancellation can fail while reserving an out-of-order completion gap;
    /// therefore unpin first, then restore the allocation-free registry pins
    /// if the tracker refuses the cancellation. This also makes retry safe.
    fn cancel_submission_with(
        &self,
        serial: u64,
        cancel_tracker: impl FnOnce(&SubmissionTracker, u64) -> Result<u64, i32>,
    ) -> Result<u64, GpuMemoryError<B::Error>> {
        let mut state = self.lock();
        {
            let record = state.submissions.get(&serial)
                .ok_or(GpuMemoryError::SubmissionNotFound)?;
            if record.committed {
                return Err(GpuMemoryError::SubmissionAlreadyCommitted);
            }

            let unpin = self.resource_registry.unpin_many(
                &record.resource_ids, PIN_KIND_IN_FLIGHT,
            );
            if unpin != crate::resource_registry::STATUS_OK {
                return Err(GpuMemoryError::ResourceRegistry(unpin));
            }
        }

        let watermark = match cancel_tracker(&self.submission_tracker, serial) {
            Ok(watermark) => watermark,
            Err(status) => {
                // pin_many is allocation-free and validates the full batch
                // before changing any count, so this restores the exact state
                // when cancellation fails (including metadata-allocation OOM).
                let record = state.submissions.get(&serial)
                    .ok_or(GpuMemoryError::SubmissionNotFound)?;
                let rollback = self.resource_registry.pin_many(
                    &record.resource_ids, PIN_KIND_IN_FLIGHT,
                );
                if rollback != crate::resource_registry::STATUS_OK {
                    return Err(GpuMemoryError::ResourceRegistry(rollback));
                }
                return Err(GpuMemoryError::SubmissionTracker(status));
            }
        };

        {
            let state_ref = &mut *state;
            let (allocations, submissions) =
                (&mut state_ref.allocations, &mut state_ref.submissions);
            let record = submissions.get(&serial)
                .ok_or(GpuMemoryError::SubmissionNotFound)?;
            for id in &record.resource_ids {
                if let Some(allocation) = allocations.get_mut(id) {
                    allocation.pending_gpu_access_serials.remove(&serial);
                }
            }
            for id in &record.gpu_write_resource_ids {
                if let Some(allocation) = allocations.get_mut(id) {
                    allocation.pending_gpu_write_serials.remove(&serial);
                }
            }
            submissions.remove(&serial);
        }
        self.retire_completed_submissions(&mut state, watermark)?;
        Ok(watermark)
    }

    /// A completed fence releases pins only when all earlier submissions are
    /// complete, avoiding early destruction after out-of-order fence signals.
    pub fn complete_submission(&self, serial: u64) -> Result<u64, GpuMemoryError<B::Error>> {
        let mut state = self.lock();
        let watermark = self.submission_tracker.complete(serial).map_err(GpuMemoryError::SubmissionTracker)?;
        self.retire_completed_submissions(&mut state, watermark)?;
        Ok(watermark)
    }

    /// Retire every committed allocation reference after the caller has
    /// successfully waited for vkDeviceWaitIdle. Prepared submissions are
    /// rejected because they may still be racing the host-side submit path.
    pub fn complete_all_after_device_idle(
        &self,
    ) -> Result<u64, GpuMemoryError<B::Error>> {
        let mut state = self.lock();
        let watermark = self.submission_tracker
            .complete_all_after_device_idle()
            .map_err(GpuMemoryError::SubmissionTracker)?;
        self.retire_completed_submissions(&mut state, watermark)?;
        Ok(watermark)
    }

    /// Destroy all native backings during device teardown after the owner has
    /// successfully waited for vkDeviceWaitIdle. This must run before
    /// vkDestroyDevice; it is intentionally separate from ordinary release,
    /// which still checks mapping and submission pins.
    pub fn abandon_backings_for_device_teardown(&mut self) {
        let state = self.state.get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let allocations = core::mem::take(&mut state.allocations);
        for (_, allocation) in allocations {
            self.backend.release(allocation.backing);
        }
        state.submissions.clear();
    }

    /// Forget native backing wrappers when VkDevice is already lost and Vulkan
    /// dispatch calls are no longer safe. vkDestroyDevice performs final native
    /// reclamation; this intentionally leaks only the short-lived Ash wrappers.
    pub fn forget_backings_after_device_loss(&mut self) {
        let state = self.state.get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let allocations = core::mem::take(&mut state.allocations);
        for (_, allocation) in allocations {
            core::mem::forget(allocation.backing);
        }
        state.submissions.clear();
    }

    fn retire_completed_submissions(
        &self,
        state: &mut ManagerState<B::Backing>,
        watermark: u64,
    ) -> Result<(), GpuMemoryError<B::Error>> {
        // Retire one eligible entry at a time so fence completion never needs
        // temporary serial or resource-ID vectors.
        loop {
            let Some(serial) = state.submissions.iter().find_map(|(&serial, record)| {
                (record.committed && serial <= watermark).then_some(serial)
            }) else {
                break;
            };
            {
                let state_ref = &mut *state;
            let (allocations, submissions) = (&mut state_ref.allocations, &mut state_ref.submissions);
                let record = submissions.get(&serial)
                    .ok_or(GpuMemoryError::SubmissionNotFound)?;
                let status = self.resource_registry.unpin_many(
                    &record.resource_ids, PIN_KIND_IN_FLIGHT,
                );
                if status != crate::resource_registry::STATUS_OK {
                    return Err(GpuMemoryError::ResourceRegistry(status));
                }
                for id in &record.resource_ids {
                    if let Some(allocation) = allocations.get_mut(id) {
                        allocation.pending_gpu_access_serials.remove(&serial);
                    }
                }
                submissions.remove(&serial);
            }
        }
        Ok(())
    }

    /// Release VA mappings, registry identity, accounting and backing storage.
    /// It is rejected while any prepared or submitted workload references the ID.
    pub fn release(&self, identity: GpuAllocationIdentity) -> Result<(), GpuMemoryError<B::Error>> {
        let mut state = self.lock();
        let record = state.allocations.get(&identity.resource_id).ok_or(GpuMemoryError::StaleAllocation)?;
        if record.identity != identity { return Err(GpuMemoryError::StaleAllocation); }
        if state.submissions.values().any(|s| s.resource_ids.contains(&identity.resource_id)) {
            return Err(GpuMemoryError::AllocationInUse);
        }
        let memory_handle = record.memory_handle;
        let page_count = record.page_count;
        let accounting_id = record.accounting_id;
        self.address_space.unmap_buffer(identity.gpu_virtual_address).map_err(GpuMemoryError::AddressSpace)?;
        let status = self.resource_registry.unpin_many(&[identity.resource_id], PIN_KIND_GPU_MAPPING);
        if status != crate::resource_registry::STATUS_OK { return Err(GpuMemoryError::ResourceRegistry(status)); }
        self.address_space.free_space(identity.gpu_virtual_address, page_count, self.page_size)
            .map_err(GpuMemoryError::AddressSpace)?;
        self.address_space.unregister_memory(memory_handle).map_err(GpuMemoryError::AddressSpace)?;
        let status = self.resource_registry.release(identity.resource_id);
        if status != crate::resource_registry::STATUS_OK { return Err(GpuMemoryError::ResourceRegistry(status)); }
        let removed = state.allocations.remove(&identity.resource_id).ok_or(GpuMemoryError::StaleAllocation)?;
        let _ = self.vram.forget(accounting_id);
        self.backend.release(removed.backing);
        Ok(())
    }

    /// Charge an externally-owned Vulkan allocation (for example a VkImage)
    /// against the same aggregate GPU budget as NvMap/VkBuffer allocations.
    /// The returned accounting ID is intentionally pinned: the owner must not
    /// release it until the Vulkan object and all in-flight uses are retired.
    pub fn charge_external_backing(
        &self,
        bytes: u64,
    ) -> Result<u64, GpuMemoryError<B::Error>> {
        if bytes == 0 {
            return Err(GpuMemoryError::InvalidAllocation);
        }
        let accounting_id = self.vram.allocate_id();
        if accounting_id == 0 {
            return Err(GpuMemoryError::AccountingIdExhausted);
        }
        let status = self.vram.track(accounting_id, bytes, 0, true);
        if status != crate::memory::STATUS_OK {
            return Err(GpuMemoryError::VramAccounting(status));
        }
        Ok(accounting_id)
    }

    /// Create an owned charge for a Vulkan object whose lifetime may extend
    /// beyond this manager borrow (for example a cached texture image). The
    /// charge retains the accounting ledger and returns the budget when dropped.
    pub(crate) fn charge_external_backing_lease(
        &self,
        bytes: u64,
    ) -> Result<VramChargeLease, GpuMemoryError<B::Error>> {
        let accounting_id = self.charge_external_backing(bytes)?;
        VramChargeLease::new(Arc::clone(&self.vram), accounting_id)
            .ok_or(GpuMemoryError::AccountingIdExhausted)
    }

    /// Release the budget charge after the external Vulkan allocation is
    /// destroyed and no queue submission can still reference it.
    pub fn release_external_backing(
        &self,
        accounting_id: u64,
    ) -> Result<(), GpuMemoryError<B::Error>> {
        if accounting_id == 0 {
            return Err(GpuMemoryError::InvalidAllocation);
        }
        let status = self.vram.forget(accounting_id);
        if status != crate::memory::STATUS_OK {
            return Err(GpuMemoryError::VramAccounting(status));
        }
        Ok(())
    }

    /// Update the aggregate GPU share from Android memory pressure. Keep the
    /// shared-block reserve inside that total and reduce only future live
    /// allocation admission. Existing resources and submission pins survive.
    pub fn set_budget_limit(&self, total_budget_bytes: u64) -> GpuMemoryStats {
        let live_budget_bytes = total_budget_bytes.saturating_sub(self.pool_reserve_bytes);
        self.vram.set_budget_limit(live_budget_bytes);
        self.total_budget_bytes.store(total_budget_bytes, Ordering::Release);
        self.stats()
    }

    pub fn total_budget_bytes(&self) -> u64 {
        self.total_budget_bytes.load(Ordering::Acquire)
    }

    pub fn pool_reserve_bytes(&self) -> u64 {
        self.pool_reserve_bytes
    }

    pub fn backing_pool_stats(&self) -> Option<GpuBackingPoolStats> {
        self.backend.backing_pool_stats()
    }

    pub fn stats(&self) -> GpuMemoryStats {
        let state = self.lock();
        let vram = self.vram.stats();
        let tracker = self.submission_tracker.stats();
        GpuMemoryStats {
            allocation_count: state.allocations.len(),
            prepared_submission_count: state.submissions.values().filter(|s| !s.committed).count(),
            submitted_resource_references: state.submissions.values().map(|s| s.resource_ids.len()).sum(),
            used_bytes: vram.used_bytes,
            budget_bytes: vram.budget_bytes,
            total_budget_bytes: self.total_budget_bytes(),
            pool_reserve_bytes: self.pool_reserve_bytes,
            completed_submission_serial: tracker.completed_serial,
        }
    }

    pub const fn abi_self_check() -> bool {
        core::mem::size_of::<ResourceAccess>() == 1
            && core::mem::size_of::<GpuByteRange>() == 16
            && GPU_MEMORY_RESOURCE_KIND >= crate::resource_registry::MIN_RESOURCE_KIND
            && GPU_MEMORY_RESOURCE_KIND <= crate::resource_registry::MAX_RESOURCE_KIND
    }
}

impl<B: GpuMemoryBackend> Drop for TegraGpuMemoryManager<B> {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Prepared submissions are included as well as queue-accepted submissions:
        // teardown cannot prove whether an external queue submit raced with Drop.
        let allocations = core::mem::take(&mut state.allocations);
        for (resource_id, allocation) in allocations {
            let backing = allocation.backing;
            let referenced = state.submissions.values()
                .any(|submission| submission.resource_ids.contains(&resource_id));
            if referenced {
                // Safety over reclamation: without a live fence collector, freeing
                // this backing could invalidate a command buffer still in flight.
                // Normal shutdown must retire submissions before dropping the manager.
                core::mem::forget(backing);
            } else {
                self.backend.release(backing);
            }
        }
    }
}

fn insert_dirty_range(
    ranges: &mut Vec<GpuByteRange>,
    mut incoming: GpuByteRange,
) -> Result<(), ()> {
    let Some(mut end) = incoming.end() else { return Ok(()); };
    // Reserve the one possible new interval before changing the current set.
    ranges.try_reserve(1).map_err(|_| ())?;
    let mut index = 0;
    while index < ranges.len() {
        let existing = ranges[index];
        let Some(existing_end) = existing.end() else {
            ranges.remove(index);
            continue;
        };
        if existing_end < incoming.offset || end < existing.offset {
            index += 1;
            continue;
        }
        incoming.offset = incoming.offset.min(existing.offset);
        end = end.max(existing_end);
        ranges.remove(index);
    }
    incoming.size = end.checked_sub(incoming.offset).ok_or(())?;
    ranges.push(incoming);
    ranges.sort_unstable_by_key(|range| range.offset);
    Ok(())
}

fn subtract_dirty_range(
    ranges: &mut Vec<GpuByteRange>,
    cut: GpuByteRange,
) -> Result<(), ()> {
    let Some(cut_end) = cut.end() else { return Ok(()); };
    // A subtraction can split one interval into two. Reserve before draining
    // so OOM leaves the original dirty/invalid coverage unchanged.
    ranges.try_reserve(1).map_err(|_| ())?;
    let old_len = ranges.len();
    let mut rebuilt = Vec::new();
    rebuilt.try_reserve_exact(old_len.saturating_add(1)).map_err(|_| ())?;
    for existing in ranges.drain(..) {
        let Some(existing_end) = existing.end() else { continue; };
        if cut_end <= existing.offset || existing_end <= cut.offset {
            rebuilt.push(existing);
        } else {
            if existing.offset < cut.offset {
                rebuilt.push(GpuByteRange { offset: existing.offset, size: cut.offset - existing.offset });
            }
            if cut_end < existing_end {
                rebuilt.push(GpuByteRange { offset: cut_end, size: existing_end - cut_end });
            }
        }
    }
    *ranges = rebuilt;
    Ok(())
}

pub const fn abi_self_check() -> bool {
    core::mem::size_of::<ResourceAccess>() == 1 && core::mem::size_of::<GpuByteRange>() == 16
        && GPU_MEMORY_RESOURCE_KIND >= crate::resource_registry::MIN_RESOURCE_KIND
        && GPU_MEMORY_RESOURCE_KIND <= crate::resource_registry::MAX_RESOURCE_KIND
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum TestError { OutOfMemory, InvalidRange, MissingAllocation, InjectedWriteFailure }
    #[derive(Clone, Copy, Debug)]
    struct TestBacking { id: u64, allocation_size: u64 }
    #[derive(Default)]
    struct TestState {
        next_id: u64,
        allocations: BTreeMap<u64, Vec<u8>>,
        flushes: Vec<(u64, u64, u64)>,
        invalidates: Vec<(u64, u64, u64)>,
        fail_allocation_count: usize,
    }
    #[derive(Clone)]
    struct TestBackend {
        state: Arc<Mutex<TestState>>,
        allocation_granularity: u64,
        native_info_available: bool,
        fail_cpu_write_after_prefix: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Default for TestBackend {
        fn default() -> Self {
            Self {
                state: Arc::new(Mutex::new(TestState::default())),
                allocation_granularity: 0,
                native_info_available: true,
                fail_cpu_write_after_prefix: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }
        }
    }
    impl TestBackend {
        fn with_allocation_granularity(allocation_granularity: u64) -> Self {
            Self {
                state: Arc::new(Mutex::new(TestState::default())),
                allocation_granularity,
                native_info_available: true,
                fail_cpu_write_after_prefix: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }
        }
        fn gpu_write_first(&self, bytes: &[u8]) {
            let mut state = self.state.lock().unwrap();
            let (_, storage) = state.allocations.iter_mut().next().unwrap();
            storage[..bytes.len()].copy_from_slice(bytes);
        }

    fn fail_next_allocation(&self) {
        let mut state = self.state.lock().unwrap();
        state.fail_allocation_count = state.fail_allocation_count.saturating_add(1);
    }

        fn flush_count(&self) -> usize { self.state.lock().unwrap().flushes.len() }
        fn invalidate_count(&self) -> usize { self.state.lock().unwrap().invalidates.len() }
        fn allocation_count(&self) -> usize { self.state.lock().unwrap().allocations.len() }
    }
    fn range(backing: &TestBacking, offset: u64, size: u64, state: &TestState) -> Result<std::ops::Range<usize>, TestError> {
        let end = offset.checked_add(size).ok_or(TestError::InvalidRange)?;
        let data = state.allocations.get(&backing.id).ok_or(TestError::MissingAllocation)?;
        if end > data.len() as u64 { return Err(TestError::InvalidRange); }
        Ok(usize::try_from(offset).map_err(|_| TestError::InvalidRange)?
            ..usize::try_from(end).map_err(|_| TestError::InvalidRange)?)
    }
    impl GpuMemoryBackend for TestBackend {
        type Backing = TestBacking;
        type Error = TestError;
        fn allocate(&self, size: u64, _: u64) -> Result<Self::Backing, Self::Error> {
            let allocation_size = if self.allocation_granularity == 0 {
                size
            } else {
                let granularity = self.allocation_granularity;
                size.checked_add(granularity - 1).ok_or(TestError::OutOfMemory)?
                    / granularity * granularity
            };
            let allocation_size_usize = usize::try_from(allocation_size).map_err(|_| TestError::OutOfMemory)?;
            let mut state = self.state.lock().unwrap();
            if state.fail_allocation_count != 0 {
                state.fail_allocation_count -= 1;
                return Err(TestError::OutOfMemory);
            }
            let id = state.next_id.checked_add(1).ok_or(TestError::OutOfMemory)?;
            state.next_id = id;
            let mut data = Vec::new();
            data.try_reserve_exact(allocation_size_usize).map_err(|_| TestError::OutOfMemory)?;
            data.resize(allocation_size_usize, 0);
            state.allocations.insert(id, data);
            Ok(TestBacking { id, allocation_size })
        }
        fn backing_allocation_size(&self, backing: &Self::Backing, _: u64) -> u64 {
            backing.allocation_size
        }
        fn native_resource_info(&self, backing: &Self::Backing) -> Option<(u64, u64)> {
            self.native_info_available.then_some((backing.id, backing.allocation_size))
        }
        fn release(&self, backing: Self::Backing) { self.state.lock().unwrap().allocations.remove(&backing.id); }
        fn cpu_write(&self, backing: &Self::Backing, offset: u64, bytes: &[u8]) -> Result<(), Self::Error> {
            let mut state = self.state.lock().unwrap();
            let r = range(backing, offset, bytes.len() as u64, &state)?;
            let storage = state.allocations.get_mut(&backing.id)
                .ok_or(TestError::MissingAllocation)?;
            if self.fail_cpu_write_after_prefix.load(std::sync::atomic::Ordering::Acquire) {
                if !bytes.is_empty() {
                    storage[r.start] = bytes[0];
                }
                return Err(TestError::InjectedWriteFailure);
            }
            storage[r].copy_from_slice(bytes);
            Ok(())
        }
        fn cpu_write_with(
            &self,
            backing: &Self::Backing,
            offset: u64,
            size: u64,
            writer: impl FnOnce(&mut [u8]) -> Result<(), i32>,
        ) -> Result<Result<(), i32>, Self::Error> {
            let mut state = self.state.lock().unwrap();
            let range = range(backing, offset, size, &state)?;
            let storage = state.allocations.get_mut(&backing.id)
                .ok_or(TestError::MissingAllocation)?;
            Ok(writer(&mut storage[range]))
        }
        fn cpu_read(&self, backing: &Self::Backing, offset: u64, output: &mut [u8]) -> Result<(), Self::Error> {
            let state = self.state.lock().unwrap();
            let r = range(backing, offset, output.len() as u64, &state)?;
            output.copy_from_slice(&state.allocations.get(&backing.id).ok_or(TestError::MissingAllocation)?[r]);
            Ok(())
        }
        fn flush_cpu_writes(&self, backing: &Self::Backing, offset: u64, size: u64) -> Result<(), Self::Error> {
            let mut state = self.state.lock().unwrap();
            let _ = range(backing, offset, size, &state)?;
            state.flushes.push((backing.id, offset, size));
            Ok(())
        }
        fn invalidate_cpu_reads(&self, backing: &Self::Backing, offset: u64, size: u64) -> Result<(), Self::Error> {
            let mut state = self.state.lock().unwrap();
            let _ = range(backing, offset, size, &state)?;
            state.invalidates.push((backing.id, offset, size));
            Ok(())
        }
    }
    fn manager(backend: TestBackend) -> TegraGpuMemoryManager<TestBackend> {
        let space = TegraGpuAddressSpace::new();
        space.add_va_region(0x4000_0000, 0x1000, 64).unwrap();
        TegraGpuMemoryManager::new(backend, space, 0x1000, 16 * 1024 * 1024).unwrap()
    }
    fn submission(serial: u64, ids: Vec<u64>) -> PreparedGpuSubmission {
        PreparedGpuSubmission {
            serial, frame_sequence: serial,
            kind: crate::parallel_runtime_contracts::GpuWorkKind::Dispatch,
            command_count: 1, resource_ids: ids,
        }
    }


    #[test]
    fn external_vulkan_image_backing_shares_gpu_budget_and_releases_after_owner_drop() {
        let manager = manager(TestBackend::default());
        let charge = manager.charge_external_backing(0x2000)
            .expect("external image backing charge");
        assert_eq!(manager.stats().used_bytes, 0x2000);
        assert_eq!(manager.stats().allocation_count, 0);
        assert_eq!(
            manager.charge_external_backing(16 * 1024 * 1024),
            Err(GpuMemoryError::VramAccounting(
                crate::memory::STATUS_HARD_CAP_EXCEEDED,
            )),
        );
        manager.release_external_backing(charge)
            .expect("external image backing release");
        assert_eq!(manager.stats().used_bytes, 0);
        assert_eq!(
            manager.release_external_backing(charge),
            Err(GpuMemoryError::VramAccounting(crate::memory::STATUS_NOT_FOUND)),
        );
    }

    #[test]
    fn vram_budget_charges_padded_backend_allocation_and_rolls_back_over_budget() {
        let backend = TestBackend::with_allocation_granularity(0x1000);
        let space = TegraGpuAddressSpace::new();
        space.add_va_region(0x4000_0000, 0x1000, 64).unwrap();
        let manager = TegraGpuMemoryManager::new(backend.clone(), space, 0x1000, 0x2800).unwrap();

        let first = manager.allocate(0x1001, 0x1000, ResourceAccess::ReadWrite).unwrap();
        assert_eq!(first.byte_len, 0x1001);
        assert_eq!(manager.stats().used_bytes, 0x2000);
        assert_eq!(backend.allocation_count(), 1);

        // The logical size fits the remaining budget, but Vulkan's rounded
        // 4 KiB backing block does not. It must fail and release all partial state.
        assert_eq!(
            manager.allocate(0x801, 0x1000, ResourceAccess::ReadWrite),
            Err(GpuMemoryError::VramAccounting(crate::memory::STATUS_HARD_CAP_EXCEEDED))
        );
        assert_eq!(manager.stats().allocation_count, 1);
        assert_eq!(manager.stats().used_bytes, 0x2000);
        assert_eq!(backend.allocation_count(), 1);

        manager.release(first).unwrap();
        assert_eq!(manager.stats().used_bytes, 0);
        assert_eq!(backend.allocation_count(), 0);
    }

    #[test]
    fn budget_pressure_blocks_new_gpu_backings_but_preserves_live_resource_until_release() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());
        let existing = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();

        let reduced = manager.set_budget_limit(0);
        assert_eq!(reduced.budget_bytes, 0);
        assert_eq!(reduced.used_bytes, 0x1000);
        assert_eq!(
            manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite),
            Err(GpuMemoryError::VramAccounting(crate::memory::STATUS_HARD_CAP_EXCEEDED)),
        );
        assert_eq!(backend.allocation_count(), 1);
        assert_eq!(manager.stats().allocation_count, 1);

        manager.set_budget_limit(0x2000);
        let replacement = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.release(existing).unwrap();
        manager.release(replacement).unwrap();
        assert_eq!(backend.allocation_count(), 0);
    }

    #[test]
    fn aggregate_budget_updates_keep_pool_reserve_inside_the_gpu_share() {
        let backend = TestBackend::default();
        let address_space = TegraGpuAddressSpace::new();
        address_space.add_va_region(0x4000_0000, 4096, 64).unwrap();
        let manager = TegraGpuMemoryManager::new_with_pool_reserve(
            backend.clone(),
            address_space,
            4096,
            100 * 1024,
            20 * 1024,
        ).unwrap();

        let initial = manager.stats();
        assert_eq!(initial.total_budget_bytes, 100 * 1024);
        assert_eq!(initial.pool_reserve_bytes, 20 * 1024);
        assert_eq!(initial.budget_bytes, 80 * 1024);

        let reduced = manager.set_budget_limit(60 * 1024);
        assert_eq!(reduced.total_budget_bytes, 60 * 1024);
        assert_eq!(reduced.pool_reserve_bytes, 20 * 1024);
        assert_eq!(reduced.budget_bytes, 40 * 1024);

        let live = manager.allocate(40 * 1024, 4096, ResourceAccess::ReadWrite).unwrap();
        let denied = manager.allocate(1, 4096, ResourceAccess::ReadWrite);
        assert_eq!(
            denied,
            Err(GpuMemoryError::VramAccounting(crate::memory::STATUS_HARD_CAP_EXCEEDED)),
        );
        assert_eq!(manager.stats().used_bytes, 40 * 1024);

        let suspended = manager.set_budget_limit(16 * 1024);
        assert_eq!(suspended.total_budget_bytes, 16 * 1024);
        assert_eq!(suspended.budget_bytes, 0);
        assert_eq!(suspended.used_bytes, 40 * 1024);
        assert_eq!(
            manager.allocate(1, 4096, ResourceAccess::ReadWrite),
            Err(GpuMemoryError::VramAccounting(crate::memory::STATUS_HARD_CAP_EXCEEDED)),
        );

        manager.release(live).unwrap();
        assert_eq!(manager.stats().used_bytes, 0);
    }

    #[test]
    fn cancel_submission_restores_resource_pins_when_tracker_cancel_fails() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());
        let identity = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.prepare_submission(&submission(1, vec![identity.resource_id]), &[]).unwrap();

        // Simulate the tracker's fallible out-of-order completion-ledger reserve
        // failing after the registry has atomically released the in-flight pin.
        assert_eq!(
            manager.cancel_submission_with(1, |_tracker, _serial| {
                Err(crate::submission_tracker::STATUS_ALLOCATION_FAILURE)
            }),
            Err(GpuMemoryError::SubmissionTracker(
                crate::submission_tracker::STATUS_ALLOCATION_FAILURE
            ))
        );

        // A retry must still own exactly one in-flight pin; otherwise this
        // second cancellation fails with PIN_NOT_HELD or double-unpins.
        manager.cancel_submission(1).unwrap();
        manager.release(identity).unwrap();
        assert_eq!(manager.stats().allocation_count, 0);
        assert_eq!(backend.allocation_count(), 0);
    }

    #[test]
    fn direct_source_write_is_dirty_tracked_even_when_source_fails() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());
        let identity = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadOnly).unwrap();

        let write = manager.write_cpu_with(identity, 0, 4, |destination| {
            destination.copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
            Err(-71)
        }).unwrap();
        assert_eq!(write, Err(-71));
        assert_eq!(backend.flush_count(), 0);

        // A failed source callback may have changed only a prefix. The manager
        // must poison the whole destination and reject it as a GPU input.
        assert_eq!(
            manager.prepare_submission(&submission(1, vec![identity.resource_id]), &[]),
            Err(GpuMemoryError::IncompleteUpload)
        );
        assert_eq!(backend.flush_count(), 0);

        // A later successful complete write repairs the poisoned range.
        manager.write_cpu(identity, 0, &[0xAA, 0xBB, 0xCC, 0xDD]).unwrap();
        manager.prepare_submission(&submission(1, vec![identity.resource_id]), &[]).unwrap();
        assert_eq!(backend.flush_count(), 1);
        manager.cancel_submission(1).unwrap();

        let bytes = manager.read_cpu(identity, 0, 4).unwrap();
        assert_eq!(bytes, [0xAA, 0xBB, 0xCC, 0xDD]);
        manager.release(identity).unwrap();
        assert_eq!(backend.allocation_count(), 0);
    }

    #[test]
    fn backend_partial_cpu_write_failure_poison_blocks_gpu_submission_until_repaired() {
        let backend = TestBackend::default();
        backend.fail_cpu_write_after_prefix.store(true, std::sync::atomic::Ordering::Release);
        let manager = manager(backend.clone());
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadOnly).unwrap();

        assert_eq!(
            manager.write_cpu(allocation, 0, &[0x11, 0x22, 0x33, 0x44]),
            Err(GpuMemoryError::Backend(TestError::InjectedWriteFailure))
        );
        assert_eq!(
            manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[]),
            Err(GpuMemoryError::IncompleteUpload)
        );
        assert_eq!(backend.flush_count(), 0);

        backend.fail_cpu_write_after_prefix.store(false, std::sync::atomic::Ordering::Release);
        manager.write_cpu(allocation, 0, &[0xAA, 0xBB, 0xCC, 0xDD]).unwrap();
        manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[]).unwrap();
        assert_eq!(backend.flush_count(), 1);
        manager.cancel_submission(1).unwrap();
        manager.release(allocation).unwrap();
    }

    #[test]
    fn direct_source_write_success_is_flushed_before_gpu_submission() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());
        let identity = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadOnly).unwrap();

        let write = manager.write_cpu_with(identity, 0, 4, |destination| {
            destination.copy_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd]);
            Ok(())
        }).unwrap();
        assert_eq!(write, Ok(()));
        assert_eq!(backend.flush_count(), 0);

        manager.prepare_submission(&submission(2, vec![identity.resource_id]), &[]).unwrap();
        assert_eq!(backend.flush_count(), 1);
        manager.cancel_submission(2).unwrap();

        let bytes = manager.read_cpu(identity, 0, 4).unwrap();
        assert_eq!(bytes, [0xaa, 0xbb, 0xcc, 0xdd]);
        manager.release(identity).unwrap();
        assert_eq!(backend.allocation_count(), 0);
    }

    #[test]
    fn backing_mapping_generation_and_budget_live_until_release() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());
        let allocation = manager.allocate(0x1800, 0x1000, ResourceAccess::ReadWrite).unwrap();
        assert_eq!(manager.stats().allocation_count, 1);
        assert_eq!(manager.stats().used_bytes, 0x1800);
        assert_eq!(backend.allocation_count(), 1);
        let resolved = manager.resolve_gpu_address(allocation.gpu_virtual_address + 0x100, 0x200, ResourceAccess::ReadWrite).unwrap();
        assert_eq!(resolved.allocation, allocation);
        assert_eq!(resolved.allocation_offset, 0x100);
        manager.release(allocation).unwrap();
        assert_eq!(manager.stats().allocation_count, 0);
        assert_eq!(manager.stats().used_bytes, 0);
        assert_eq!(backend.allocation_count(), 0);
    }

    #[test]
    fn native_backing_is_required_and_full_gpu_range_is_validated() {
        let mut backend = TestBackend::default();
        backend.native_info_available = false;
        let manager = manager(backend);
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        assert_eq!(
            manager.require_native_resource_info(allocation),
            Err(GpuMemoryError::MissingNativeBacking)
        );
        assert_eq!(
            manager.resolve_native_gpu_address(
                allocation.gpu_virtual_address, 16, ResourceAccess::ReadWrite,
            ),
            Err(GpuMemoryError::MissingNativeBacking)
        );
        assert!(matches!(
            manager.resolve_gpu_address(
                allocation.gpu_virtual_address + 0xFF0, 0x20, ResourceAccess::ReadWrite,
            ),
            Err(GpuMemoryError::AddressSpace(GpuAddressSpaceError::InvalidResolveRange))
                | Err(GpuMemoryError::AddressSpace(GpuAddressSpaceError::GpuMappingNotFoundForAddress))
        ));
        manager.release(allocation).unwrap();
    }

    #[test]
    fn prepared_gpu_writes_block_cpu_reads_and_writes_before_queue_commit() {
        let manager = manager(TestBackend::default());
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[allocation.resource_id]).unwrap();
        assert_eq!(
            manager.write_cpu(allocation, 0, &[1, 2, 3, 4]),
            Err(GpuMemoryError::PendingGpuAccess)
        );
        assert_eq!(
            manager.read_cpu(allocation, 0, 4),
            Err(GpuMemoryError::PendingGpuWrite)
        );
        manager.cancel_submission(1).unwrap();
        manager.write_cpu(allocation, 0, &[1, 2, 3, 4]).unwrap();
        manager.release(allocation).unwrap();
    }

    #[test]
    fn prepared_gpu_reads_block_cpu_overwrites_until_cancel_or_fence_completion() {
        let manager = manager(TestBackend::default());
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[]).unwrap();
        assert_eq!(
            manager.write_cpu(allocation, 0, &[9, 8, 7, 6]),
            Err(GpuMemoryError::PendingGpuAccess)
        );
        manager.cancel_submission(1).unwrap();
        manager.write_cpu(allocation, 0, &[9, 8, 7, 6]).unwrap();

        manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[]).unwrap();
        manager.commit_submission(1).unwrap();
        assert_eq!(
            manager.write_cpu(allocation, 0, &[5, 4, 3, 2]),
            Err(GpuMemoryError::PendingGpuAccess)
        );
        manager.complete_submission(1).unwrap();
        manager.write_cpu(allocation, 0, &[5, 4, 3, 2]).unwrap();
        manager.release(allocation).unwrap();
    }

    #[test]
    fn release_is_blocked_until_prepared_or_submitted_gpu_use_retires() {
        let manager = manager(TestBackend::default());
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[]).unwrap();
        assert_eq!(manager.release(allocation), Err(GpuMemoryError::AllocationInUse));
        manager.commit_submission(1).unwrap();
        assert_eq!(manager.release(allocation), Err(GpuMemoryError::AllocationInUse));
        manager.complete_submission(1).unwrap();
        manager.release(allocation).unwrap();
    }

    #[test]
    fn cpu_readback_flushes_overlapping_host_writes_before_invalidation() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.write_cpu(allocation, 0x100, &[0x21, 0x43, 0x65, 0x87]).unwrap();
        assert_eq!(backend.flush_count(), 0);

        let bytes = manager.read_cpu(allocation, 0x100, 4).unwrap();
        assert_eq!(bytes, [0x21, 0x43, 0x65, 0x87]);
        assert_eq!(backend.flush_count(), 1);
        assert_eq!(backend.invalidate_count(), 1);
        manager.release(allocation).unwrap();
    }

    #[test]
    fn flushes_cpu_writes_before_submit_and_invalidates_gpu_writes_before_read() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.write_cpu(allocation, 0x20, &[1, 2, 3, 4]).unwrap();
        assert_eq!(backend.flush_count(), 0);
        manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[allocation.resource_id]).unwrap();
        assert_eq!(backend.flush_count(), 1);
        manager.commit_submission(1).unwrap();
        assert_eq!(manager.read_cpu(allocation, 0, 4), Err(GpuMemoryError::PendingGpuWrite));
        backend.gpu_write_first(&[9, 8, 7, 6]);
        manager.complete_submission(1).unwrap();
        assert_eq!(manager.read_cpu(allocation, 0, 4).unwrap(), vec![9, 8, 7, 6]);
        assert_eq!(backend.invalidate_count(), 1);
        manager.release(allocation).unwrap();
    }

    #[test]
    fn stale_identity_cannot_access_reused_gpu_va_or_resource_slot() {
        let manager = manager(TestBackend::default());
        let old = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.release(old).unwrap();
        let new = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        assert_eq!(old.gpu_virtual_address, new.gpu_virtual_address);
        assert_ne!(old.resource_id, new.resource_id);
        assert_ne!(old.generation, new.generation);
        assert_eq!(manager.write_cpu(old, 0, &[1]), Err(GpuMemoryError::StaleAllocation));
        manager.release(new).unwrap();
    }

    #[test]
    fn partial_flush_preserves_unflushed_dirty_subranges_for_submit() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.write_cpu(allocation, 0x100, &[0; 0x40]).unwrap();
        manager.flush_cpu_writes(allocation, 0x110, 0x10).unwrap();
        manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[]).unwrap();
        assert_eq!(backend.flush_count(), 3);
        manager.cancel_submission(1).unwrap();
        manager.release(allocation).unwrap();
    }

    #[test]
    fn rejects_gpu_write_ids_not_present_in_the_submission() {
        let manager = manager(TestBackend::default());
        let first = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        let second = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        assert_eq!(
            manager.prepare_submission(&submission(1, vec![first.resource_id]), &[second.resource_id]),
            Err(GpuMemoryError::InvalidGpuWriteSet)
        );
        manager.release(first).unwrap();
        manager.release(second).unwrap();
    }

    #[test]
    fn rejects_gpu_write_to_read_only_allocation_before_taking_submission_pins() {
        let manager = manager(TestBackend::default());
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadOnly).unwrap();
        assert_eq!(
            manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[allocation.resource_id]),
            Err(GpuMemoryError::AccessDenied)
        );
        manager.release(allocation).unwrap();
    }

    #[test]
    fn out_of_order_fences_retain_pins_until_contiguous_watermark_advances() {
        let manager = manager(TestBackend::default());
        let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[]).unwrap();
        manager.commit_submission(1).unwrap();
        manager.prepare_submission(&submission(2, vec![allocation.resource_id]), &[]).unwrap();
        manager.commit_submission(2).unwrap();
        assert_eq!(manager.complete_submission(2).unwrap(), 0);
        assert_eq!(manager.release(allocation), Err(GpuMemoryError::AllocationInUse));
        assert_eq!(
            manager.write_cpu(allocation, 0, &[0x55]),
            Err(GpuMemoryError::PendingGpuAccess)
        );
        assert_eq!(manager.complete_submission(1).unwrap(), 2);
        manager.write_cpu(allocation, 0, &[0x66]).unwrap();
        manager.release(allocation).unwrap();
    }
    #[test]
    fn manager_drop_releases_idle_backings() {
        let backend = TestBackend::default();
        {
            let manager = manager(backend.clone());
            let _allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
            assert_eq!(backend.allocation_count(), 1);
        }
        assert_eq!(backend.allocation_count(), 0);
    }

    #[test]
    fn manager_drop_retains_backings_referenced_by_unretired_submissions() {
        let backend = TestBackend::default();
        {
            let manager = manager(backend.clone());
            let allocation = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
            manager.prepare_submission(&submission(1, vec![allocation.resource_id]), &[]).unwrap();
            manager.commit_submission(1).unwrap();
            assert_eq!(backend.allocation_count(), 1);
        }
        // Intentionally retained until process/device teardown: no live fence
        // collector remains to prove that the submitted buffer is no longer used.
        assert_eq!(backend.allocation_count(), 1);
    }



    #[test]
    fn backend_allocation_failure_is_propagated_without_publishing_resources() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());
        backend.fail_next_allocation();

        let failed = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite);
        assert!(matches!(
            failed,
            Err(GpuMemoryError::Backend(TestError::OutOfMemory))
        ));
        assert_eq!(backend.allocation_count(), 0);
        assert_eq!(manager.stats().allocation_count, 0);

        // The failed attempt does not poison the allocator; the next request
        // receives the first VA range and is fully releasable.
        let recovered = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        assert_eq!(recovered.gpu_virtual_address, 0x4000_0000);
        assert_eq!(manager.stats().allocation_count, 1);
        manager.release(recovered).unwrap();
        assert_eq!(backend.allocation_count(), 0);
        assert_eq!(manager.stats().allocation_count, 0);
    }

    #[test]
    fn address_space_exhaustion_releases_unpublished_backend_allocation() {
        let backend = TestBackend::default();
        let address_space = TegraGpuAddressSpace::new();
        address_space.add_va_region(0x4000_0000, 0x1000, 1).unwrap();
        let manager = TegraGpuMemoryManager::new(
            backend.clone(),
            address_space,
            0x1000,
            16 * 1024 * 1024,
        ).unwrap();

        let first = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        let exhausted = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite);
        assert!(matches!(exhausted, Err(GpuMemoryError::AddressSpace(_))));
        assert_eq!(backend.allocation_count(), 1);
        assert_eq!(manager.stats().allocation_count, 1);

        manager.release(first).unwrap();
        assert_eq!(backend.allocation_count(), 0);
        assert_eq!(manager.stats().allocation_count, 0);

        let replacement = manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap();
        assert_eq!(replacement.gpu_virtual_address, 0x4000_0000);
        manager.release(replacement).unwrap();
        assert_eq!(backend.allocation_count(), 0);
    }

    #[test]
    fn invalid_gpu_allocation_sizes_are_rejected_before_backend_allocation() {
        let backend = TestBackend::default();
        let manager = manager(backend.clone());

        assert!(matches!(
            manager.allocate(0, 0x1000, ResourceAccess::ReadWrite),
            Err(GpuMemoryError::InvalidAllocation)
        ));
        assert!(matches!(
            manager.allocate(0x1000, 0, ResourceAccess::ReadWrite),
            Err(GpuMemoryError::InvalidAllocation)
        ));
        assert!(matches!(
            manager.allocate(u64::MAX, 0x1000, ResourceAccess::ReadWrite),
            Err(GpuMemoryError::InvalidAllocation)
        ));
        assert_eq!(backend.allocation_count(), 0);
        assert_eq!(manager.stats().allocation_count, 0);
    }


    #[test]
    fn concurrent_gpu_allocations_and_releases_preserve_live_accounting() {
        use std::sync::Arc;
        use std::thread;

        let backend = TestBackend::default();
        let address_space = TegraGpuAddressSpace::new();
        address_space.add_va_region(0x4000_0000, 0x1000, 512).unwrap();
        let manager = Arc::new(TegraGpuMemoryManager::new(
            backend.clone(), address_space, 0x1000, 16 * 1024 * 1024,
        ).unwrap());
        let mut workers = Vec::new();
        for _ in 0..8 {
            let manager = Arc::clone(&manager);
            workers.push(thread::spawn(move || {
                let mut owned = Vec::new();
                for _ in 0..32 {
                    owned.push(manager.allocate(0x1000, 0x1000, ResourceAccess::ReadWrite).unwrap());
                }
                owned
            }));
        }
        let mut allocations = Vec::new();
        for worker in workers {
            allocations.extend(worker.join().unwrap());
        }
        assert_eq!(allocations.len(), 256);
        assert_eq!(manager.stats().allocation_count, 256);
        assert_eq!(manager.stats().used_bytes, 256 * 0x1000);
        assert_eq!(backend.allocation_count(), 256);

        let mut releasers = Vec::new();
        for chunk in allocations.chunks(32) {
            let manager = Arc::clone(&manager);
            let owned = chunk.to_vec();
            releasers.push(thread::spawn(move || {
                for identity in owned {
                    manager.release(identity).unwrap();
                }
            }));
        }
        for releaser in releasers {
            releaser.join().unwrap();
        }
        assert_eq!(manager.stats().allocation_count, 0);
        assert_eq!(manager.stats().used_bytes, 0);
        assert_eq!(backend.allocation_count(), 0);
    }
}
