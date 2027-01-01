//! Sparse, permission-checked guest virtual memory owned entirely by Rust.
//! Logical mappings reserve guest address space; 4 KiB host backing pages are
//! committed lazily on writes, keeping large guest heaps sparse.
use std::alloc::{alloc, Layout};
use std::collections::HashMap;
use std::ops::{Bound, RangeBounds};
use std::ptr::NonNull;
use std::sync::RwLock;
use crate::fallible_shared::FallibleShared;
use crate::guest_memory_pools::{GuestMemoryPoolError, GuestMemoryPools, PoolReservation};
use crate::horizon_physical_memory::{
    HorizonMemoryPool, PhysicalMemoryError, PhysicalPageLease, PhysicalPageReferenceLease,
    PhysicalReferenceKind, SharedHorizonPhysicalMemory,
};

pub const PAGE_SIZE: usize = 4096;

#[derive(Debug)]
struct GuestBackingPage {
    bytes: Box<[u8; PAGE_SIZE]>,
    _reservation: Option<PoolReservation>,
    _physical: Option<PhysicalPageLease>,
}

impl GuestBackingPage {
    fn new(
        bytes: Box<[u8; PAGE_SIZE]>,
        reservation: Option<PoolReservation>,
        physical: Option<PhysicalPageLease>,
    ) -> Self {
        Self { bytes, _reservation: reservation, _physical: physical }
    }
}

impl std::ops::Deref for GuestBackingPage {
    type Target = [u8; PAGE_SIZE];
    fn deref(&self) -> &Self::Target { &self.bytes }
}

impl std::ops::DerefMut for GuestBackingPage {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.bytes }
}

fn map_physical_error(error: PhysicalMemoryError) -> MemoryError {
    match error {
        PhysicalMemoryError::AllocationFailure => MemoryError::AllocationFailure,
        other => MemoryError::PhysicalMemory(other),
    }
}

fn map_pool_error(error: GuestMemoryPoolError) -> MemoryError {
    match error {
        GuestMemoryPoolError::AllocationFailure => MemoryError::AllocationFailure,
        _ => MemoryError::BackingBudgetExceeded,
    }
}

type GuestBackingSlot = FallibleShared<RwLock<Option<GuestBackingPage>>>;

/// Reference-counted page backing that can be mapped into another guest
/// address space without copying bytes or retaining the source mapping.
/// The object is the kernel-owned lifetime anchor for shared/transfer memory.
#[derive(Clone, Debug)]
pub(crate) struct GuestMemorySharedRegion {
    size: usize,
    pages: Vec<GuestBackingSlot>,
    memory_attributes: Vec<u8>,
}

impl GuestMemorySharedRegion {
    /// Create sparse zero-filled shared backing. Metadata allocation is completed
    /// before the object can be published; physical pages remain uncommitted until
    /// the first write through any alias.
    pub(crate) fn try_zeroed(size: usize) -> Result<Self, MemoryError> {
        if size == 0 || size % PAGE_SIZE != 0 {
            return Err(MemoryError::InvalidInput);
        }
        let page_count = size / PAGE_SIZE;
        let mut pages = Vec::new();
        pages.try_reserve_exact(page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        for _ in 0..page_count {
            let slot = FallibleShared::try_new(RwLock::new(None))
                .map_err(|_| MemoryError::AllocationFailure)?;
            pages.push(slot);
        }
        let mut memory_attributes = Vec::new();
        memory_attributes.try_reserve_exact(page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        memory_attributes.resize(page_count, 0);
        Ok(Self { size, pages, memory_attributes })
    }

    pub(crate) fn try_from_bytes(bytes: &[u8]) -> Result<Self, MemoryError> {
        if bytes.is_empty() || bytes.len() % PAGE_SIZE != 0 {
            return Err(MemoryError::InvalidInput);
        }
        let page_count = bytes.len() / PAGE_SIZE;
        let mut pages = Vec::new();
        pages.try_reserve_exact(page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        for chunk in bytes.chunks_exact(PAGE_SIZE) {
            let mut page = [0u8; PAGE_SIZE];
            page.copy_from_slice(chunk);
            let page = try_copy_page_bytes(&page)?;
            let slot = FallibleShared::try_new(RwLock::new(Some(page)))
                .map_err(|_| MemoryError::AllocationFailure)?;
            pages.push(slot);
        }
        let mut memory_attributes = Vec::new();
        memory_attributes.try_reserve_exact(page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        memory_attributes.resize(page_count, 0);
        Ok(Self { size: bytes.len(), pages, memory_attributes })
    }

    pub(crate) fn size(&self) -> usize { self.size }

    pub(crate) fn same_backing(&self, other: &Self) -> bool {
        self.size == other.size
            && self.pages.len() == other.pages.len()
            && self.pages.iter().zip(&other.pages).all(|(left, right)| {
                core::ptr::eq(FallibleShared::as_ptr(left), FallibleShared::as_ptr(right))
            })
    }

    pub(crate) fn write_all(&self, bytes: &[u8]) -> Result<(), MemoryError> {
        if bytes.len() != self.size {
            return Err(MemoryError::InvalidInput);
        }
        for (index, chunk) in bytes.chunks_exact(PAGE_SIZE).enumerate() {
            let slot = self.pages.get(index).ok_or(MemoryError::MissingMapping)?;
            let mut page = slot.write().unwrap_or_else(|error| error.into_inner());
            if page.is_none() {
                let page_bytes = <&[u8; PAGE_SIZE]>::try_from(chunk)
                    .map_err(|_| MemoryError::InvalidInput)?;
                *page = Some(try_copy_page_bytes(page_bytes)?);
            } else if let Some(page) = page.as_mut() {
                page.copy_from_slice(chunk);
            }
        }
        Ok(())
    }

    pub(crate) fn read_into(&self, offset: usize, output: &mut [u8]) -> Result<(), MemoryError> {
        let end = offset.checked_add(output.len()).ok_or(MemoryError::AddressOverflow)?;
        if end > self.size {
            return Err(MemoryError::InvalidInput);
        }
        let mut copied = 0usize;
        while copied < output.len() {
            let absolute = offset.checked_add(copied).ok_or(MemoryError::AddressOverflow)?;
            let page_index = absolute / PAGE_SIZE;
            let page_offset = absolute % PAGE_SIZE;
            let amount = (PAGE_SIZE - page_offset).min(output.len() - copied);
            let slot = self.pages.get(page_index).ok_or(MemoryError::MissingMapping)?;
            let page = slot.read().unwrap_or_else(|error| error.into_inner());
            if let Some(page) = page.as_ref() {
                output[copied..copied + amount]
                    .copy_from_slice(&page[page_offset..page_offset + amount]);
            } else {
                output[copied..copied + amount].fill(0);
            }
            copied += amount;
        }
        Ok(())
    }
}
/// Maximum number of empty 4 KiB pages retained for reuse (4 MiB).
/// The cache stays small relative to the title budget and is dropped on
/// Android memory-pressure notifications.
pub const MAX_CACHED_GUEST_BACKING_PAGES: usize = 1024;
pub const MEMORY_ATTRIBUTE_UNCACHED: u32 = 1 << 3;
pub const MEMORY_ATTRIBUTE_PERMISSION_LOCKED: u32 = 1 << 4;
const SUPPORTED_MEMORY_ATTRIBUTES: u32 =
    MEMORY_ATTRIBUTE_UNCACHED | MEMORY_ATTRIBUTE_PERMISSION_LOCKED;
pub const THREAD_LOCAL_REGION_SIZE: usize = 0x200;
/// Atmosphère ARM64 ThreadLocalRegion::thread_handle offset.
pub const THREAD_LOCAL_REGION_THREAD_HANDLE_OFFSET: usize = 0x110;
pub const THREAD_LOCAL_REGIONS_PER_PAGE: usize = PAGE_SIZE / THREAD_LOCAL_REGION_SIZE;
pub const THREAD_LOCAL_ARENA_TOP: u64 = 0x0000_007F_FF00_0000;
pub const THREAD_LOCAL_ARENA_FLOOR: u64 = 0x0000_0070_0000_0000;
const IPC_STAGING_ARENA_TOP: u64 = 0x0000_006F_FF00_0000;
const IPC_STAGING_ARENA_FLOOR: u64 = 0x0000_0060_0000_0000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}
impl Permissions {
    pub const READ: Self = Self { read: true, write: false, execute: false };
    pub const WRITE: Self = Self { read: false, write: true, execute: false };
    pub const READ_WRITE: Self = Self { read: true, write: true, execute: false };
    pub const READ_EXECUTE: Self = Self { read: true, write: false, execute: true };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryError {
    EmptyMapping,
    AddressOverflow,
    BudgetExceeded,
    BackingBudgetExceeded,
    OverlappingMapping,
    MissingMapping,
    PermissionDenied,
    InvalidInput,
    AllocationFailure,
    VersionExhausted,
    MappingGenerationExhausted,
    StaleMappingIdentity,
    UnalignedProtection,
    PermissionLocked,
    InvalidMemoryAttribute,
    PhysicalMemory(PhysicalMemoryError),
    DeviceMappingBusy,
    StaleDeviceMapping,
    GpuWriteBusy,
    GpuSubmissionIdExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PermissionRange {
    start: usize,
    end: usize,
    permissions: Permissions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LockedRange {
    start: usize,
    end: usize,
}

#[derive(Clone, Copy, Debug)]
struct ThreadLocalPage {
    base: u64,
    used: [bool; THREAD_LOCAL_REGIONS_PER_PAGE],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestMemoryRegionIdentity {
    pub base: u64,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestDeviceMappingRecord {
    id: u64,
    region: GuestMemoryRegionIdentity,
    start: u64,
    end: u64,
}

/// Guest backing slots retained by a queued GPU submission. The slot owners
/// keep the host bytes alive after CPU unmap; GPU-write pins also reject CPU
/// writes through every virtual alias of these same page slots.
#[derive(Debug)]
struct GuestGpuSubmissionPin {
    id: u64,
    page_slots: Vec<GuestBackingSlot>,
    _physical_pages: Vec<PhysicalPageReferenceLease>,
    blocks_cpu_writes: bool,
}

#[derive(Debug)]
struct Region {
    end: u64,
    mapping_generation: u64,
    size: usize,
    permissions: Permissions,
    thread_local_page: bool,
    permission_overrides: Vec<PermissionRange>,
    permission_locks: Vec<LockedRange>,
    /// One byte per 4 KiB guest page models the SVC 0x03 Uncached flag.
    memory_attributes: Vec<u8>,
    /// Direct-indexed slots keep sparse backing metadata compact and cache-friendly.
    pages: Vec<GuestBackingSlot>,
    shared_alias: bool,
    ipc_staging: bool,
    write_version: u64,
}

/// Sorted guest-region metadata with fallible growth. A Vec-backed index keeps
/// address-order/range semantics while allowing every insertion to reserve
/// capacity before publishing a mapping. GuestMemory's region count is bounded
/// indirectly by its mapped-byte and per-page metadata budgets.
#[derive(Debug, Default)]
struct FallibleOrderedMap<K, V> {
    entries: Vec<(K, V)>,
}

impl<K: Ord, V> FallibleOrderedMap<K, V> {
    fn new() -> Self {
        Self { entries: Vec::new() }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn try_reserve(&mut self, additional: usize) -> Result<(), MemoryError> {
        self.entries.try_reserve(additional)
            .map_err(|_| MemoryError::AllocationFailure)
    }

    fn try_insert(&mut self, key: K, value: V) -> Result<(), MemoryError> {
        self.try_insert_with(key, value, |entries, additional| {
            entries.try_reserve(additional).map_err(|_| ())
        })
    }

    fn try_insert_with(
        &mut self,
        key: K,
        value: V,
        reserve: impl FnOnce(&mut Vec<(K, V)>, usize) -> Result<(), ()>,
    ) -> Result<(), MemoryError> {
        let index = match self.entries.binary_search_by(|(existing, _)| existing.cmp(&key)) {
            Ok(_) => return Err(MemoryError::OverlappingMapping),
            Err(index) => index,
        };
        reserve(&mut self.entries, 1)
            .map_err(|_| MemoryError::AllocationFailure)?;
        self.entries.insert(index, (key, value));
        Ok(())
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.entries.binary_search_by(|(existing, _)| existing.cmp(key))
            .ok()
            .map(|index| &self.entries[index].1)
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let index = self.entries.binary_search_by(|(existing, _)| existing.cmp(key)).ok()?;
        Some(&mut self.entries[index].1)
    }

    fn remove(&mut self, key: &K) -> Option<V> {
        let index = self.entries.binary_search_by(|(existing, _)| existing.cmp(key)).ok()?;
        Some(self.entries.remove(index).1)
    }

    fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, value)| value)
    }

    fn range<R>(&self, bounds: R) -> impl DoubleEndedIterator<Item = (&K, &V)> + '_
    where
        R: RangeBounds<K>,
    {
        let start = match bounds.start_bound() {
            Bound::Included(bound) => self.entries.partition_point(|(key, _)| key < bound),
            Bound::Excluded(bound) => self.entries.partition_point(|(key, _)| key <= bound),
            Bound::Unbounded => 0,
        };
        let end = match bounds.end_bound() {
            Bound::Included(bound) => self.entries.partition_point(|(key, _)| key <= bound),
            Bound::Excluded(bound) => self.entries.partition_point(|(key, _)| key < bound),
            Bound::Unbounded => self.entries.len(),
        };
        // A reversed bound pair is treated as an empty range. All production
        // callers construct ordered bounds, and avoiding an assertion keeps
        // this lookup path non-panicking under malformed internal queries.
        let end = end.max(start);
        self.entries[start..end].iter().map(|(key, value)| (key, value))
    }
}


/// Stable ABI/layout guard for the native Switch thread-local-region allocator.
pub fn thread_local_abi_self_check() -> bool {
    PAGE_SIZE == 0x1000
        && THREAD_LOCAL_REGION_SIZE == 0x200
        && THREAD_LOCAL_REGION_THREAD_HANDLE_OFFSET == 0x110
        && THREAD_LOCAL_REGIONS_PER_PAGE == 8
        && THREAD_LOCAL_ARENA_TOP == 0x0000_007F_FF00_0000
        && THREAD_LOCAL_ARENA_FLOOR == 0x0000_0070_0000_0000
        && THREAD_LOCAL_ARENA_TOP % PAGE_SIZE as u64 == 0
        && THREAD_LOCAL_ARENA_FLOOR % PAGE_SIZE as u64 == 0
}

#[derive(Debug)]
pub struct GuestMemory {
    budget_bytes: u64,
    backing_budget_bytes: u64,
    mapped_bytes: u64,
    committed_bytes: u64,
    regions: FallibleOrderedMap<u64, Region>,
    next_mapping_generation: u64,
    thread_local_pages: Vec<ThreadLocalPage>,
    /// Recycled, zeroed 4 KiB pages. Bounded to 4 MiB to cap retained RSS.
    cached_backing_pages: Vec<GuestBackingPage>,
    /// Optional fixed 4 GiB-mode pool ledger. Production title runtimes always
    /// use this constructor; unpooled construction remains for isolated tests.
    memory_pools: Option<GuestMemoryPools>,
    /// Optional Horizon PFN owner for committed Application pages.
    horizon_physical_memory: Option<SharedHorizonPhysicalMemory>,
    horizon_process_id: u64,
    horizon_pool: HorizonMemoryPool,
    device_mappings: Vec<GuestDeviceMappingRecord>,
    next_device_mapping_id: u64,
    gpu_submission_pins: Vec<GuestGpuSubmissionPin>,
    next_gpu_submission_pin_id: u64,
}


impl Clone for GuestMemory {
    /// Clone has a compatibility infallible signature. The explicit policy is
    /// fail-stop on allocation failure; callers that can recover must use
    /// try_clone() and handle MemoryError::AllocationFailure.
    fn clone(&self) -> Self {
        self.try_clone().unwrap_or_else(|_| std::process::abort())
    }
}

fn try_clone_vec<T: Copy>(source: &[T]) -> Result<Vec<T>, MemoryError> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(source.len()).map_err(|_| MemoryError::AllocationFailure)?;
    copy.extend_from_slice(source);
    Ok(copy)
}

fn try_clone_backing_page_with(
    source: &[u8; PAGE_SIZE],
    reservation: Option<PoolReservation>,
    allocate: impl FnOnce(Layout) -> *mut u8,
) -> Result<GuestBackingPage, MemoryError> {
    let layout = Layout::new::<[u8; PAGE_SIZE]>();
    let pointer = NonNull::new(allocate(layout).cast::<[u8; PAGE_SIZE]>())
        .ok_or(MemoryError::AllocationFailure)?;
    // SAFETY: pointer has the correct layout and source is a valid 4 KiB page.
    unsafe {
        std::ptr::copy_nonoverlapping(source.as_ptr(), pointer.as_ptr().cast::<u8>(), PAGE_SIZE);
        Ok(GuestBackingPage::new(Box::from_raw(pointer.as_ptr()), reservation, None))
    }
}

fn try_clone_backing_page(source: &GuestBackingPage) -> Result<GuestBackingPage, MemoryError> {
    let reservation = source._reservation.as_ref()
        .map(PoolReservation::try_clone)
        .transpose()
        .map_err(map_pool_error)?;
    let physical = source._physical.as_ref()
        .map(PhysicalPageLease::try_clone)
        .transpose()
        .map_err(map_physical_error)?;
    let layout = Layout::new::<[u8; PAGE_SIZE]>();
    let pointer = NonNull::new(unsafe { alloc(layout) }.cast::<[u8; PAGE_SIZE]>())
        .ok_or(MemoryError::AllocationFailure)?;
    unsafe {
        std::ptr::copy_nonoverlapping(source.as_ptr(), pointer.as_ptr().cast::<u8>(), PAGE_SIZE);
        Ok(GuestBackingPage::new(Box::from_raw(pointer.as_ptr()), reservation, physical))
    }
}

fn try_copy_page_bytes(source: &[u8; PAGE_SIZE]) -> Result<GuestBackingPage, MemoryError> {
    try_clone_backing_page_with(source, None, |layout| unsafe { alloc(layout) })
}


impl GuestMemory {
    /// Create an independent snapshot. All fallible Vec/HashMap/page-copy
    /// allocations return AllocationFailure before a snapshot is published.
    /// FallibleShared page owners and the Vec-backed region index reserve
    /// capacity before publication. Metadata OOM returns AllocationFailure;
    /// no partially usable snapshot is published.
    pub fn try_clone(&self) -> Result<Self, MemoryError> {
        if !self.device_mappings.is_empty() || !self.gpu_submission_pins.is_empty() {
            return Err(MemoryError::DeviceMappingBusy);
        }
        let total_page_slots = self.regions.values().try_fold(0usize, |total, region| {
            total.checked_add(region.pages.len()).ok_or(MemoryError::AllocationFailure)
        })?;
        let mut cloned_slots = HashMap::<usize, GuestBackingSlot>::new();
        cloned_slots.try_reserve(total_page_slots).map_err(|_| MemoryError::AllocationFailure)?;
        let mut regions = FallibleOrderedMap::new();
        regions.try_reserve(self.regions.len())?;

        for (base, region) in self.regions.iter() {
            let mut pages = Vec::new();
            pages.try_reserve_exact(region.pages.len())
                .map_err(|_| MemoryError::AllocationFailure)?;
            for slot in &region.pages {
                let identity = FallibleShared::as_ptr(slot) as usize;
                let cloned_slot = if let Some(existing) = cloned_slots.get(&identity) {
                    existing.clone()
                } else {
                    let contents = slot.read()
                        .unwrap_or_else(|error| error.into_inner());
                    let contents = contents.as_ref().map(try_clone_backing_page).transpose()?;
                    let cloned = FallibleShared::try_new(RwLock::new(contents))
                        .map_err(|_| MemoryError::AllocationFailure)?;
                    cloned_slots.insert(identity, cloned.clone());
                    cloned
                };
                pages.push(cloned_slot);
            }

            regions.try_insert(*base, Region {
                end: region.end,
                mapping_generation: region.mapping_generation,
                size: region.size,
                permissions: region.permissions,
                thread_local_page: region.thread_local_page,
                permission_overrides: try_clone_vec(&region.permission_overrides)?,
                permission_locks: try_clone_vec(&region.permission_locks)?,
                memory_attributes: try_clone_vec(&region.memory_attributes)?,
                pages,
                shared_alias: region.shared_alias,
                ipc_staging: region.ipc_staging,
                write_version: region.write_version,
            })?;
        }

        let mut thread_local_pages = Vec::new();
        thread_local_pages.try_reserve_exact(self.thread_local_pages.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        thread_local_pages.extend_from_slice(&self.thread_local_pages);

        let mut cached_backing_pages = Vec::new();
        cached_backing_pages.try_reserve_exact(self.cached_backing_pages.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for page in &self.cached_backing_pages {
            cached_backing_pages.push(try_clone_backing_page(page)?);
        }

        Ok(Self {
            budget_bytes: self.budget_bytes,
            backing_budget_bytes: self.backing_budget_bytes,
            mapped_bytes: self.mapped_bytes,
            committed_bytes: self.committed_bytes,
            regions,
            next_mapping_generation: self.next_mapping_generation,
            thread_local_pages,
            cached_backing_pages,
            memory_pools: self.memory_pools.clone(),
            horizon_physical_memory: self.horizon_physical_memory.clone(),
            horizon_process_id: self.horizon_process_id,
            horizon_pool: self.horizon_pool,
            device_mappings: Vec::new(),
            next_device_mapping_id: 1,
            gpu_submission_pins: Vec::new(),
            next_gpu_submission_pin_id: 1,
        })
    }

    pub fn new(budget_bytes: u64) -> Result<Self, MemoryError> {
        Self::new_inner(budget_bytes, None)
    }

    /// Construct process memory with both the Android resident-backing quota
    /// and a separate Switch 1 guest-physical Application-pool allocator.
    pub(crate) fn new_with_pools_and_horizon_memory(
        budget_bytes: u64,
        memory_pools: GuestMemoryPools,
        horizon_physical_memory: SharedHorizonPhysicalMemory,
        process_id: u64,
    ) -> Result<Self, MemoryError> {
        if process_id == 0 {
            return Err(MemoryError::InvalidInput);
        }
        let mut memory = Self::new_with_pools(budget_bytes, memory_pools)?;
        {
            let mut physical = horizon_physical_memory.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for pool in [
                HorizonMemoryPool::Application,
                HorizonMemoryPool::Applet,
                HorizonMemoryPool::System,
            ] {
                let maximum_pages = physical.pool_stats(pool).total_pages;
                if maximum_pages == 0 {
                    if pool == HorizonMemoryPool::Application {
                        return Err(MemoryError::PhysicalMemory(PhysicalMemoryError::InvalidLayout));
                    }
                    continue;
                }
                physical.set_process_limit(crate::horizon_physical_memory::ProcessPoolLimit {
                    process_id,
                    pool,
                    maximum_pages,
                }).map_err(map_physical_error)?;
            }
        }
        memory.horizon_physical_memory = Some(horizon_physical_memory);
        memory.horizon_process_id = process_id;
        memory.horizon_pool = HorizonMemoryPool::Application;
        Ok(memory)
    }

    /// Construct title memory with every committed page charged to the
    /// protected Application gameplay pool. Cached pages retain their leases
    /// until reused or trimmed, so resident host backing remains accounted.
    pub fn new_with_pools(
        budget_bytes: u64,
        memory_pools: GuestMemoryPools,
    ) -> Result<Self, MemoryError> {
        if budget_bytes == 0
            || budget_bytes > memory_pools.plan().application_gameplay_bytes
        {
            return Err(MemoryError::BudgetExceeded);
        }
        Self::new_inner(budget_bytes, Some(memory_pools))
    }

    fn new_inner(
        budget_bytes: u64,
        memory_pools: Option<GuestMemoryPools>,
    ) -> Result<Self, MemoryError> {
        if budget_bytes == 0 { return Err(MemoryError::InvalidInput); }
        // Small unit-test regions still need one host page for their first write.
        Ok(Self {
            budget_bytes,
            backing_budget_bytes: budget_bytes.max(PAGE_SIZE as u64),
            mapped_bytes: 0,
            committed_bytes: 0,
            regions: FallibleOrderedMap::new(),
            next_mapping_generation: 1,
            thread_local_pages: Vec::new(),
            cached_backing_pages: Vec::new(),
            memory_pools,
            horizon_physical_memory: None,
            horizon_process_id: 0,
            horizon_pool: HorizonMemoryPool::Application,
            device_mappings: Vec::new(),
            next_device_mapping_id: 1,
            gpu_submission_pins: Vec::new(),
            next_gpu_submission_pin_id: 1,
        })
    }

    pub fn budget_bytes(&self) -> u64 { self.budget_bytes }
    pub fn backing_budget_bytes(&self) -> u64 { self.backing_budget_bytes }

    /// Recompute the maximum additional guest backing allowed by the latest
    /// Android memory sample. Never set the ceiling below pages already in use;
    /// a low-memory event therefore stops further commitment without evicting
    /// any page that a live guest thread or GPU upload may still reference.
    /// The ceiling can recover later, but never exceeds the title's launch cap.
    pub fn set_backing_budget_limit(
        &mut self,
        requested_bytes: u64,
    ) -> (u64, u64, u64) {
        let previous = self.backing_budget_bytes;
        let maximum = self.budget_bytes.max(PAGE_SIZE as u64);
        let aligned = requested_bytes.min(maximum);
        let aligned = aligned - (aligned % PAGE_SIZE as u64);
        // A direct caller cannot set the ceiling beneath retained resident pages.
        // The Android pressure path trims the recycle cache first.
        let applied = aligned.max(self.resident_backing_bytes());
        self.backing_budget_bytes = applied;
        (previous, applied, self.committed_bytes)
    }

    pub fn mapped_bytes(&self) -> u64 { self.mapped_bytes }
    pub fn committed_bytes(&self) -> u64 { self.committed_bytes }
    pub fn region_count(&self) -> usize { self.regions.len() }
    pub fn is_empty(&self) -> bool { self.regions.is_empty() }
    pub fn cached_backing_bytes(&self) -> u64 {
        (self.cached_backing_pages.len() as u64).saturating_mul(PAGE_SIZE as u64)
    }

    /// Total resident guest backing, including zeroed pages retained for reuse.
    pub fn resident_backing_bytes(&self) -> u64 {
        self.committed_bytes.saturating_add(self.cached_backing_bytes())
    }

    /// Calculate physical host residency after committing more pages. Cached
    /// pages are reused first and therefore do not increase resident bytes.
    fn backing_after_commit(
        &self,
        additional_pages: usize,
    ) -> Result<(u64, u64), MemoryError> {
        let additional = u64::try_from(additional_pages)
            .map_err(|_| MemoryError::BackingBudgetExceeded)?
            .checked_mul(PAGE_SIZE as u64)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        let new_committed = self.committed_bytes
            .checked_add(additional)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        let remaining_cached = self.cached_backing_pages.len()
            .saturating_sub(additional_pages);
        let cached_bytes = u64::try_from(remaining_cached)
            .map_err(|_| MemoryError::BackingBudgetExceeded)?
            .checked_mul(PAGE_SIZE as u64)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        let resident_after = new_committed
            .checked_add(cached_bytes)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        Ok((new_committed, resident_after))
    }

    /// Drop recycled pages promptly when Android reports memory pressure.
    /// Returns the number of bytes released to the host allocator.
    pub fn trim_cached_backing_pages(&mut self) -> u64 {
        let released = self.cached_backing_bytes();
        // Dropping the Vec releases its backing allocation without asking
        // the allocator to shrink/reallocate while under memory pressure.
        self.cached_backing_pages = Vec::new();
        released
    }

    fn allocate_backing_page(&mut self) -> Result<GuestBackingPage, MemoryError> {
        if let Some(mut page) = self.cached_backing_pages.pop() {
            page.fill(0);
            return Ok(page);
        }
        let reservation = self.memory_pools.as_ref()
            .map(|pools| pools.reserve_application_page(PAGE_SIZE as u64))
            .transpose()
            .map_err(map_pool_error)?;
        let physical = self.horizon_physical_memory.as_ref()
            .map(|memory| PhysicalPageLease::try_allocate(
                memory,
                self.horizon_process_id,
                self.horizon_pool,
                1,
            ))
            .transpose()
            .map_err(map_physical_error)?;
        Self::zero_page_with_allocations(
            |layout| unsafe { alloc(layout) },
            reservation,
            physical,
        )
    }

    fn release_backing_page(&mut self, mut page: GuestBackingPage) {
        if self.cached_backing_pages.len() >= MAX_CACHED_GUEST_BACKING_PAGES {
            return;
        }
        page.fill(0);
        if self.cached_backing_pages.try_reserve(1).is_ok() {
            self.cached_backing_pages.push(page);
        }
    }

    fn zero_page_with(
        allocate: impl FnOnce(Layout) -> *mut u8,
    ) -> Result<GuestBackingPage, MemoryError> {
        Self::zero_page_with_reservation(allocate, None)
    }

    fn zero_page_with_reservation(
        allocate: impl FnOnce(Layout) -> *mut u8,
        reservation: Option<PoolReservation>,
    ) -> Result<GuestBackingPage, MemoryError> {
        Self::zero_page_with_allocations(allocate, reservation, None)
    }

    fn zero_page_with_allocations(
        allocate: impl FnOnce(Layout) -> *mut u8,
        reservation: Option<PoolReservation>,
        physical: Option<PhysicalPageLease>,
    ) -> Result<GuestBackingPage, MemoryError> {
        let layout = Layout::new::<[u8; PAGE_SIZE]>();
        let pointer = NonNull::new(allocate(layout).cast::<[u8; PAGE_SIZE]>())
            .ok_or(MemoryError::AllocationFailure)?;
        // SAFETY: pointer is fresh and satisfies Layout::new::<[u8; PAGE_SIZE]>().
        // Writing the array initializes every byte before Box owns the allocation.
        unsafe {
            pointer.as_ptr().write([0; PAGE_SIZE]);
            Ok(GuestBackingPage::new(Box::from_raw(pointer.as_ptr()), reservation, physical))
        }
    }

    fn zero_page() -> Result<GuestBackingPage, MemoryError> {
        Self::zero_page_with(|layout| unsafe { alloc(layout) })
    }

    pub fn map(
        &mut self,
        base: u64,
        size: usize,
        permissions: Permissions,
        initial: Option<&[u8]>,
    ) -> Result<(), MemoryError> {
        self.map_with_data(base, size, permissions, 0, initial)
    }

    /// Map a region and initialize a bounded byte range at an offset within it.
    /// Uninitialized pages stay uncommitted and read as zeros.
    pub fn map_with_data(
        &mut self,
        base: u64,
        size: usize,
        permissions: Permissions,
        initial_offset: usize,
        initial: Option<&[u8]>,
    ) -> Result<(), MemoryError> {
        if size == 0 { return Err(MemoryError::EmptyMapping); }
        if self.next_mapping_generation == 0 {
            return Err(MemoryError::MappingGenerationExhausted);
        }
        if !permissions.read && !permissions.write && !permissions.execute {
            return Err(MemoryError::InvalidInput);
        }
        let initial_bytes = initial.unwrap_or(&[]);
        let initial_end = initial_offset.checked_add(initial_bytes.len())
            .ok_or(MemoryError::InvalidInput)?;
        if initial_end > size { return Err(MemoryError::InvalidInput); }

        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = base.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        let new_total = self.mapped_bytes.checked_add(size64).ok_or(MemoryError::BudgetExceeded)?;
        if new_total > self.budget_bytes { return Err(MemoryError::BudgetExceeded); }

        if let Some((&prior_base, prior)) = self.regions.range(..=base).next_back() {
            if prior.end > base || prior_base == base {
                return Err(MemoryError::OverlappingMapping);
            }
        }
        if let Some((&next_base, _)) = self.regions.range(base..).next() {
            if next_base < end { return Err(MemoryError::OverlappingMapping); }
        }

        let first_page = if initial_bytes.is_empty() { 0 } else { initial_offset / PAGE_SIZE };
        let last_page = if initial_bytes.is_empty() { 0 } else { (initial_end - 1) / PAGE_SIZE };
        let initial_page_count = if initial_bytes.is_empty() { 0 } else { last_page - first_page + 1 };
        let (new_committed, resident_after) =
            self.backing_after_commit(initial_page_count)?;
        if resident_after > self.backing_budget_bytes {
            return Err(MemoryError::BackingBudgetExceeded);
        }

        let mapping_generation = self.next_mapping_generation;
        let attribute_page_count = size.checked_add(PAGE_SIZE - 1)
            .ok_or(MemoryError::AddressOverflow)? / PAGE_SIZE;
        let mut memory_attributes = Vec::new();
        memory_attributes.try_reserve_exact(attribute_page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        memory_attributes.resize(attribute_page_count, 0);

        let mut pages = Vec::new();
        pages.try_reserve_exact(attribute_page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        for _ in 0..attribute_page_count {
            let slot = FallibleShared::try_new(RwLock::new(None))
                .map_err(|_| MemoryError::AllocationFailure)?;
            pages.push(slot);
        }
        if !initial_bytes.is_empty() {
            for page_index in first_page..=last_page {
                let page_start = page_index * PAGE_SIZE;
                let page_end = page_start + PAGE_SIZE;
                let copy_start = initial_offset.max(page_start);
                let copy_end = initial_end.min(page_end);
                let source_start = copy_start - initial_offset;
                let source_end = copy_end - initial_offset;
                let mut page = match self.allocate_backing_page() {
                    Ok(page) => page,
                    Err(error) => {
                        for slot in pages {
                            if FallibleShared::strong_count(&slot) == 1 {
                                if let Some(staged_page) = slot.write()
                                    .unwrap_or_else(|error| error.into_inner()).take()
                                {
                                    // A failed map has not committed its counters. Drop
                                    // staged host/PFN backing rather than placing it
                                    // in the resident recycle cache without accounting.
                                    drop(staged_page);
                                }
                            }
                        }
                        return Err(error);
                    }
                };
                page[copy_start - page_start..copy_end - page_start]
                    .copy_from_slice(&initial_bytes[source_start..source_end]);
                *pages[page_index].write().unwrap_or_else(|error| error.into_inner()) = Some(page);
            }
        }
        // The sorted region index reserves fallibly before publication.
        // Page backing and per-region metadata are staged first. The sorted
        // index reserves fallibly; failure drops staged pages/leases without
        // changing counters or publishing a partial mapping.
        self.regions.try_insert(base, Region {
            end, mapping_generation, size, permissions, thread_local_page: false,
            permission_overrides: Vec::new(),
            permission_locks: Vec::new(), memory_attributes, pages,
            shared_alias: false, ipc_staging: false, write_version: 1,
        })?;
        self.next_mapping_generation = mapping_generation.checked_add(1).unwrap_or(0);
        self.mapped_bytes = new_total;
        self.committed_bytes = new_committed;
        Ok(())
    }

    /// Export a page-aligned range as a kernel-owned shared backing. The
    /// captured mapping identity is checked before page references are copied,
    /// so a stale handle cannot silently attach to a later mapping at the same VA.
    pub(crate) fn export_shared_region(
        &self,
        address: u64,
        size: usize,
        expected: GuestMemoryRegionIdentity,
    ) -> Result<GuestMemorySharedRegion, MemoryError> {
        if size == 0 || address == 0
            || address % PAGE_SIZE as u64 != 0
            || size % PAGE_SIZE != 0
            || self.mapped_region_identity(address, size)? != expected
        {
            return Err(MemoryError::StaleMappingIdentity);
        }
        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let offset = usize::try_from(address - base).map_err(|_| MemoryError::AddressOverflow)?;
        let end = offset.checked_add(size).ok_or(MemoryError::AddressOverflow)?;
        if address < base || end > region.size || region.thread_local_page || region.ipc_staging {
            return Err(MemoryError::InvalidInput);
        }
        let first_page = offset / PAGE_SIZE;
        let page_end = first_page.checked_add(size / PAGE_SIZE)
            .ok_or(MemoryError::AddressOverflow)?;
        let source_pages = region.pages.get(first_page..page_end)
            .ok_or(MemoryError::MissingMapping)?;
        let attributes = region.memory_attributes.get(first_page..page_end)
            .ok_or(MemoryError::InvalidInput)?;
        let mut pages = Vec::new();
        pages.try_reserve_exact(source_pages.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        pages.extend(source_pages.iter().cloned());
        let mut memory_attributes = Vec::new();
        memory_attributes.try_reserve_exact(attributes.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        memory_attributes.extend_from_slice(attributes);
        Ok(GuestMemorySharedRegion { size, pages, memory_attributes })
    }

    /// Map a kernel-owned shared page region into this address space. All
    /// aliases point at the same sparse page slots; writes become visible in
    /// every process that mapped this object. Executable shared mappings are
    /// deliberately rejected.
    pub(crate) fn map_shared_region_alias(
        &mut self,
        destination: u64,
        shared: &GuestMemorySharedRegion,
        permissions: Permissions,
    ) -> Result<GuestMemoryRegionIdentity, MemoryError> {
        let size = shared.size;
        if size == 0 || destination == 0
            || destination % PAGE_SIZE as u64 != 0
            || size % PAGE_SIZE != 0
            || permissions.execute
            || shared.pages.len() != size / PAGE_SIZE
            || shared.memory_attributes.len() != shared.pages.len()
        {
            return Err(MemoryError::InvalidInput);
        }
        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = destination.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        let new_total = self.mapped_bytes.checked_add(size64)
            .ok_or(MemoryError::BudgetExceeded)?;
        if new_total > self.budget_bytes {
            return Err(MemoryError::BudgetExceeded);
        }
        if let Some((_, prior)) = self.regions.range(..=destination).next_back() {
            if prior.end > destination {
                return Err(MemoryError::OverlappingMapping);
            }
        }
        if let Some((&next_base, _)) = self.regions.range(destination..).next() {
            if next_base < end {
                return Err(MemoryError::OverlappingMapping);
            }
        }

        let mut pages = Vec::new();
        pages.try_reserve_exact(shared.pages.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        pages.extend(shared.pages.iter().cloned());
        let mut memory_attributes = Vec::new();
        memory_attributes.try_reserve_exact(shared.memory_attributes.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        memory_attributes.extend_from_slice(&shared.memory_attributes);

        let mapping_generation = self.next_mapping_generation;
        if mapping_generation == 0 {
            return Err(MemoryError::MappingGenerationExhausted);
        }
        self.regions.try_insert(destination, Region {
            end,
            mapping_generation,
            size,
            permissions,
            thread_local_page: false,
            permission_overrides: Vec::new(),
            permission_locks: Vec::new(),
            memory_attributes,
            pages,
            shared_alias: true,
            ipc_staging: false,
            write_version: 1,
        })?;
        self.next_mapping_generation = mapping_generation.checked_add(1).unwrap_or(0);
        self.mapped_bytes = new_total;
        Ok(GuestMemoryRegionIdentity { base: destination, generation: mapping_generation })
    }

    /// Map a generation-checked transfer-memory view. The new virtual region
    /// shares the source's lazy page slots, including uncommitted slots, so a
    /// first write through either alias commits once and becomes visible to both.
    /// The logical address-space budget is charged; physical backing is not
    /// double-counted.
    pub fn map_transfer_memory_alias(
        &mut self,
        destination: u64,
        source: u64,
        size: usize,
        permissions: Permissions,
        expected_source: GuestMemoryRegionIdentity,
    ) -> Result<GuestMemoryRegionIdentity, MemoryError> {
        if size == 0 || destination == 0
            || destination % PAGE_SIZE as u64 != 0
            || source % PAGE_SIZE as u64 != 0
            || size % PAGE_SIZE != 0
        {
            return Err(MemoryError::InvalidInput);
        }
        if self.mapped_region_identity(source, size)? != expected_source {
            return Err(MemoryError::StaleMappingIdentity);
        }
        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = destination.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        let new_total = self.mapped_bytes.checked_add(size64)
            .ok_or(MemoryError::BudgetExceeded)?;
        if new_total > self.budget_bytes {
            return Err(MemoryError::BudgetExceeded);
        }
        if let Some((_, prior)) = self.regions.range(..=destination).next_back() {
            if prior.end > destination {
                return Err(MemoryError::OverlappingMapping);
            }
        }
        if let Some((&next_base, _)) = self.regions.range(destination..).next() {
            if next_base < end {
                return Err(MemoryError::OverlappingMapping);
            }
        }

        let (&source_base, source_region) = self.regions.range(..=source).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let source_offset = usize::try_from(source - source_base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let source_end = source_offset.checked_add(size).ok_or(MemoryError::AddressOverflow)?;
        if source < source_base || source_end > source_region.size
            || source_region.thread_local_page || source_offset % PAGE_SIZE != 0
        {
            return Err(MemoryError::InvalidInput);
        }
        let first_page = source_offset / PAGE_SIZE;
        let page_count = size / PAGE_SIZE;
        let last_page = first_page.checked_add(page_count)
            .ok_or(MemoryError::AddressOverflow)?;
        let source_pages = source_region.pages.get(first_page..last_page)
            .ok_or(MemoryError::MissingMapping)?;
        let mut pages = Vec::new();
        pages.try_reserve_exact(page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        pages.extend(source_pages.iter().cloned());

        let attributes = source_region.memory_attributes.get(first_page..last_page)
            .ok_or(MemoryError::InvalidInput)?;
        let mut memory_attributes = Vec::new();
        memory_attributes.try_reserve_exact(attributes.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        memory_attributes.extend_from_slice(attributes);
        let initial_revision = source_region.write_version;
        let mapping_generation = self.next_mapping_generation;
        if mapping_generation == 0 {
            return Err(MemoryError::MappingGenerationExhausted);
        }

        // As in map_with_data, ordered-index allocation failure is recoverable; the alias
        // vectors are staged and no source mapping state is modified here.
        self.regions.try_insert(destination, Region {
            end,
            mapping_generation,
            size,
            permissions,
            thread_local_page: false,
            permission_overrides: Vec::new(),
            permission_locks: Vec::new(),
            memory_attributes,
            pages,
            shared_alias: true,
            ipc_staging: false,
            write_version: initial_revision.max(1),
        })?;
        self.next_mapping_generation = mapping_generation.checked_add(1).unwrap_or(0);
        self.mapped_bytes = new_total;
        Ok(GuestMemoryRegionIdentity { base: destination, generation: mapping_generation })
    }

    /// Allocate a bounded guest-visible scratch mapping for synchronous IPC.
    ///
    /// The requested data pointer keeps the source pointer's page offset, while
    /// the backing region is placed in a dedicated high-address arena. Input
    /// bytes are copied before the request is published; output bytes can be
    /// read back until the corresponding IPC reply is committed.
    pub fn map_ipc_staging_buffer(
        &mut self,
        source_address: u64,
        size: usize,
        permissions: Permissions,
        initial: &[u8],
    ) -> Result<(u64, GuestMemoryRegionIdentity, usize), MemoryError> {
        if source_address == 0 || size == 0
            || (!permissions.read && !permissions.write)
            || initial.len() > size
        {
            return Err(MemoryError::InvalidInput);
        }
        let source_offset = usize::try_from(source_address % PAGE_SIZE as u64)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let extent = source_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        let rounded_size = extent.checked_add(PAGE_SIZE - 1)
            .ok_or(MemoryError::AddressOverflow)? & !(PAGE_SIZE - 1);
        let base = self.find_ipc_staging_base(rounded_size)?;
        self.map_with_data(
            base,
            rounded_size,
            permissions,
            source_offset,
            (!initial.is_empty()).then_some(initial),
        )?;
        let identity = self.mapped_region_identity(base, rounded_size)?;
        if let Some(region) = self.regions.get_mut(&base) {
            region.ipc_staging = true;
        } else {
            return Err(MemoryError::MissingMapping);
        }
        let address = base.checked_add(source_offset as u64)
            .ok_or(MemoryError::AddressOverflow)?;
        Ok((address, identity, rounded_size))
    }

    /// Remove only an IPC staging region whose mapping identity still matches
    /// the lease returned by map_ipc_staging_buffer.
    pub fn unmap_ipc_staging_buffer(
        &mut self,
        expected: GuestMemoryRegionIdentity,
        size: usize,
    ) -> Result<(), MemoryError> {
        let region = self.regions.get(&expected.base).ok_or(MemoryError::MissingMapping)?;
        if region.mapping_generation != expected.generation
            || !region.ipc_staging
            || region.size != size
        {
            return Err(MemoryError::StaleMappingIdentity);
        }
        self.unmap(expected.base)
    }

    fn find_ipc_staging_base(&self, size: usize) -> Result<u64, MemoryError> {
        if size == 0 || size % PAGE_SIZE != 0 {
            return Err(MemoryError::InvalidInput);
        }
        let size = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let mut end = IPC_STAGING_ARENA_TOP;
        loop {
            let Some(base) = end.checked_sub(size) else {
                return Err(MemoryError::BudgetExceeded);
            };
            if base < IPC_STAGING_ARENA_FLOOR {
                return Err(MemoryError::BudgetExceeded);
            }
            let candidate_end = base.checked_add(size)
                .ok_or(MemoryError::AddressOverflow)?;
            if let Some((&prior_base, prior)) = self.regions.range(..=base).next_back() {
                if prior.end > base {
                    end = prior_base;
                    continue;
                }
            }
            if let Some((&next_base, _)) = self.regions.range(base..).next() {
                if next_base < candidate_end {
                    end = next_base;
                    continue;
                }
            }
            return Ok(base);
        }
    }

    /// Apply Horizon SVC 0x03 memory-attribute changes to page-aligned
    /// guest ranges. Only Uncached and PermissionLocked are supported by the
    /// Switch kernel interface. Validation completes before any page is changed.
    pub fn set_memory_attribute(
        &mut self,
        address: u64,
        size: usize,
        mask: u32,
        attribute: u32,
    ) -> Result<(), MemoryError> {
        if size == 0
            || address % PAGE_SIZE as u64 != 0
            || size % PAGE_SIZE != 0
            || (mask | attribute) != mask
            || (mask | attribute | SUPPORTED_MEMORY_ATTRIBUTES) != SUPPORTED_MEMORY_ATTRIBUTES
            || (mask & MEMORY_ATTRIBUTE_PERMISSION_LOCKED)
                != (attribute & MEMORY_ATTRIBUTE_PERMISSION_LOCKED)
        {
            return Err(MemoryError::InvalidMemoryAttribute);
        }
        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = address.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        let spans = self.range_regions(address, size, false, false, false)?;
        for (base, start_offset, span_size) in &spans {
            let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
            let span_end = start_offset.checked_add(*span_size).ok_or(MemoryError::AddressOverflow)?;
            if region.thread_local_page
                || *base % PAGE_SIZE as u64 != 0
                || start_offset % PAGE_SIZE != 0
                || span_size % PAGE_SIZE != 0
                || span_end > region.size
                || span_end > region.memory_attributes.len() * PAGE_SIZE
            {
                return Err(MemoryError::InvalidMemoryAttribute);
            }
        }
        if address >= end {
            return Err(MemoryError::AddressOverflow);
        }

        // Stage all PermissionLocked ranges first. The memory attribute change
        // is all-or-nothing even if a later allocation for lock metadata fails.
        let mut staged_locks: Vec<(u64, Vec<LockedRange>)> = Vec::new();
        if attribute & MEMORY_ATTRIBUTE_PERMISSION_LOCKED != 0 {
            staged_locks.try_reserve_exact(spans.len())
                .map_err(|_| MemoryError::AllocationFailure)?;
            for (base, start_offset, span_size) in &spans {
                let end_offset = start_offset.checked_add(*span_size)
                    .ok_or(MemoryError::AddressOverflow)?;
                if let Some((_, ranges)) = staged_locks.iter_mut().find(|(candidate, _)| candidate == base) {
                    ranges.try_reserve(1).map_err(|_| MemoryError::AllocationFailure)?;
                    ranges.push(LockedRange { start: *start_offset, end: end_offset });
                } else {
                    let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
                    let mut ranges = Vec::new();
                    ranges.try_reserve_exact(region.permission_locks.len().saturating_add(1))
                        .map_err(|_| MemoryError::AllocationFailure)?;
                    ranges.extend(region.permission_locks.iter().copied());
                    ranges.push(LockedRange { start: *start_offset, end: end_offset });
                    staged_locks.push((*base, ranges));
                }
            }
            for (_, ranges) in staged_locks.iter_mut() {
                ranges.sort_unstable_by_key(|range| range.start);
                let mut coalesced = Vec::<LockedRange>::new();
                coalesced.try_reserve_exact(ranges.len())
                    .map_err(|_| MemoryError::AllocationFailure)?;
                for range in ranges.drain(..) {
                    if let Some(last) = coalesced.last_mut() {
                        if range.start <= last.end {
                            last.end = last.end.max(range.end);
                            continue;
                        }
                    }
                    coalesced.push(range);
                }
                *ranges = coalesced;
            }
        }

        for (base, start_offset, span_size) in &spans {
            let region = self.regions.get_mut(base).ok_or(MemoryError::MissingMapping)?;
            let first_page = start_offset / PAGE_SIZE;
            let last_page = first_page + span_size / PAGE_SIZE;
            for page in &mut region.memory_attributes[first_page..last_page] {
                *page = ((u32::from(*page) & !mask) | attribute) as u8;
            }
        }
        for (base, ranges) in staged_locks {
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            region.permission_locks = ranges;
        }
        Ok(())
    }

    /// True only when every page in the full CPU range is marked Uncached.
    /// NvMap allocation uses this gate before sharing CPU memory with Tegra.
    pub fn is_uncached_gpu_range(&self, address: u64, size: usize) -> Result<bool, MemoryError> {
        if size == 0 || address % PAGE_SIZE as u64 != 0 || size % PAGE_SIZE != 0 {
            return Err(MemoryError::InvalidMemoryAttribute);
        }
        let spans = self.range_regions(address, size, false, false, false)?;
        for (base, start_offset, span_size) in spans {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            if region.thread_local_page
                || base % PAGE_SIZE as u64 != 0
                || start_offset % PAGE_SIZE != 0
                || span_size % PAGE_SIZE != 0
            {
                return Err(MemoryError::InvalidMemoryAttribute);
            }
            let first_page = start_offset / PAGE_SIZE;
            let last_page = first_page + span_size / PAGE_SIZE;
            if region.memory_attributes.get(first_page..last_page)
                .ok_or(MemoryError::InvalidMemoryAttribute)?
                .iter()
                .any(|page| u32::from(*page) & MEMORY_ATTRIBUTE_UNCACHED == 0)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Change permissions on one page-aligned subrange of a mapped region.
    ///
    /// Permission overrides are sparse range metadata: protecting a large
    /// region does not allocate or commit guest backing pages. The whole range
    /// is validated and the replacement override vector is allocated before
    /// any permission state is changed. This deliberately requires the target
    /// to be contained by one mapping; callers must not span gaps or VMAs.
    pub fn protect(
        &mut self,
        address: u64,
        size: usize,
        permissions: Permissions,
    ) -> Result<(), MemoryError> {
        if size == 0
            || (!permissions.read && !permissions.write && !permissions.execute)
        {
            return Err(MemoryError::InvalidInput);
        }

        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = address.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        if address % PAGE_SIZE as u64 != 0 || size % PAGE_SIZE != 0 {
            return Err(MemoryError::UnalignedProtection);
        }

        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        if address < base || end > region.end {
            return Err(MemoryError::MissingMapping);
        }
        if region.thread_local_page {
            return Err(MemoryError::PermissionLocked);
        }
        if base % PAGE_SIZE as u64 != 0 {
            return Err(MemoryError::UnalignedProtection);
        }
        let start_offset = usize::try_from(address - base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        if end_offset > region.size
            || start_offset % PAGE_SIZE != 0
            || end_offset % PAGE_SIZE != 0
        {
            return Err(MemoryError::UnalignedProtection);
        }
        if region.permission_locks.iter().any(|locked| {
            locked.start < end_offset && start_offset < locked.end
        }) {
            return Err(MemoryError::PermissionLocked);
        }
        if region.write_version == u64::MAX {
            return Err(MemoryError::VersionExhausted);
        }

        let mut overrides = Vec::new();
        overrides.try_reserve_exact(
            region.permission_overrides.len().saturating_add(3)
        ).map_err(|_| MemoryError::AllocationFailure)?;

        for existing in region.permission_overrides.iter().copied() {
            if existing.end <= start_offset || existing.start >= end_offset {
                overrides.push(existing);
                continue;
            }
            if existing.start < start_offset {
                overrides.push(PermissionRange {
                    start: existing.start,
                    end: start_offset,
                    permissions: existing.permissions,
                });
            }
            if existing.end > end_offset {
                overrides.push(PermissionRange {
                    start: end_offset,
                    end: existing.end,
                    permissions: existing.permissions,
                });
            }
        }

        if permissions != region.permissions {
            overrides.push(PermissionRange {
                start: start_offset,
                end: end_offset,
                permissions,
            });
        }

        overrides.sort_unstable_by_key(|range| range.start);
        let mut coalesced = Vec::<PermissionRange>::new();
        coalesced.try_reserve_exact(overrides.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for range in overrides {
            if let Some(last) = coalesced.last_mut() {
                if last.end == range.start && last.permissions == range.permissions {
                    last.end = range.end;
                    continue;
                }
            }
            coalesced.push(range);
        }

        let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
        region.permission_overrides = coalesced;
        // A permission transition invalidates any in-flight exclusive monitor
        // reservation associated with this region.
        region.write_version += 1;
        Ok(())
    }

    /// Atomically set permissions and permanently lock one page-aligned range.
    ///
    /// Unlike calling protect() and lock_permissions() separately, this method
    /// stages both metadata vectors first and then commits them together. A
    /// failed allocation or validation leaves both permissions and locks
    /// unchanged.
    pub fn protect_and_lock(
        &mut self,
        address: u64,
        size: usize,
        permissions: Permissions,
    ) -> Result<(), MemoryError> {
        if size == 0
            || (!permissions.read && !permissions.write && !permissions.execute)
        {
            return Err(MemoryError::InvalidInput);
        }

        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = address.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        if address % PAGE_SIZE as u64 != 0 || size % PAGE_SIZE != 0 {
            return Err(MemoryError::UnalignedProtection);
        }

        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        if address < base || end > region.end {
            return Err(MemoryError::MissingMapping);
        }
        if region.thread_local_page {
            return Err(MemoryError::PermissionLocked);
        }
        if base % PAGE_SIZE as u64 != 0 {
            return Err(MemoryError::UnalignedProtection);
        }

        let start_offset = usize::try_from(address - base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        if end_offset > region.size
            || start_offset % PAGE_SIZE != 0
            || end_offset % PAGE_SIZE != 0
        {
            return Err(MemoryError::UnalignedProtection);
        }
        if region.permission_locks.iter().any(|locked| {
            locked.start < end_offset && start_offset < locked.end
        }) {
            return Err(MemoryError::PermissionLocked);
        }
        if region.write_version == u64::MAX {
            return Err(MemoryError::VersionExhausted);
        }

        let mut overrides = Vec::new();
        overrides.try_reserve_exact(region.permission_overrides.len().saturating_add(3))
            .map_err(|_| MemoryError::AllocationFailure)?;
        for existing in region.permission_overrides.iter().copied() {
            if existing.end <= start_offset || existing.start >= end_offset {
                overrides.push(existing);
                continue;
            }
            if existing.start < start_offset {
                overrides.push(PermissionRange {
                    start: existing.start,
                    end: start_offset,
                    permissions: existing.permissions,
                });
            }
            if existing.end > end_offset {
                overrides.push(PermissionRange {
                    start: end_offset,
                    end: existing.end,
                    permissions: existing.permissions,
                });
            }
        }
        if permissions != region.permissions {
            overrides.push(PermissionRange {
                start: start_offset,
                end: end_offset,
                permissions,
            });
        }
        overrides.sort_unstable_by_key(|range| range.start);
        let mut coalesced_overrides = Vec::<PermissionRange>::new();
        coalesced_overrides.try_reserve_exact(overrides.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for range in overrides {
            if let Some(last) = coalesced_overrides.last_mut() {
                if last.end == range.start && last.permissions == range.permissions {
                    last.end = range.end;
                    continue;
                }
            }
            coalesced_overrides.push(range);
        }

        let mut locks = Vec::new();
        locks.try_reserve_exact(region.permission_locks.len().saturating_add(1))
            .map_err(|_| MemoryError::AllocationFailure)?;
        locks.extend(region.permission_locks.iter().copied());
        locks.push(LockedRange { start: start_offset, end: end_offset });
        locks.sort_unstable_by_key(|range| range.start);
        let mut coalesced_locks = Vec::<LockedRange>::new();
        coalesced_locks.try_reserve_exact(locks.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for range in locks {
            if let Some(last) = coalesced_locks.last_mut() {
                if range.start <= last.end {
                    last.end = last.end.max(range.end);
                    continue;
                }
            }
            coalesced_locks.push(range);
        }

        let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
        region.permission_overrides = coalesced_overrides;
        region.permission_locks = coalesced_locks;
        // The atomic permission transition invalidates all exclusive reservations.
        region.write_version += 1;
        Ok(())
    }

    /// Lock the current permissions of a page-aligned mapped subrange.
    ///
    /// A locked range keeps its effective permissions but cannot be changed
    /// by a later `protect` call. Lock metadata is sparse and is staged before
    /// the region is mutated. Unmapping the entire region remains available so
    /// a failed enclosing loader transaction can roll back its mappings.
    pub fn lock_permissions(
        &mut self,
        address: u64,
        size: usize,
    ) -> Result<(), MemoryError> {
        if size == 0 {
            return Err(MemoryError::InvalidInput);
        }

        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = address.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        if address % PAGE_SIZE as u64 != 0 || size % PAGE_SIZE != 0 {
            return Err(MemoryError::UnalignedProtection);
        }

        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        if address < base || end > region.end {
            return Err(MemoryError::MissingMapping);
        }
        if region.thread_local_page {
            return Err(MemoryError::PermissionLocked);
        }
        if base % PAGE_SIZE as u64 != 0 {
            return Err(MemoryError::UnalignedProtection);
        }

        let start_offset = usize::try_from(address - base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        if end_offset > region.size
            || start_offset % PAGE_SIZE != 0
            || end_offset % PAGE_SIZE != 0
        {
            return Err(MemoryError::UnalignedProtection);
        }

        let mut ranges = Vec::new();
        ranges.try_reserve_exact(region.permission_locks.len().saturating_add(1))
            .map_err(|_| MemoryError::AllocationFailure)?;
        ranges.extend(region.permission_locks.iter().copied());
        ranges.push(LockedRange { start: start_offset, end: end_offset });
        ranges.sort_unstable_by_key(|range| range.start);

        let mut coalesced = Vec::<LockedRange>::new();
        coalesced.try_reserve_exact(ranges.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for range in ranges {
            if let Some(last) = coalesced.last_mut() {
                if range.start <= last.end {
                    last.end = last.end.max(range.end);
                    continue;
                }
            }
            coalesced.push(range);
        }

        let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
        region.permission_locks = coalesced;
        Ok(())
    }

    pub fn unmap(&mut self, base: u64) -> Result<(), MemoryError> {
        let current_region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if current_region.thread_local_page {
            return Err(MemoryError::PermissionLocked);
        }
        let region_end = current_region.end;
        let region_generation = current_region.mapping_generation;
        if self.device_mappings.iter().any(|mapping| {
            mapping.region.base == base
                && mapping.region.generation == region_generation
                && mapping.start < region_end
                && base < mapping.end
        }) {
            return Err(MemoryError::DeviceMappingBusy);
        }
        let region = self.regions.remove(&base).ok_or(MemoryError::MissingMapping)?;
        self.mapped_bytes = self.mapped_bytes.saturating_sub(region.end - base);
        let mut released_pages = 0u64;
        for slot in region.pages {
            // The last virtual mapping owns release of the backing page.
            if FallibleShared::strong_count(&slot) == 1 {
                let page = slot.write().unwrap_or_else(|error| error.into_inner()).take();
                if let Some(page) = page {
                    released_pages = released_pages.saturating_add(1);
                    self.release_backing_page(page);
                }
            }
        }
        self.committed_bytes = self.committed_bytes.saturating_sub(
            released_pages.saturating_mul(PAGE_SIZE as u64),
        );
        Ok(())
    }

    /// SVC 0x52 is restricted to a destination created by SVC 0x51.
    pub fn unmap_transfer_memory_alias(
        &mut self,
        base: u64,
        size: usize,
    ) -> Result<(), MemoryError> {
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if !region.shared_alias || region.size != size {
            return Err(MemoryError::InvalidInput);
        }
        self.unmap(base)
    }

    fn range_regions(
        &self,
        address: u64,
        size: usize,
        require_read: bool,
        require_write: bool,
        require_execute: bool,
    ) -> Result<Vec<(u64, usize, usize)>, MemoryError> {
        if size == 0 { return Err(MemoryError::InvalidInput); }
        let end = address.checked_add(u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?)
            .ok_or(MemoryError::AddressOverflow)?;
        let mut cursor = address;
        let mut result = Vec::new();
        while cursor < end {
            let (&base, region) = self.regions.range(..=cursor).next_back()
                .ok_or(MemoryError::MissingMapping)?;
            if cursor < base || cursor >= region.end {
                return Err(MemoryError::MissingMapping);
            }
            let chunk_end = end.min(region.end);
            while cursor < chunk_end {
                let start_offset = usize::try_from(cursor - base)
                    .map_err(|_| MemoryError::AddressOverflow)?;

                let mut active_permissions = region.permissions;
                let mut permission_end = region.size;
                for override_range in &region.permission_overrides {
                    if start_offset < override_range.start {
                        permission_end = override_range.start;
                        break;
                    }
                    if start_offset < override_range.end {
                        active_permissions = override_range.permissions;
                        permission_end = override_range.end;
                        break;
                    }
                }

                if (require_read && !active_permissions.read)
                    || (require_write && !active_permissions.write)
                    || (require_execute && !active_permissions.execute)
                {
                    return Err(MemoryError::PermissionDenied);
                }

                let permission_end_address = base
                    .checked_add(permission_end as u64)
                    .ok_or(MemoryError::AddressOverflow)?;
                let span_end = chunk_end.min(permission_end_address);
                if span_end <= cursor {
                    return Err(MemoryError::InvalidInput);
                }
                let chunk_size = usize::try_from(span_end - cursor)
                    .map_err(|_| MemoryError::AddressOverflow)?;
                if region.thread_local_page {
                    let page = self.thread_local_pages.iter()
                        .find(|page| page.base == base)
                        .ok_or(MemoryError::MissingMapping)?;
                    let first_slot = start_offset / THREAD_LOCAL_REGION_SIZE;
                    let last_slot = (start_offset + chunk_size - 1) / THREAD_LOCAL_REGION_SIZE;
                    if last_slot >= THREAD_LOCAL_REGIONS_PER_PAGE
                        || page.used[first_slot..=last_slot].iter().any(|used| !*used)
                    {
                        return Err(MemoryError::MissingMapping);
                    }
                }
                result.try_reserve(1).map_err(|_| MemoryError::AllocationFailure)?;
                result.push((base, start_offset, chunk_size));
                cursor = span_end;
            }
        }
        Ok(result)
    }

    /// Fast path for the overwhelmingly common CPU access that stays inside
    /// one mapping and one permission span. Returning None delegates unusual
    /// cross-region or permission-split cases to the fully general validator.
    fn single_span_region(
        &self,
        address: u64,
        size: usize,
        require_read: bool,
        require_write: bool,
        require_execute: bool,
    ) -> Result<Option<(u64, usize)>, MemoryError> {
        if size == 0 {
            return Err(MemoryError::InvalidInput);
        }
        let end = address.checked_add(
            u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?,
        ).ok_or(MemoryError::AddressOverflow)?;
        let Some((&base, region)) = self.regions.range(..=address).next_back() else {
            return Ok(None);
        };
        if address < base || end > region.end {
            return Ok(None);
        }
        let start_offset = usize::try_from(address - base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;

        let mut active_permissions = region.permissions;
        let mut permission_end = region.size;
        for override_range in &region.permission_overrides {
            if start_offset < override_range.start {
                permission_end = override_range.start;
                break;
            }
            if start_offset < override_range.end {
                active_permissions = override_range.permissions;
                permission_end = override_range.end;
                break;
            }
        }
        if (require_read && !active_permissions.read)
            || (require_write && !active_permissions.write)
            || (require_execute && !active_permissions.execute)
        {
            return Err(MemoryError::PermissionDenied);
        }
        if end_offset > permission_end {
            return Ok(None);
        }

        if region.thread_local_page {
            let page = self.thread_local_pages.iter()
                .find(|page| page.base == base)
                .ok_or(MemoryError::MissingMapping)?;
            let first_slot = start_offset / THREAD_LOCAL_REGION_SIZE;
            let last_slot = (end_offset - 1) / THREAD_LOCAL_REGION_SIZE;
            if last_slot >= THREAD_LOCAL_REGIONS_PER_PAGE
                || page.used[first_slot..=last_slot].iter().any(|used| !*used)
            {
                return Err(MemoryError::MissingMapping);
            }
        }
        Ok(Some((base, start_offset)))
    }

    /// Copy into an already-committed range without constructing span, page or
    /// staging vectors. Returns false when any backing page is still sparse so
    /// the caller can fall back to the transactional page-fault path.
    fn write_existing_region_range(
        &mut self,
        base: u64,
        region_offset: usize,
        input: &[u8],
    ) -> Result<bool, MemoryError> {
        if input.is_empty() {
            return Err(MemoryError::InvalidInput);
        }
        let end = region_offset.checked_add(input.len())
            .ok_or(MemoryError::AddressOverflow)?;
        let first_page = region_offset / PAGE_SIZE;
        let last_page = (end - 1) / PAGE_SIZE;

        // The common case is an ordinary, uniquely owned mapping. Do not
        // allocate alias bookkeeping or scan the entire VMA tree for it.
        let mut shared_page_ids = Vec::<usize>::new();
        shared_page_ids.try_reserve_exact(last_page - first_page + 1)
            .map_err(|_| MemoryError::AllocationFailure)?;
        {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            for index in first_page..=last_page {
                let slot = region.pages.get(index).ok_or(MemoryError::MissingMapping)?;
                self.ensure_gpu_write_slot_available(slot)?;
                if slot.read().unwrap_or_else(|error| error.into_inner()).is_none() {
                    return Ok(false);
                }
                if FallibleShared::strong_count(slot) > 1 {
                    shared_page_ids.push(FallibleShared::as_ptr(slot) as usize);
                }
            }
        }
        shared_page_ids.sort_unstable();
        shared_page_ids.dedup();

        let mut affected = Vec::<u64>::new();
        if !shared_page_ids.is_empty() {
            affected.try_reserve_exact(self.regions.len())
                .map_err(|_| MemoryError::AllocationFailure)?;
            for (region_base, region) in self.regions.iter() {
                if region.pages.iter().any(|slot| {
                    shared_page_ids.binary_search(&(FallibleShared::as_ptr(slot) as usize)).is_ok()
                }) {
                    if region.write_version == u64::MAX {
                        return Err(MemoryError::VersionExhausted);
                    }
                    affected.push(*region_base);
                }
            }
        } else if self.regions.get(&base)
            .ok_or(MemoryError::MissingMapping)?.write_version == u64::MAX
        {
            return Err(MemoryError::VersionExhausted);
        }

        {
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            let mut cursor = region_offset;
            let mut input_offset = 0usize;
            let mut remaining = input.len();
            while remaining != 0 {
                let page_index = cursor / PAGE_SIZE;
                let page_offset = cursor % PAGE_SIZE;
                let chunk = remaining.min(PAGE_SIZE - page_offset);
                let slot = region.pages.get(page_index).ok_or(MemoryError::MissingMapping)?;
                let mut guard = slot.write().unwrap_or_else(|error| error.into_inner());
                let page = guard.as_mut().ok_or(MemoryError::MissingMapping)?;
                page[page_offset..page_offset + chunk]
                    .copy_from_slice(&input[input_offset..input_offset + chunk]);
                cursor += chunk;
                input_offset += chunk;
                remaining -= chunk;
            }
            if affected.is_empty() {
                region.write_version += 1;
            }
        }
        // Shared aliases all observe the same bytes, so invalidate each
        // region-scoped revision after the writes have completed.
        for region_base in affected {
            self.regions.get_mut(&region_base)
                .ok_or(MemoryError::MissingMapping)?.write_version += 1;
        }
        Ok(true)
    }


    fn copy_region_range(
        &self,
        base: u64,
        region_offset: usize,
        output: &mut [u8],
    ) -> Result<(), MemoryError> {
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        let mut cursor = region_offset;
        let mut output_offset = 0usize;
        let mut remaining = output.len();
        while remaining != 0 {
            let page_index = cursor / PAGE_SIZE;
            let page_offset = cursor % PAGE_SIZE;
            let chunk = remaining.min(PAGE_SIZE - page_offset);
            let destination = &mut output[output_offset..output_offset + chunk];
            let slot = region.pages.get(page_index).ok_or(MemoryError::MissingMapping)?;
            let guard = slot.read().unwrap_or_else(|error| error.into_inner());
            if let Some(page) = guard.as_ref() {
                destination.copy_from_slice(&page[page_offset..page_offset + chunk]);
            } else {
                destination.fill(0);
            }
            cursor += chunk;
            output_offset += chunk;
            remaining -= chunk;
        }
        Ok(())
    }

    fn copy_from_spans(
        &self,
        spans: &[(u64, usize, usize)],
        output: &mut [u8],
    ) -> Result<(), MemoryError> {
        let mut output_offset = 0usize;
        for (base, region_offset, mut remaining) in spans.iter().copied() {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            let mut cursor = region_offset;
            while remaining != 0 {
                let page_index = cursor / PAGE_SIZE;
                let page_offset = cursor % PAGE_SIZE;
                let chunk = remaining.min(PAGE_SIZE - page_offset);
                let destination = &mut output[output_offset..output_offset + chunk];
                let slot = region.pages.get(page_index).ok_or(MemoryError::MissingMapping)?;
                let guard = slot.read().unwrap_or_else(|error| error.into_inner());
                if let Some(page) = guard.as_ref() {
                    destination.copy_from_slice(&page[page_offset..page_offset + chunk]);
                } else {
                    destination.fill(0);
                }
                cursor += chunk;
                output_offset += chunk;
                remaining -= chunk;
            }
        }
        Ok(())
    }

    /// Allocate one native-layout 0x200-byte thread-local region. Eight slots
    /// share a committed 4 KiB page; page VAs are selected top-down from the
    /// same bounded host-runtime arena used by the native address-space layer.
    pub fn allocate_thread_local_region(&mut self) -> Result<u64, MemoryError> {
        for page_index in 0..self.thread_local_pages.len() {
            let page = self.thread_local_pages[page_index];
            let Some(slot) = page.used.iter().position(|used| !*used) else {
                continue;
            };
            let region = self.regions.get_mut(&page.base)
                .ok_or(MemoryError::MissingMapping)?;
            if !region.thread_local_page || region.size != PAGE_SIZE
                || region.pages.len() != 1
                || region.pages[0].read().unwrap_or_else(|error| error.into_inner()).is_none()
            {
                return Err(MemoryError::InvalidInput);
            }
            if region.write_version == u64::MAX {
                return Err(MemoryError::VersionExhausted);
            }
            let page_slot = region.pages.get(0).ok_or(MemoryError::MissingMapping)?;
            let mut backing_guard = page_slot.write().unwrap_or_else(|error| error.into_inner());
            let backing = backing_guard.as_mut().ok_or(MemoryError::MissingMapping)?;
            let offset = slot * THREAD_LOCAL_REGION_SIZE;
            backing[offset..offset + THREAD_LOCAL_REGION_SIZE].fill(0);
            region.write_version += 1;
            self.thread_local_pages[page_index].used[slot] = true;
            return Ok(page.base + offset as u64);
        }

        self.thread_local_pages.try_reserve(1)
            .map_err(|_| MemoryError::AllocationFailure)?;
        let page_base = self.find_thread_local_page()?;
        // Use a fixed stack buffer for this one-page initialization instead
        // of a temporary heap Vec; map_with_data owns the committed page.
        let zero_page = [0u8; PAGE_SIZE];
        self.map(page_base, PAGE_SIZE, Permissions::READ_WRITE, Some(&zero_page))?;
        let region = self.regions.get_mut(&page_base)
            .ok_or(MemoryError::MissingMapping)?;
        region.thread_local_page = true;
        let mut used = [false; THREAD_LOCAL_REGIONS_PER_PAGE];
        used[0] = true;
        self.thread_local_pages.push(ThreadLocalPage { base: page_base, used });
        Ok(page_base)
    }

    fn find_thread_local_page(&self) -> Result<u64, MemoryError> {
        let page_mask = !(PAGE_SIZE as u64 - 1);
        let mut candidate = THREAD_LOCAL_ARENA_TOP;
        loop {
            if candidate < THREAD_LOCAL_ARENA_FLOOR {
                return Err(MemoryError::BudgetExceeded);
            }
            let end = candidate.checked_add(PAGE_SIZE as u64)
                .ok_or(MemoryError::AddressOverflow)?;

            if let Some((&next_base, _)) = self.regions.range(candidate..).next() {
                if next_base < end {
                    if next_base < PAGE_SIZE as u64 {
                        return Err(MemoryError::AddressOverflow);
                    }
                    let next_candidate =
                        (next_base - PAGE_SIZE as u64) & page_mask;
                    if next_candidate >= candidate {
                        return Err(MemoryError::AddressOverflow);
                    }
                    candidate = next_candidate;
                    continue;
                }
            }

            if let Some((&previous_base, previous)) =
                self.regions.range(..candidate).next_back()
            {
                if previous.end > candidate {
                    if previous_base < PAGE_SIZE as u64 {
                        return Err(MemoryError::AddressOverflow);
                    }
                    let next_candidate =
                        (previous_base - PAGE_SIZE as u64) & page_mask;
                    if next_candidate >= candidate {
                        return Err(MemoryError::AddressOverflow);
                    }
                    candidate = next_candidate;
                    continue;
                }
            }
            return Ok(candidate);
        }
    }

    /// Zero and free one TLR. Its page is unmapped only when all eight slots
    /// have been released, matching the native page-granular backing model.
    pub fn release_thread_local_region(&mut self, address: u64) -> Result<(), MemoryError> {
        if address % THREAD_LOCAL_REGION_SIZE as u64 != 0 {
            return Err(MemoryError::InvalidInput);
        }
        let page_base = address & !(PAGE_SIZE as u64 - 1);
        let offset = usize::try_from(address - page_base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let slot = offset / THREAD_LOCAL_REGION_SIZE;
        if slot >= THREAD_LOCAL_REGIONS_PER_PAGE
            || offset % THREAD_LOCAL_REGION_SIZE != 0
        {
            return Err(MemoryError::InvalidInput);
        }

        let page_index = self.thread_local_pages.iter()
            .position(|page| page.base == page_base)
            .ok_or(MemoryError::MissingMapping)?;
        if !self.thread_local_pages[page_index].used[slot] {
            return Err(MemoryError::MissingMapping);
        }
        let region = self.regions.get_mut(&page_base)
            .ok_or(MemoryError::MissingMapping)?;
        if !region.thread_local_page || region.size != PAGE_SIZE
            || region.pages.len() != 1
                || region.pages[0].read().unwrap_or_else(|error| error.into_inner()).is_none()
        {
            return Err(MemoryError::InvalidInput);
        }
        if region.write_version == u64::MAX {
            return Err(MemoryError::VersionExhausted);
        }
        let page_slot = region.pages.get(0).ok_or(MemoryError::MissingMapping)?;
        let mut backing_guard = page_slot.write().unwrap_or_else(|error| error.into_inner());
        let backing = backing_guard.as_mut().ok_or(MemoryError::MissingMapping)?;
        backing[offset..offset + THREAD_LOCAL_REGION_SIZE].fill(0);
        region.write_version += 1;
        drop(backing_guard);
        self.thread_local_pages[page_index].used[slot] = false;

        if self.thread_local_pages[page_index].used.iter().all(|used| !*used) {
            let region = self.regions.remove(&page_base)
                .ok_or(MemoryError::MissingMapping)?;
            self.mapped_bytes = self.mapped_bytes.saturating_sub(region.end - page_base);
            let mut released_pages = 0u64;
            for slot in region.pages {
                if FallibleShared::strong_count(&slot) == 1 {
                    let page = slot.write().unwrap_or_else(|error| error.into_inner()).take();
                    if let Some(page) = page {
                        released_pages = released_pages.saturating_add(1);
                        self.release_backing_page(page);
                    }
                }
            }
            self.committed_bytes = self.committed_bytes.saturating_sub(
                released_pages.saturating_mul(PAGE_SIZE as u64),
            );
            self.thread_local_pages.remove(page_index);
        }
        Ok(())
    }

    pub fn thread_local_region_count(&self) -> usize {
        self.thread_local_pages.iter()
            .map(|page| page.used.iter().filter(|used| **used).count())
            .sum()
    }



    /// Register a guest CPU range that is currently exported into the Tegra
    /// device address space. Unmap is blocked until the matching GPU mapping
    /// is retired. The returned physical-page pins cover pages already committed.
    pub(crate) fn register_device_mapping(
        &mut self,
        address: u64,
        size: usize,
    ) -> Result<(u64, Vec<PhysicalPageReferenceLease>), MemoryError> {
        if size == 0 || address == 0 {
            return Err(MemoryError::InvalidInput);
        }
        let identity = self.mapped_region_identity(address, size)?;
        let end = address.checked_add(size as u64).ok_or(MemoryError::AddressOverflow)?;
        if self.next_device_mapping_id == 0 {
            return Err(MemoryError::StaleDeviceMapping);
        }
        self.device_mappings.try_reserve(1)
            .map_err(|_| MemoryError::AllocationFailure)?;
        let pins = self.retain_physical_range(
            address,
            size,
            PhysicalReferenceKind::DeviceMapping,
        )?;
        let id = self.next_device_mapping_id;
        self.next_device_mapping_id = id.checked_add(1).unwrap_or(0);
        self.device_mappings.push(GuestDeviceMappingRecord {
            id,
            region: identity,
            start: address,
            end,
        });
        Ok((id, pins))
    }

    pub(crate) fn release_device_mapping(&mut self, id: u64) -> Result<(), MemoryError> {
        let index = self.device_mappings.iter().position(|mapping| mapping.id == id)
            .ok_or(MemoryError::StaleDeviceMapping)?;
        self.device_mappings.remove(index);
        Ok(())
    }

    pub(crate) fn active_device_mapping_count(&self) -> usize {
        self.device_mappings.len()
    }

    /// Retain guest backing slots and committed physical pages for one GPU
    /// submission. The slot references preserve host bytes across CPU unmap.
    /// If the GPU may write the resource, CPU writes to these slots and any
    /// shared aliases are rejected until the submission pin is retired.
    pub(crate) fn retain_gpu_submission_range(
        &mut self,
        address: u64,
        size: usize,
        blocks_cpu_writes: bool,
    ) -> Result<u64, MemoryError> {
        if address == 0 || size == 0 {
            return Err(MemoryError::InvalidInput);
        }
        if self.next_gpu_submission_pin_id == 0 {
            return Err(MemoryError::GpuSubmissionIdExhausted);
        }

        let spans = self.range_regions(address, size, false, false, false)?;
        let maximum_slots = spans.iter().try_fold(0usize, |total, (_, offset, len)| {
            let first = *offset / PAGE_SIZE;
            let last = offset.checked_add(*len - 1)
                .ok_or(MemoryError::AddressOverflow)? / PAGE_SIZE;
            total.checked_add(last - first + 1)
                .ok_or(MemoryError::AllocationFailure)
        })?;

        let mut page_slots = Vec::new();
        page_slots.try_reserve_exact(maximum_slots)
            .map_err(|_| MemoryError::AllocationFailure)?;
        let mut physical_pages = Vec::new();

        for (base, region_offset, len) in spans {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            let first = region_offset / PAGE_SIZE;
            let last = region_offset.checked_add(len - 1)
                .ok_or(MemoryError::AddressOverflow)? / PAGE_SIZE;
            for page_index in first..=last {
                page_slots.push(
                    region.pages.get(page_index)
                        .ok_or(MemoryError::MissingMapping)?.clone(),
                );
            }

            let guest_address = base.checked_add(region_offset as u64)
                .ok_or(MemoryError::AddressOverflow)?;
            let mut retained = self.retain_physical_range(
                guest_address,
                len,
                PhysicalReferenceKind::GpuSubmission,
            )?;
            physical_pages.try_reserve(retained.len())
                .map_err(|_| MemoryError::AllocationFailure)?;
            physical_pages.append(&mut retained);
        }

        self.gpu_submission_pins.try_reserve(1)
            .map_err(|_| MemoryError::AllocationFailure)?;
        let id = self.next_gpu_submission_pin_id;
        self.next_gpu_submission_pin_id = id.checked_add(1).unwrap_or(0);
        // Multiple NvGPU mappings in one submission may alias the same
        // backing slots. Deduplicate slot owners so final retirement can
        // account for and recycle each committed host page exactly once.
        page_slots.sort_unstable_by_key(|slot| FallibleShared::as_ptr(slot) as usize);
        page_slots.dedup_by(|left, right| {
            FallibleShared::as_ptr(left) == FallibleShared::as_ptr(right)
        });
        self.gpu_submission_pins.push(GuestGpuSubmissionPin {
            id,
            page_slots,
            _physical_pages: physical_pages,
            blocks_cpu_writes,
        });
        Ok(id)
    }

    /// Retire this submission's guest backing slots and PFN references.
    /// The caller must first observe the real Vulkan completion fence or a
    /// successful device-idle boundary.
    pub(crate) fn release_gpu_submission_range(&mut self, id: u64) -> bool {
        let Some(index) = self.gpu_submission_pins.iter().position(|pin| pin.id == id) else {
            return false;
        };
        let pin = self.gpu_submission_pins.remove(index);
        let mut released_pages = 0u64;
        // If the guest VMA was already unmapped, this pin may now be the last
        // owner of one or more slots. Recycle those backing pages here and
        // reconcile GuestMemory's committed-byte accounting before dropping
        // the final slot owner. Slots still owned by a VMA/alias are left alone;
        // their ordinary unmap path will reclaim them later.
        for slot in &pin.page_slots {
            if FallibleShared::strong_count(slot) == 1 {
                let page = slot.write()
                    .unwrap_or_else(|error| error.into_inner()).take();
                if let Some(page) = page {
                    self.release_backing_page(page);
                    released_pages = released_pages.saturating_add(1);
                }
            }
        }
        self.committed_bytes = self.committed_bytes.saturating_sub(
            released_pages.saturating_mul(PAGE_SIZE as u64),
        );
        drop(pin);
        true
    }

    pub(crate) fn active_gpu_submission_pin_count(&self) -> usize {
        self.gpu_submission_pins.len()
    }

    fn ensure_gpu_write_slot_available(
        &self,
        slot: &GuestBackingSlot,
    ) -> Result<(), MemoryError> {
        let identity = FallibleShared::as_ptr(slot) as usize;
        if self.gpu_submission_pins.iter().any(|pin| {
            pin.blocks_cpu_writes && pin.page_slots.iter().any(|page| {
                FallibleShared::as_ptr(page) as usize == identity
            })
        }) {
            return Err(MemoryError::GpuWriteBusy);
        }
        Ok(())
    }

    /// Retain DeviceMapping references for committed physical pages in a
    /// page-aligned guest range. Uncommitted sparse pages remain zero-backed.
    pub(crate) fn retain_physical_range(
        &self,
        address: u64,
        size: usize,
        kind: PhysicalReferenceKind,
    ) -> Result<Vec<PhysicalPageReferenceLease>, MemoryError> {
        if size == 0 || address == 0 {
            return Err(MemoryError::InvalidInput);
        }
        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let offset = usize::try_from(address - base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let end = offset.checked_add(size).ok_or(MemoryError::AddressOverflow)?;
        if address < base || end > region.size {
            return Err(MemoryError::MissingMapping);
        }
        // NVGPU mappings can begin/end inside a guest page. Pin every backing
        // page intersecting the byte interval, without widening the guest VA
        // mapping guard itself.
        let first_page = offset / PAGE_SIZE;
        let last_page = end.checked_add(PAGE_SIZE - 1)
            .ok_or(MemoryError::AddressOverflow)? / PAGE_SIZE;
        let page_count = last_page.checked_sub(first_page)
            .ok_or(MemoryError::AddressOverflow)?;
        let slots = region.pages.get(first_page..last_page)
            .ok_or(MemoryError::MissingMapping)?;
        let mut retained = Vec::new();
        retained.try_reserve_exact(page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        for slot in slots {
            let page = slot.read().unwrap_or_else(|error| error.into_inner());
            if let Some(physical) = page.as_ref().and_then(|backing| backing._physical.as_ref()) {
                retained.push(physical.retain(kind).map_err(map_physical_error)?);
            }
        }
        Ok(retained)
    }


    /// Check execute permission without fetching or mutating guest bytes.
    pub fn validate_execute(&self, address: u64, length: usize) -> bool {
        match self.single_span_region(address, length, false, false, true) {
            Ok(Some(_)) => true,
            Ok(None) => self.range_regions(address, length, false, false, true).is_ok(),
            Err(_) => false,
        }
    }

    /// Check read permission without copying bytes or committing backing pages.
    pub fn validate_read(&self, address: u64, length: usize) -> bool {
        match self.single_span_region(address, length, true, false, false) {
            Ok(Some(_)) => true,
            Ok(None) => self.range_regions(address, length, true, false, false).is_ok(),
            Err(_) => false,
        }
    }

    /// Check write permission without committing backing pages or mutating bytes.
    pub fn validate_write(&self, address: u64, length: usize) -> bool {
        match self.single_span_region(address, length, false, true, false) {
            Ok(Some(_)) => true,
            Ok(None) => self.range_regions(address, length, false, true, false).is_ok(),
            Err(_) => false,
        }
    }

    /// Return the immutable identity of a mapped logical GuestMemory range
    /// without requiring the range to be currently readable or writable.
    /// This is required for transfer memory whose local permission can be
    /// Perm_None while a service owns the duplicated handle.
    pub fn mapped_region_identity(
        &self,
        address: u64,
        length: usize,
    ) -> Result<GuestMemoryRegionIdentity, MemoryError> {
        let base = if let Some((base, _)) =
            self.single_span_region(address, length, false, false, false)?
        {
            base
        } else {
            let spans = self.range_regions(address, length, false, false, false)?;
            let base = spans.first().map(|span| span.0).ok_or(MemoryError::MissingMapping)?;
            if spans.iter().any(|span| span.0 != base) {
                return Err(MemoryError::InvalidInput);
            }
            base
        };
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if region.mapping_generation == 0 {
            return Err(MemoryError::MappingGenerationExhausted);
        }
        Ok(GuestMemoryRegionIdentity {
            base,
            generation: region.mapping_generation,
        })
    }

    /// Return the immutable identity of one readable logical GuestMemory region.
    ///
    /// A range must be fully contained by exactly one region. The generation
    /// changes whenever a region is unmapped and a new region reuses its base.
    pub fn region_identity(
        &self,
        address: u64,
        length: usize,
    ) -> Result<GuestMemoryRegionIdentity, MemoryError> {
        let base = if let Some((base, _)) =
            self.single_span_region(address, length, true, false, false)?
        {
            base
        } else {
            let spans = self.range_regions(address, length, true, false, false)?;
            let base = spans.first().map(|span| span.0).ok_or(MemoryError::MissingMapping)?;
            if spans.iter().any(|span| span.0 != base) {
                return Err(MemoryError::InvalidInput);
            }
            base
        };
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if region.mapping_generation == 0 {
            return Err(MemoryError::MappingGenerationExhausted);
        }
        Ok(GuestMemoryRegionIdentity {
            base,
            generation: region.mapping_generation,
        })
    }

    /// Read a snapshot only when the CPU virtual range still belongs to the
    /// exact logical mapping captured by the GPU memory-object registration.
    pub fn read_with_revision_in_region(
        &self,
        expected: GuestMemoryRegionIdentity,
        address: u64,
        output: &mut [u8],
    ) -> Result<u64, MemoryError> {
        if self.region_identity(address, output.len())? != expected {
            return Err(MemoryError::StaleMappingIdentity);
        }
        self.read_with_revision(address, output)
    }

    /// Query a revision only when the CPU virtual range still belongs to the
    /// exact logical mapping captured by the GPU memory-object registration.
    pub fn read_revision_in_region(
        &self,
        expected: GuestMemoryRegionIdentity,
        address: u64,
        length: usize,
    ) -> Result<u64, MemoryError> {
        if self.region_identity(address, length)? != expected {
            return Err(MemoryError::StaleMappingIdentity);
        }
        self.read_revision(address, length)
    }

    pub fn read(&self, address: u64, output: &mut [u8]) -> Result<(), MemoryError> {
        if let Some((base, region_offset)) =
            self.single_span_region(address, output.len(), true, false, false)?
        {
            return self.copy_region_range(base, region_offset, output);
        }
        let spans = self.range_regions(address, output.len(), true, false, false)?;
        self.copy_from_spans(&spans, output)
    }

    /// Kernel-side copy-out from a mapped guest buffer.
    ///
    /// Unlike GuestMemory::read, this operation does not require guest read
    /// permission. It is reserved for IPC marshalling after a server writes
    /// into a Receive/ReceiveList staging buffer: guest access remains governed
    /// by the mapping's write-only permission, while the kernel may collect the
    /// bytes for copy-back to the client.
    pub(crate) fn read_kernel(
        &self,
        address: u64,
        output: &mut [u8],
    ) -> Result<(), MemoryError> {
        if let Some((base, region_offset)) =
            self.single_span_region(address, output.len(), false, false, false)?
        {
            return self.copy_region_range(base, region_offset, output);
        }
        let spans = self.range_regions(address, output.len(), false, false, false)?;
        self.copy_from_spans(&spans, output)
    }

    /// Read a GPU-upload snapshot and return its region-scoped write revision.
    ///
    /// A snapshot must lie within one logical region so its revision identifies
    /// every byte in the range. Permission-split spans within that same region
    /// are supported. The caller receives a stable revision for the exact bytes
    /// copied by this call.
    pub fn read_with_revision(
        &self,
        address: u64,
        output: &mut [u8],
    ) -> Result<u64, MemoryError> {
        if output.is_empty() {
            return Err(MemoryError::InvalidInput);
        }
        if let Some((base, region_offset)) =
            self.single_span_region(address, output.len(), true, false, false)?
        {
            let revision = self.regions.get(&base)
                .ok_or(MemoryError::MissingMapping)?.write_version;
            if revision == 0 {
                return Err(MemoryError::VersionExhausted);
            }
            self.copy_region_range(base, region_offset, output)?;
            return Ok(revision);
        }
        let spans = self.range_regions(address, output.len(), true, false, false)?;
        let region_base = spans.first()
            .map(|span| span.0)
            .ok_or(MemoryError::MissingMapping)?;
        if spans.iter().any(|span| span.0 != region_base) {
            return Err(MemoryError::InvalidInput);
        }
        let revision = self.regions.get(&region_base)
            .ok_or(MemoryError::MissingMapping)?
            .write_version;
        if revision == 0 {
            return Err(MemoryError::VersionExhausted);
        }
        self.copy_from_spans(&spans, output)?;
        Ok(revision)
    }

    /// Return the current revision for a readable range without allocating or
    /// copying the underlying bytes. Ranges crossing logical regions are refused.
    pub fn read_revision(
        &self,
        address: u64,
        length: usize,
    ) -> Result<u64, MemoryError> {
        if length == 0 {
            return Err(MemoryError::InvalidInput);
        }
        if let Some((base, _)) =
            self.single_span_region(address, length, true, false, false)?
        {
            let revision = self.regions.get(&base)
                .ok_or(MemoryError::MissingMapping)?.write_version;
            return if revision == 0 {
                Err(MemoryError::VersionExhausted)
            } else {
                Ok(revision)
            };
        }
        let spans = self.range_regions(address, length, true, false, false)?;
        let region_base = spans.first()
            .map(|span| span.0)
            .ok_or(MemoryError::MissingMapping)?;
        if spans.iter().any(|span| span.0 != region_base) {
            return Err(MemoryError::InvalidInput);
        }
        let revision = self.regions.get(&region_base)
            .ok_or(MemoryError::MissingMapping)?
            .write_version;
        if revision == 0 {
            return Err(MemoryError::VersionExhausted);
        }
        Ok(revision)
    }

    pub fn write(&mut self, address: u64, input: &[u8]) -> Result<(), MemoryError> {
        if let Some((base, region_offset)) =
            self.single_span_region(address, input.len(), false, true, false)?
        {
            if self.write_existing_region_range(base, region_offset, input)? {
                return Ok(());
            }
        }
        let spans = self.range_regions(address, input.len(), false, true, false)?;
        self.write_spans(spans, input)
    }

    /// Atomically write a bounded collection of guest ranges.
    ///
    /// All ranges are validated and all newly required backing pages are
    /// reserved before the first byte is changed. This is used by IPC reply
    /// copy-back so one allocation failure cannot leave only some output
    /// descriptors updated in the client process.
    pub(crate) fn write_batch_atomic(
        &mut self,
        writes: &[(u64, &[u8])],
    ) -> Result<(), MemoryError> {
        let mut total_len = 0usize;
        for (_, input) in writes {
            if !input.is_empty() {
                total_len = total_len.checked_add(input.len())
                    .ok_or(MemoryError::AllocationFailure)?;
            }
        }
        if total_len == 0 {
            return Ok(());
        }

        let mut batch_spans = Vec::<(u64, usize, usize)>::new();
        let mut batch_input = Vec::<u8>::new();
        batch_input.try_reserve_exact(total_len)
            .map_err(|_| MemoryError::AllocationFailure)?;

        for (address, input) in writes {
            if input.is_empty() {
                continue;
            }
            let spans = self.range_regions(*address, input.len(), false, true, false)?;
            batch_spans.try_reserve(spans.len())
                .map_err(|_| MemoryError::AllocationFailure)?;
            batch_spans.extend(spans);
            batch_input.extend_from_slice(input);
        }

        self.write_spans(batch_spans, &batch_input)
    }

    /// Initializes mapped bytes from trusted loader code without granting guest
    /// write permission. This is crate-private so guest execution cannot use it
    /// to bypass W^X or other region permissions.
    pub(crate) fn initialize(
        &mut self,
        address: u64,
        input: &[u8],
    ) -> Result<(), MemoryError> {
        let spans = self.range_regions(address, input.len(), false, false, false)?;
        self.write_spans(spans, input)
    }

    fn write_spans(
        &mut self,
        spans: Vec<(u64, usize, usize)>,
        input: &[u8],
    ) -> Result<(), MemoryError> {
        // Reject all guest CPU writes before allocating or mutating backing pages.
        for (base, region_offset, len) in &spans {
            let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
            let first = *region_offset / PAGE_SIZE;
            let last = (*region_offset + *len - 1) / PAGE_SIZE;
            for page_index in first..=last {
                let slot = region.pages.get(page_index).ok_or(MemoryError::MissingMapping)?;
                self.ensure_gpu_write_slot_available(slot)?;
            }
        }

        let mut maximum_touched_pages = 0usize;
        for (_, region_offset, len) in &spans {
            let first = *region_offset / PAGE_SIZE;
            let last = (*region_offset + *len - 1) / PAGE_SIZE;
            maximum_touched_pages = maximum_touched_pages.checked_add(last - first + 1)
                .ok_or(MemoryError::AllocationFailure)?;
        }
        let mut touched_page_ids = Vec::<usize>::new();
        touched_page_ids.try_reserve_exact(maximum_touched_pages)
            .map_err(|_| MemoryError::AllocationFailure)?;
        let mut missing_slots = Vec::<(usize, GuestBackingSlot)>::new();
        missing_slots.try_reserve_exact(maximum_touched_pages)
            .map_err(|_| MemoryError::AllocationFailure)?;

        for (base, region_offset, len) in &spans {
            let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
            let first = *region_offset / PAGE_SIZE;
            let last = (*region_offset + *len - 1) / PAGE_SIZE;
            for page_index in first..=last {
                let slot = region.pages.get(page_index).ok_or(MemoryError::MissingMapping)?;
                let id = FallibleShared::as_ptr(slot) as usize;
                touched_page_ids.push(id);
                if slot.read().unwrap_or_else(|error| error.into_inner()).is_none() {
                    missing_slots.push((id, slot.clone()));
                }
            }
        }
        touched_page_ids.sort_unstable();
        touched_page_ids.dedup();
        missing_slots.sort_unstable_by_key(|(id, _)| *id);
        missing_slots.dedup_by_key(|(id, _)| *id);

        let mut touched_regions = Vec::<u64>::new();
        touched_regions.try_reserve_exact(self.regions.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for (base, region) in self.regions.iter() {
            if region.pages.iter().any(|slot| {
                touched_page_ids.binary_search(&(FallibleShared::as_ptr(slot) as usize)).is_ok()
            }) {
                if region.write_version == u64::MAX {
                    return Err(MemoryError::VersionExhausted);
                }
                touched_regions.push(*base);
            }
        }

        let (new_committed, resident_after) =
            self.backing_after_commit(missing_slots.len())?;
        if resident_after > self.backing_budget_bytes {
            return Err(MemoryError::BackingBudgetExceeded);
        }

        let mut staged = Vec::<(GuestBackingSlot, GuestBackingPage)>::new();
        staged.try_reserve_exact(missing_slots.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for (_, slot) in missing_slots {
            match self.allocate_backing_page() {
                Ok(page) => staged.push((slot, page)),
                Err(error) => {
                    for (_, page) in staged.drain(..) {
                        self.release_backing_page(page);
                    }
                    return Err(error);
                }
            }
        }
        for (slot, page) in staged {
            let mut guard = slot.write().unwrap_or_else(|error| error.into_inner());
            if guard.is_none() {
                *guard = Some(page);
            } else {
                self.release_backing_page(page);
            }
        }

        let mut input_offset = 0usize;
        for (base, region_offset, mut remaining) in spans {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            let mut cursor = region_offset;
            while remaining != 0 {
                let page_index = cursor / PAGE_SIZE;
                let page_offset = cursor % PAGE_SIZE;
                let chunk = remaining.min(PAGE_SIZE - page_offset);
                let slot = region.pages.get(page_index).ok_or(MemoryError::MissingMapping)?;
                let mut guard = slot.write().unwrap_or_else(|error| error.into_inner());
                let page = guard.as_mut().ok_or(MemoryError::MissingMapping)?;
                page[page_offset..page_offset + chunk]
                    .copy_from_slice(&input[input_offset..input_offset + chunk]);
                cursor += chunk;
                input_offset += chunk;
                remaining -= chunk;
            }
        }
        for base in touched_regions {
            self.regions.get_mut(&base)
                .ok_or(MemoryError::MissingMapping)?.write_version += 1;
        }
        self.committed_bytes = new_committed;
        Ok(())
    }


    pub fn fetch_u32(&self, address: u64) -> Result<u32, MemoryError> {
        if address & 3 != 0 { return Err(MemoryError::InvalidInput); }
        let mut bytes = [0u8; 4];
        if let Some((base, region_offset)) =
            self.single_span_region(address, 4, false, false, true)?
        {
            self.copy_region_range(base, region_offset, &mut bytes)?;
            return Ok(u32::from_le_bytes(bytes));
        }
        let spans = self.range_regions(address, 4, false, false, true)?;
        if spans.len() != 1 { return Err(MemoryError::MissingMapping); }
        self.copy_from_spans(&spans, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    pub fn read_u64(&self, address: u64) -> Result<u64, MemoryError> {
        let mut bytes = [0u8; 8];
        self.read(address, &mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }
    pub fn write_u64(&mut self, address: u64, value: u64) -> Result<(), MemoryError> {
        self.write(address, &value.to_le_bytes())
    }

    pub fn load_exclusive_u64(&self, address: u64) -> Result<(u64, u64), MemoryError> {
        if address & 7 != 0 { return Err(MemoryError::InvalidInput); }
        let mut bytes = [0u8; 8];
        if let Some((base, region_offset)) =
            self.single_span_region(address, 8, true, false, false)?
        {
            self.copy_region_range(base, region_offset, &mut bytes)?;
            let version = self.regions.get(&base)
                .ok_or(MemoryError::MissingMapping)?.write_version;
            return Ok((u64::from_le_bytes(bytes), version));
        }
        let spans = self.range_regions(address, 8, true, false, false)?;
        if spans.len() != 1 { return Err(MemoryError::InvalidInput); }
        self.copy_from_spans(&spans, &mut bytes)?;
        let (base, _, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        Ok((u64::from_le_bytes(bytes), region.write_version))
    }

    pub fn store_exclusive_u64(
        &mut self,
        address: u64,
        expected_version: u64,
        value: u64,
    ) -> Result<bool, MemoryError> {
        if address & 7 != 0 { return Err(MemoryError::InvalidInput); }
        if let Some((base, region_offset)) =
            self.single_span_region(address, 8, false, true, false)?
        {
            let version = self.regions.get(&base)
                .ok_or(MemoryError::MissingMapping)?.write_version;
            if version != expected_version {
                return Ok(false);
            }
            if self.write_existing_region_range(base, region_offset, &value.to_le_bytes())? {
                return Ok(true);
            }
            self.write(address, &value.to_le_bytes())?;
            return Ok(true);
        }
        let spans = self.range_regions(address, 8, false, true, false)?;
        if spans.len() != 1 { return Err(MemoryError::InvalidInput); }
        let (base, _, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if region.write_version != expected_version { return Ok(false); }
        self.write(address, &value.to_le_bytes())?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_batch_atomic_preflights_all_ranges_before_mutating_any_bytes() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(
            0x20_000,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            None,
        ).unwrap();
        memory.map(
            0x30_000,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            None,
        ).unwrap();

        assert_eq!(
            memory.write_batch_atomic(&[
                (0x20_000, b"first-output".as_slice()),
                (0x40_000, b"unmapped-output".as_slice()),
            ]),
            Err(MemoryError::MissingMapping),
        );
        let mut first = [0xFF; 12];
        memory.read(0x20_000, &mut first).unwrap();
        assert_eq!(first, [0; 12]);
        assert_eq!(memory.committed_bytes(), 0);

        // A backing-budget failure in the combined reservation phase must
        // release every staged page and leave both ranges unchanged.
        memory.backing_budget_bytes = PAGE_SIZE as u64;
        assert_eq!(
            memory.write_batch_atomic(&[
                (0x20_000, b"first-output".as_slice()),
                (0x30_000, b"second-output".as_slice()),
            ]),
            Err(MemoryError::BackingBudgetExceeded),
        );
        assert_eq!(memory.committed_bytes(), 0);
        let mut second = [0xFF; 13];
        memory.read(0x30_000, &mut second).unwrap();
        assert_eq!(second, [0; 13]);

        memory.backing_budget_bytes = (PAGE_SIZE * 2) as u64;
        memory.write_batch_atomic(&[
            (0x20_000, b"first-output".as_slice()),
            (0x30_000, b"second-output".as_slice()),
        ]).unwrap();
        let mut first = [0u8; 12];
        memory.read(0x20_000, &mut first).unwrap();
        assert_eq!(&first, b"first-output");
        let mut second = [0u8; 13];
        memory.read(0x30_000, &mut second).unwrap();
        assert_eq!(&second, b"second-output");
        assert_eq!(memory.committed_bytes(), (PAGE_SIZE * 2) as u64);
    }

    #[test]
    fn ipc_staging_buffer_preserves_pointer_offset_and_copies_initial_bytes() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let initial = [0x10, 0x20, 0x30, 0x40, 0x50];
        let (address, identity, mapped_size) = memory.map_ipc_staging_buffer(
            0x12_345,
            initial.len(),
            Permissions::READ_WRITE,
            &initial,
        ).unwrap();
        assert_eq!(address % PAGE_SIZE as u64, 0x345);
        assert_eq!(mapped_size, PAGE_SIZE);
        assert_eq!(
            memory.mapped_region_identity(address, initial.len()).unwrap(),
            identity,
        );
        let mut readback = [0u8; 5];
        memory.read(address, &mut readback).unwrap();
        assert_eq!(readback, initial);

        memory.write(address + 2, &[0xAA, 0xBB]).unwrap();
        memory.read(address, &mut readback).unwrap();
        assert_eq!(readback, [0x10, 0x20, 0xAA, 0xBB, 0x50]);

        memory.unmap_ipc_staging_buffer(identity, mapped_size).unwrap();
        assert_eq!(
            memory.unmap_ipc_staging_buffer(identity, mapped_size),
            Err(MemoryError::MissingMapping),
        );
    }

    #[test]
    fn ipc_staging_mapping_enforces_direction_and_rejects_stale_unmap() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let (output_address, output_identity, output_size) = memory.map_ipc_staging_buffer(
            0x20_000,
            8,
            Permissions::WRITE,
            &[],
        ).unwrap();
        assert!(memory.validate_write(output_address, 8));
        assert!(!memory.validate_read(output_address, 8));
        memory.write(output_address, b"response").unwrap();
        let mut guest_read = [0u8; 8];
        assert!(memory.read(output_address, &mut guest_read).is_err());
        let mut kernel_read = [0u8; 8];
        memory.read_kernel(output_address, &mut kernel_read).unwrap();
        assert_eq!(&kernel_read, b"response");

        memory.unmap_ipc_staging_buffer(output_identity, output_size).unwrap();
        memory.map(
            output_identity.base,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            None,
        ).unwrap();
        assert_eq!(
            memory.unmap_ipc_staging_buffer(output_identity, output_size),
            Err(MemoryError::StaleMappingIdentity),
            "stale IPC lease must not unmap a replacement guest mapping",
        );
    }

    #[test]
    fn thread_local_regions_match_native_page_and_slot_layout() {
        let mut memory = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        let addresses: Vec<u64> = (0..THREAD_LOCAL_REGIONS_PER_PAGE)
            .map(|_| memory.allocate_thread_local_region().unwrap())
            .collect();
        assert_eq!(addresses[0], THREAD_LOCAL_ARENA_TOP);
        assert_eq!(addresses[7] - addresses[0], 7 * THREAD_LOCAL_REGION_SIZE as u64);
        assert_eq!(memory.thread_local_region_count(), 8);
        assert_eq!(memory.mapped_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.allocate_thread_local_region(), Err(MemoryError::BudgetExceeded));

        memory.release_thread_local_region(addresses[3]).unwrap();
        assert_eq!(memory.thread_local_region_count(), 7);
        let mut byte = [0u8; 1];
        assert_eq!(memory.read(addresses[3], &mut byte), Err(MemoryError::MissingMapping));
        assert_eq!(memory.write(addresses[3], &[0xFF]), Err(MemoryError::MissingMapping));
        let replacement = memory.allocate_thread_local_region().unwrap();
        assert_eq!(replacement, addresses[3]);
        assert_eq!(memory.thread_local_region_count(), 8);

        for address in addresses.into_iter().filter(|address| *address != replacement) {
            memory.release_thread_local_region(address).unwrap();
        }
        memory.release_thread_local_region(replacement).unwrap();
        assert_eq!(memory.thread_local_region_count(), 0);
        assert_eq!(memory.mapped_bytes(), 0);
        assert_eq!(memory.committed_bytes(), 0);
    }

    #[test]
    fn thread_local_regions_zero_data_on_release_and_reuse() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        let address = memory.allocate_thread_local_region().unwrap();
        memory.write_u64(address + 0x80, 0xAABB_CCDD_EEFF_0011).unwrap();
        memory.release_thread_local_region(address).unwrap();
        let reused = memory.allocate_thread_local_region().unwrap();
        assert_eq!(reused, address);
        assert_eq!(memory.read_u64(reused + 0x80).unwrap(), 0);
    }

    #[test]
    fn thread_local_allocator_skips_existing_guest_mappings() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 3) as u64).unwrap();
        memory.map(
            THREAD_LOCAL_ARENA_TOP,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            None,
        ).unwrap();
        let address = memory.allocate_thread_local_region().unwrap();
        assert_eq!(address, THREAD_LOCAL_ARENA_TOP - PAGE_SIZE as u64);
        assert_eq!(memory.mapped_bytes(), (PAGE_SIZE * 2) as u64);
    }

    #[test]
    fn thread_local_pages_reject_generic_unmap_and_protection() {
        let mut memory = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        let address = memory.allocate_thread_local_region().unwrap();
        let page_base = address & !(PAGE_SIZE as u64 - 1);
        assert_eq!(memory.unmap(page_base), Err(MemoryError::PermissionLocked));
        assert_eq!(
            memory.protect(page_base, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::PermissionLocked)
        );
        assert_eq!(
            memory.protect_and_lock(page_base, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::PermissionLocked)
        );
        assert_eq!(
            memory.lock_permissions(page_base, PAGE_SIZE),
            Err(MemoryError::PermissionLocked)
        );
        memory.release_thread_local_region(address).unwrap();
    }

    #[test]
    fn thread_local_release_rejects_invalid_and_duplicate_slots() {
        let mut memory = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        let address = memory.allocate_thread_local_region().unwrap();
        assert_eq!(
            memory.release_thread_local_region(address + 1),
            Err(MemoryError::InvalidInput)
        );
        memory.release_thread_local_region(address).unwrap();
        assert_eq!(
            memory.release_thread_local_region(address),
            Err(MemoryError::MissingMapping)
        );
    }

    #[test]
    fn protect_and_lock_applies_read_only_permissions_atomically() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x70000, PAGE_SIZE * 3, Permissions::READ_WRITE, None).unwrap();
        memory.write_u64(0x70000, 1).unwrap();
        memory.write_u64(0x71000, 2).unwrap();
        memory.write_u64(0x72000, 3).unwrap();
        let committed_before = memory.committed_bytes();

        memory.protect_and_lock(0x71000, PAGE_SIZE, Permissions::READ).unwrap();

        assert_eq!(memory.read_u64(0x71000).unwrap(), 2);
        assert_eq!(
            memory.write_u64(0x71000, 9),
            Err(MemoryError::PermissionDenied)
        );
        assert_eq!(
            memory.protect(0x71000, PAGE_SIZE, Permissions::READ_WRITE),
            Err(MemoryError::PermissionLocked)
        );
        assert_eq!(
            memory.protect_and_lock(0x71000, PAGE_SIZE, Permissions::READ_WRITE),
            Err(MemoryError::PermissionLocked)
        );

        // Neither adjacent page is accidentally protected or locked.
        memory.write_u64(0x70000, 4).unwrap();
        memory.write_u64(0x72000, 5).unwrap();
        assert_eq!(memory.committed_bytes(), committed_before);
    }

    #[test]
    fn protect_and_lock_rejects_invalid_ranges_without_partial_state() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x80000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();

        assert_eq!(
            memory.protect_and_lock(0x80001, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::UnalignedProtection)
        );
        assert_eq!(
            memory.protect_and_lock(0x80000, PAGE_SIZE * 3, Permissions::READ),
            Err(MemoryError::MissingMapping)
        );
        assert_eq!(
            memory.protect_and_lock(0x80000, PAGE_SIZE, Permissions::default()),
            Err(MemoryError::InvalidInput)
        );
        memory.write_u64(0x80000, 0x1234).unwrap();
        assert_eq!(memory.read_u64(0x80000).unwrap(), 0x1234);

        memory.protect_and_lock(0x80000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(memory.write_u64(0x80000, 0x5678), Err(MemoryError::PermissionDenied));
        memory.write_u64(0x81000, 0x9abc).unwrap();
    }

    #[test]
    fn locked_permissions_reject_later_protection_changes_transactionally() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x50000, PAGE_SIZE * 3, Permissions::READ_WRITE, None).unwrap();
        memory.write_u64(0x50000, 1).unwrap();
        memory.write_u64(0x51000, 2).unwrap();
        memory.write_u64(0x52000, 3).unwrap();

        memory.protect(0x51000, PAGE_SIZE, Permissions::READ).unwrap();
        memory.lock_permissions(0x51000, PAGE_SIZE).unwrap();

        assert_eq!(
            memory.protect(0x51000, PAGE_SIZE, Permissions::READ_WRITE),
            Err(MemoryError::PermissionLocked)
        );
        assert_eq!(memory.write_u64(0x51000, 9), Err(MemoryError::PermissionDenied));
        memory.write_u64(0x50000, 4).unwrap();
        memory.write_u64(0x52000, 5).unwrap();

        // A request spanning the locked page is rejected as a whole; neither
        // neighboring page has its permission changed.
        assert_eq!(
            memory.protect(0x50000, PAGE_SIZE * 3, Permissions::READ),
            Err(MemoryError::PermissionLocked)
        );
        memory.write_u64(0x50000, 6).unwrap();
        memory.write_u64(0x52000, 7).unwrap();
    }

    #[test]
    fn permission_locks_are_page_aligned_bounded_and_coalesced() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x60000, PAGE_SIZE * 3, Permissions::READ_WRITE, None).unwrap();

        assert_eq!(
            memory.lock_permissions(0x60001, PAGE_SIZE),
            Err(MemoryError::UnalignedProtection)
        );
        assert_eq!(
            memory.lock_permissions(0x60000, PAGE_SIZE * 4),
            Err(MemoryError::MissingMapping)
        );

        memory.lock_permissions(0x60000, PAGE_SIZE).unwrap();
        memory.lock_permissions(0x61000, PAGE_SIZE).unwrap();
        memory.lock_permissions(0x60000, PAGE_SIZE * 2).unwrap();
        assert_eq!(
            memory.protect(0x60000, PAGE_SIZE * 2, Permissions::READ),
            Err(MemoryError::PermissionLocked)
        );

        // The adjacent unlocked page remains mutable.
        memory.protect(0x62000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(
            memory.protect(0x62000, PAGE_SIZE, Permissions::READ_WRITE),
            Ok(())
        );
    }

    #[test]
    fn page_range_protection_changes_only_the_requested_pages() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        memory.map(0x4000, PAGE_SIZE * 3, Permissions::READ_WRITE, None).unwrap();
        memory.write_u64(0x4000, 0x1111).unwrap();
        memory.write_u64(0x5000, 0x2222).unwrap();
        memory.write_u64(0x6000, 0x3333).unwrap();
        let committed_before = memory.committed_bytes();

        memory.protect(0x5000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(memory.read_u64(0x5000).unwrap(), 0x2222);
        assert_eq!(memory.write_u64(0x5000, 0xaaaa), Err(MemoryError::PermissionDenied));
        memory.write_u64(0x4000, 0x4444).unwrap();
        memory.write_u64(0x6000, 0x6666).unwrap();
        assert_eq!(memory.committed_bytes(), committed_before);

        memory.protect(0x5000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        memory.write_u64(0x5000, 0x5555).unwrap();
        assert_eq!(memory.read_u64(0x5000).unwrap(), 0x5555);
    }

    #[test]
    fn page_range_protection_can_grant_permissions_beyond_region_defaults() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x7000, PAGE_SIZE * 2, Permissions::READ, None).unwrap();
        assert_eq!(memory.write_u64(0x7000, 1), Err(MemoryError::PermissionDenied));
        memory.protect(0x8000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        memory.write_u64(0x8000, 0x1122).unwrap();
        assert_eq!(memory.read_u64(0x8000).unwrap(), 0x1122);
        assert_eq!(memory.write_u64(0x7000, 2), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn page_range_protection_preserves_overrides_on_both_sides() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        memory.map(0x8000, PAGE_SIZE * 4, Permissions::READ_WRITE, None).unwrap();
        memory.protect(0x9000, PAGE_SIZE * 3, Permissions::READ).unwrap();
        memory.protect(0xa000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();

        assert_eq!(memory.write_u64(0x9000, 1), Err(MemoryError::PermissionDenied));
        memory.write_u64(0xa000, 2).unwrap();
        assert_eq!(memory.write_u64(0xb000, 3), Err(MemoryError::PermissionDenied));
        memory.write_u64(0x8000, 4).unwrap();
        assert_eq!(memory.write_u64(0xbff8, 5), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn invalid_page_protection_is_rejected_without_changing_permissions() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x10000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.protect(0x10001, PAGE_SIZE, Permissions::READ), Err(MemoryError::UnalignedProtection));
        assert_eq!(memory.protect(0x10000, PAGE_SIZE * 3, Permissions::READ), Err(MemoryError::MissingMapping));
        assert_eq!(memory.protect(0x10000, PAGE_SIZE, Permissions::default()), Err(MemoryError::InvalidInput));
        memory.write_u64(0x10000, 7).unwrap();
        assert_eq!(memory.read_u64(0x10000).unwrap(), 7);
    }

    #[test]
    fn one_cross_override_write_advances_a_region_generation_once() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 3) as u64).unwrap();
        memory.map(0x30000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        memory.protect(0x31000, PAGE_SIZE, Permissions::READ).unwrap();
        memory.regions.get_mut(&0x30000).unwrap().write_version = u64::MAX - 1;
        memory.initialize(0x30ffc, &[0x5a; 8]).unwrap();
        assert_eq!(memory.regions.get(&0x30000).unwrap().write_version, u64::MAX);
        let mut output = [0u8; 8];
        memory.read(0x30ffc, &mut output).unwrap();
        assert_eq!(output, [0x5a; 8]);
    }

    #[test]
    fn protection_changes_invalidate_exclusive_store_versions() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x20000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let (_, version) = memory.load_exclusive_u64(0x20000).unwrap();
        memory.protect(0x20000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(
            memory.store_exclusive_u64(0x20000, version, 9),
            Err(MemoryError::PermissionDenied)
        );
        memory.protect(0x20000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        assert!(!memory.store_exclusive_u64(0x20000, version, 9).unwrap());
    }

    #[test]
    fn loader_initialization_populates_executable_mapping_without_guest_write_access() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory
            .map(0x4000, 4096, Permissions::READ_EXECUTE, None)
            .unwrap();
        memory.initialize(0x4000, b"CODE").unwrap();

        let mut code = [0u8; 4];
        memory.read(0x4000, &mut code).unwrap();
        assert_eq!(&code, b"CODE");
        assert_eq!(memory.fetch_u32(0x4000).unwrap(), u32::from_le_bytes(*b"CODE"));
        assert_eq!(
            memory.write(0x4000, b"FAIL"),
            Err(MemoryError::PermissionDenied)
        );
    }

    #[test]
    fn snapshot_read_returns_region_revision_and_rejects_cross_region_ranges() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.map(0x2000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut bytes = [0u8; 4];
        let initial_revision = memory.read_with_revision(0x1000, &mut bytes).unwrap();
        assert!(initial_revision > 0);
        assert_eq!(bytes, [0; 4]);

        memory.write(0x1000, &[1, 2, 3, 4]).unwrap();
        let updated_revision = memory.read_with_revision(0x1000, &mut bytes).unwrap();
        assert!(updated_revision > initial_revision);
        assert_eq!(bytes, [1, 2, 3, 4]);
        assert_eq!(memory.read_revision(0x1000, 4), Ok(updated_revision));

        // The two regions are adjacent and individually readable, but there is
        // no single revision that describes a range crossing both regions.
        assert_eq!(
            memory.read_revision(0x1ffe, 4),
            Err(MemoryError::InvalidInput)
        );
        assert_eq!(
            memory.read_with_revision(0x1ffe, &mut [0u8; 4]),
            Err(MemoryError::InvalidInput)
        );

        let mut no_read = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        no_read.map(
            0x4000,
            PAGE_SIZE,
            Permissions { read: false, write: true, execute: false },
            None,
        ).unwrap();
        assert_eq!(
            no_read.read_revision(0x4000, 4),
            Err(MemoryError::PermissionDenied)
        );
    }

    

    

    

    #[test]
    

    fn maps_reads_writes_and_enforces_permissions() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory.map(0x1000, 4096, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.committed_bytes(), 0);
        memory.write_u64(0x1000, 0x1122334455667788).unwrap();
        assert_eq!(memory.read_u64(0x1000).unwrap(), 0x1122334455667788);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.fetch_u32(0x1000), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn large_guest_regions_remain_uncommitted_until_written() {
        let mut memory = GuestMemory::new(4 * 1024 * 1024 * 1024).unwrap();
        memory.map(0x1000, 2 * 1024 * 1024 * 1024usize, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.mapped_bytes(), 2 * 1024 * 1024 * 1024);
        assert_eq!(memory.committed_bytes(), 0);
        let address = 0x1000 + 1024 * 1024 * 1024;
        memory.write_u64(address, 7).unwrap();
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.read_u64(address).unwrap(), 7);
    }

    #[test]
    fn partial_initialization_keeps_bss_pages_sparse() {
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        memory.map_with_data(
            0x1000,
            64 * 1024,
            Permissions::READ_WRITE,
            0,
            Some(&[0xAA, 0xBB, 0xCC, 0xDD]),
        ).unwrap();
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        let mut code = [0u8; 4];
        memory.read(0x1000, &mut code).unwrap();
        assert_eq!(code, [0xAA, 0xBB, 0xCC, 0xDD]);
        let mut bss = [0xFFu8; 16];
        memory.read(0x5000, &mut bss).unwrap();
        assert_eq!(bss, [0; 16]);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
    }

    #[test]
    fn backing_budget_failure_does_not_partially_write() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 4, Permissions::READ_WRITE, Some(&[1, 2, 3, 4])).unwrap();
        memory.map(0x1004, 4, Permissions::READ_WRITE, None).unwrap();
        let input = [9, 9, 9, 9, 8, 8, 8, 8];
        assert_eq!(
            memory.write(0x1000, &input),
            Err(MemoryError::BackingBudgetExceeded)
        );
        let mut observed = [0u8; 8];
        memory.read(0x1000, &mut observed).unwrap();
        assert_eq!(observed, [1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
    }

    #[test]
    fn rejects_overlap_overflow_and_budget_exhaustion() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 2048, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.map(0x17FF, 2048, Permissions::READ_WRITE, None), Err(MemoryError::OverlappingMapping));
        assert_eq!(memory.map(u64::MAX - 2, 8, Permissions::READ_WRITE, None), Err(MemoryError::AddressOverflow));
        assert_eq!(memory.map(0x3000, 2049, Permissions::READ_WRITE, None), Err(MemoryError::BudgetExceeded));
    }

    #[test]
    fn cross_region_transfer_requires_contiguous_permissions() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory.map(0x1000, 4, Permissions::READ_WRITE, Some(&[1,2,3,4])).unwrap();
        memory.map(0x1004, 4, Permissions::READ, Some(&[5,6,7,8])).unwrap();
        let mut bytes = [0u8; 8];
        memory.read(0x1000, &mut bytes).unwrap();
        assert_eq!(bytes, [1,2,3,4,5,6,7,8]);
        assert_eq!(memory.write(0x1000, &bytes), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn exclusive_store_observes_intervening_writes() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 4096, Permissions::READ_WRITE, None).unwrap();
        let (_, version) = memory.load_exclusive_u64(0x1000).unwrap();
        memory.write_u64(0x1000, 9).unwrap();
        assert!(!memory.store_exclusive_u64(0x1000, version, 11).unwrap());
        let (_, version) = memory.load_exclusive_u64(0x1000).unwrap();
        assert!(memory.store_exclusive_u64(0x1000, version, 11).unwrap());
        assert_eq!(memory.read_u64(0x1000).unwrap(), 11);
    }
    #[test]
    fn remapping_same_guest_address_gets_a_new_region_identity() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x5000, PAGE_SIZE, Permissions::READ_WRITE, Some(&[0x11; 4])).unwrap();
        let first = memory.region_identity(0x5000, 4).unwrap();

        memory.unmap(0x5000).unwrap();
        memory.map(0x5000, PAGE_SIZE, Permissions::READ_WRITE, Some(&[0x22; 4])).unwrap();
        let second = memory.region_identity(0x5000, 4).unwrap();

        assert_eq!(first.base, second.base);
        assert_ne!(first.generation, second.generation);

        let mut bytes = [0u8; 4];
        assert_eq!(
            memory.read_with_revision_in_region(first, 0x5000, &mut bytes),
            Err(MemoryError::StaleMappingIdentity)
        );
        let revision = memory.read_with_revision_in_region(second, 0x5000, &mut bytes).unwrap();
        assert_eq!(revision, 1);
        assert_eq!(bytes, [0x22; 4]);
        assert_eq!(
            memory.read_revision_in_region(first, 0x5000, 4),
            Err(MemoryError::StaleMappingIdentity)
        );
    }



    #[test]
    fn backing_page_pool_is_bounded_zeroed_and_reuses_pages() {
        let page_count = MAX_CACHED_GUEST_BACKING_PAGES + 1;
        let mut memory = GuestMemory::new((page_count * PAGE_SIZE) as u64).unwrap();
        let mut pages = Vec::with_capacity(page_count);

        // Keep every page live until the release loop so the pool fills instead
        // of repeatedly recycling the same page.
        for _ in 0..page_count {
            let mut page = memory.allocate_backing_page().unwrap();
            page.fill(0xA5);
            pages.push(page);
        }
        for page in pages {
            memory.release_backing_page(page);
        }

        assert_eq!(memory.cached_backing_pages.len(), MAX_CACHED_GUEST_BACKING_PAGES);
        assert_eq!(
            memory.cached_backing_bytes(),
            (MAX_CACHED_GUEST_BACKING_PAGES * PAGE_SIZE) as u64
        );

        // Both the release path and the acquire path preserve zero-fill
        // semantics; a recycled page must not expose bytes from its prior owner.
        let recycled = memory.allocate_backing_page().unwrap();
        assert!(recycled.iter().all(|byte| *byte == 0));
        assert_eq!(
            memory.cached_backing_pages.len(),
            MAX_CACHED_GUEST_BACKING_PAGES - 1
        );
    }

    #[test]
    fn trimming_backing_page_pool_preserves_live_guest_pages() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 3) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.map(0x3000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.write(0x1000, &[0x11]).unwrap();
        memory.write(0x3000, &[0x33]).unwrap();
        assert_eq!(memory.committed_bytes(), (PAGE_SIZE * 2) as u64);

        memory.unmap(0x1000).unwrap();
        assert_eq!(memory.cached_backing_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);

        assert_eq!(memory.trim_cached_backing_pages(), PAGE_SIZE as u64);
        assert_eq!(memory.cached_backing_bytes(), 0);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);

        let mut still_live = [0u8; 1];
        memory.read(0x3000, &mut still_live).unwrap();
        assert_eq!(still_live, [0x33]);

        memory.map(0x5000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.write(0x5000, &[0x55]).unwrap();
        assert_eq!(memory.committed_bytes(), (PAGE_SIZE * 2) as u64);
    }

    #[test]
    fn backing_budget_limit_rounds_clamps_and_never_drops_below_commitment() {
        let page = PAGE_SIZE as u64;
        let mut memory = GuestMemory::new(page * 4).unwrap();

        assert_eq!(memory.set_backing_budget_limit(page * 2 + 1), (page * 4, page * 2, 0));
        memory.map(0x1000, PAGE_SIZE * 4, Permissions::READ_WRITE, None).unwrap();
        memory.write(0x1000, &[0x11]).unwrap();
        memory.write(0x2000, &[0x22]).unwrap();
        assert_eq!(memory.committed_bytes(), page * 2);

        assert_eq!(
            memory.write(0x3000, &[0x33]),
            Err(MemoryError::BackingBudgetExceeded)
        );
        assert_eq!(memory.committed_bytes(), page * 2);

        // A pressure sample below current commitment cannot invalidate live
        // pages; it freezes additional commitment at the already-used amount.
        assert_eq!(memory.set_backing_budget_limit(1), (page * 2, page * 2, page * 2));
        assert_eq!(
            memory.write(0x3000, &[0x44]),
            Err(MemoryError::BackingBudgetExceeded)
        );

        // Recovery is still bounded by the title's launch budget.
        assert_eq!(memory.set_backing_budget_limit(u64::MAX), (page * 2, page * 4, page * 2));
        memory.write(0x3000, &[0x55]).unwrap();
        assert_eq!(memory.committed_bytes(), page * 3);
    }


    #[test]
    fn pooled_cached_pages_remain_charged_and_are_reused_before_new_allocations() {
        use crate::guest_memory_pools::{GuestMemoryPoolPlan, APPLET_GAMEPLAY_DEFAULT_BYTES, GIB};
        let plan = GuestMemoryPoolPlan::calculate(4 * GIB, APPLET_GAMEPLAY_DEFAULT_BYTES).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let mut memory = GuestMemory::new_with_pools(PAGE_SIZE as u64 * 2, pools.clone()).unwrap();

        memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, Some(&[0xA5])).unwrap();
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, PAGE_SIZE as u64);
        memory.unmap(0x1000).unwrap();
        assert_eq!(memory.committed_bytes(), 0);
        assert_eq!(memory.cached_backing_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.resident_backing_bytes(), PAGE_SIZE as u64);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, PAGE_SIZE as u64);

        let (_, applied, committed) = memory.set_backing_budget_limit(0);
        assert_eq!(applied, PAGE_SIZE as u64);
        assert_eq!(committed, 0);

        memory.map(0x3000, PAGE_SIZE, Permissions::READ_WRITE, Some(&[0x5A])).unwrap();
        assert_eq!(memory.cached_backing_bytes(), 0);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, PAGE_SIZE as u64);

        assert_eq!(
            memory.map(0x5000, PAGE_SIZE, Permissions::READ_WRITE, Some(&[0x33])),
            Err(MemoryError::BackingBudgetExceeded),
        );
        assert_eq!(memory.region_count(), 1);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, PAGE_SIZE as u64);
    }

    #[test]
    fn trimming_pooled_backing_releases_application_quota() {
        use crate::guest_memory_pools::{GuestMemoryPoolPlan, APPLET_GAMEPLAY_DEFAULT_BYTES, GIB};
        let plan = GuestMemoryPoolPlan::calculate(4 * GIB, APPLET_GAMEPLAY_DEFAULT_BYTES).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let mut memory = GuestMemory::new_with_pools(PAGE_SIZE as u64 * 2, pools.clone()).unwrap();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, Some(&[0xA5])).unwrap();
        memory.unmap(0x1000).unwrap();

        assert_eq!(memory.trim_cached_backing_pages(), PAGE_SIZE as u64);
        assert_eq!(memory.resident_backing_bytes(), 0);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 0);
        assert_eq!(memory.set_backing_budget_limit(0), (PAGE_SIZE as u64 * 2, 0, 0));
        assert_eq!(
            memory.map(0x3000, PAGE_SIZE, Permissions::READ_WRITE, Some(&[0x33])),
            Err(MemoryError::BackingBudgetExceeded),
        );
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 0);
    }

    #[test]
    fn zero_page_uses_one_fallible_host_allocation() {
        assert_eq!(
            GuestMemory::zero_page_with(|_layout| core::ptr::null_mut()).err(),
            Some(MemoryError::AllocationFailure),
        );
        let page = GuestMemory::zero_page().unwrap();
        assert!(page.iter().all(|byte| *byte == 0));
        assert_eq!(page.len(), PAGE_SIZE);
    }

    #[test]
    fn snapshot_page_copy_reports_allocation_failure_without_losing_source() {
        let source = Box::new([0x5au8; PAGE_SIZE]);
        let result = try_clone_backing_page_with(&source, None, |_layout| core::ptr::null_mut());
        assert!(matches!(result, Err(MemoryError::AllocationFailure)));
        assert_eq!(source[0], 0x5a);
        assert_eq!(source[PAGE_SIZE - 1], 0x5a);
    }

    #[test]
    fn try_clone_preserves_independent_snapshot_and_alias_relationships() {
        let mut source = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        source.map(0x1000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        source.write(0x1000, &[1, 2, 3, 4]).unwrap();
        let source_identity = source.region_identity(0x1000, PAGE_SIZE * 2).unwrap();
        source.map_transfer_memory_alias(
            0x4000, 0x1000, PAGE_SIZE * 2, Permissions::READ_WRITE, source_identity,
        ).unwrap();

        let mut snapshot = source.try_clone().unwrap();
        snapshot.write(0x1000, &[9, 8, 7, 6]).unwrap();
        let mut source_bytes = [0; 4];
        let mut snapshot_bytes = [0; 4];
        source.read(0x1000, &mut source_bytes).unwrap();
        snapshot.read(0x1000, &mut snapshot_bytes).unwrap();
        assert_eq!(source_bytes, [1, 2, 3, 4]);
        assert_eq!(snapshot_bytes, [9, 8, 7, 6]);

        let mut alias_bytes = [0; 4];
        snapshot.read(0x4000, &mut alias_bytes).unwrap();
        assert_eq!(alias_bytes, [9, 8, 7, 6]);
    }

    #[test]
    fn fallible_page_slot_owner_returns_value_when_control_block_allocation_fails() {
        let value = RwLock::new(Some(Box::new([0x33u8; PAGE_SIZE])));
        let result = FallibleShared::try_new_with(value, |_layout| core::ptr::null_mut());
        let value = match result {
            Ok(_) => panic!("injected page-slot allocation failure unexpectedly succeeded"),
            Err(value) => value,
        };
        assert_eq!(value.read().unwrap().as_ref().unwrap()[0], 0x33);
    }

    #[test]
    fn fallible_page_slot_owner_shares_and_drops_exactly_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[derive(Debug)]
        struct DropProbe<'a>(&'a AtomicUsize);
        impl Drop for DropProbe<'_> {
            fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
        }
        let dropped = AtomicUsize::new(0);
        let first = FallibleShared::try_new(DropProbe(&dropped)).unwrap();
        let second = first.clone();
        drop(first);
        assert_eq!(dropped.load(Ordering::SeqCst), 0);
        drop(second);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn shared_region_alias_preserves_cross_address_space_page_identity() {
        let mut source = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let mut target = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        source.map(0x10000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        source.write(0x10000, &[1, 2, 3, 4]).unwrap();
        let identity = source.mapped_region_identity(0x10000, PAGE_SIZE).unwrap();
        let shared = source.export_shared_region(0x10000, PAGE_SIZE, identity).unwrap();

        target.map_shared_region_alias(0x30000, &shared, Permissions::READ_WRITE).unwrap();
        let mut observed = [0u8; 4];
        target.read(0x30000, &mut observed).unwrap();
        assert_eq!(observed, [1, 2, 3, 4]);

        target.write(0x30000, &[9, 8, 7, 6]).unwrap();
        source.read(0x10000, &mut observed).unwrap();
        assert_eq!(observed, [9, 8, 7, 6]);

        source.write(0x10000, &[5, 4, 3, 2]).unwrap();
        target.read(0x30000, &mut observed).unwrap();
        assert_eq!(observed, [5, 4, 3, 2]);
    }

    #[test]
    fn shared_region_export_rejects_stale_source_mapping_identity() {
        let mut source = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        source.map(0x20000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let identity = source.mapped_region_identity(0x20000, PAGE_SIZE).unwrap();
        source.unmap(0x20000).unwrap();
        source.map(0x20000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        assert!(matches!(
            source.export_shared_region(0x20000, PAGE_SIZE, identity),
            Err(MemoryError::StaleMappingIdentity),
        ));
    }

}


#[cfg(test)]
mod fallible_ordered_map_tests {
    use super::*;

    #[test]
    fn ordered_region_index_preserves_sorted_and_double_ended_range_queries() {
        let mut index = FallibleOrderedMap::new();
        index.try_insert(0x3000u64, "third").unwrap();
        index.try_insert(0x1000u64, "first").unwrap();
        index.try_insert(0x2000u64, "second").unwrap();

        let keys = index.range(0x1000..=0x2000)
            .map(|(key, _)| *key)
            .collect::<Vec<_>>();
        assert_eq!(keys, vec![0x1000, 0x2000]);
        assert_eq!(
            index.range(..=0x2000).next_back().map(|(key, value)| (*key, *value)),
            Some((0x2000, "second")),
        );
        assert_eq!(
            index.range(0x2000..).next().map(|(key, value)| (*key, *value)),
            Some((0x2000, "second")),
        );
        assert_eq!(index.get(&0x3000), Some(&"third"));
        assert_eq!(index.remove(&0x2000), Some("second"));
        assert_eq!(index.get(&0x2000), None);
    }

    #[test]
    fn ordered_region_index_reserve_failure_does_not_publish_staged_entry() {
        let mut index = FallibleOrderedMap::new();
        index.try_insert(0x2000u64, "existing").unwrap();

        let result = index.try_insert_with(0x1000, "staged", |_entries, _additional| Err(()));
        assert_eq!(result, Err(MemoryError::AllocationFailure));
        assert_eq!(index.len(), 1);
        assert_eq!(index.get(&0x2000), Some(&"existing"));
        assert_eq!(index.get(&0x1000), None);
    }

    #[test]
    fn ordered_region_index_rejects_duplicate_keys_without_mutation() {
        let mut index = FallibleOrderedMap::new();
        index.try_insert(0x1000u64, "original").unwrap();
        assert_eq!(
            index.try_insert(0x1000, "replacement"),
            Err(MemoryError::OverlappingMapping),
        );
        assert_eq!(index.get(&0x1000), Some(&"original"));
    }
}

#[cfg(test)]
mod horizon_physical_memory_tests {
    use super::*;
    use crate::horizon_physical_memory::{
        HorizonPoolRegion, PhysicalPageRange, HorizonPhysicalMemory,
    };

    fn test_physical_memory() -> SharedHorizonPhysicalMemory {
        let physical = HorizonPhysicalMemory::new(16, &[
            HorizonPoolRegion {
                pool: HorizonMemoryPool::Application,
                range: PhysicalPageRange { start_page: 0, page_count: 8 },
            },
            HorizonPoolRegion {
                pool: HorizonMemoryPool::Applet,
                range: PhysicalPageRange { start_page: 8, page_count: 4 },
            },
            HorizonPoolRegion {
                pool: HorizonMemoryPool::System,
                range: PhysicalPageRange { start_page: 12, page_count: 4 },
            },
        ]).expect("test physical pool map");
        let shared = physical.into_shared().expect("test shared physical memory");
        shared.lock().unwrap_or_else(|error| error.into_inner())
            .set_process_limit(crate::horizon_physical_memory::ProcessPoolLimit {
                process_id: 77,
                pool: HorizonMemoryPool::Application,
                maximum_pages: 8,
            }).expect("test process page limit");
        shared
    }

    #[test]
    fn guest_memory_commits_application_pfns_lazily_and_returns_them_after_cache_trim() {
        let physical = test_physical_memory();
        let mut memory = GuestMemory::new(PAGE_SIZE as u64).expect("guest memory");
        memory.horizon_physical_memory = Some(physical.clone());
        memory.horizon_process_id = 77;
        memory.map(0x10000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .expect("guest mapping");
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
        memory.write(0x10000, &[0xA5]).expect("commit guest page");
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            1,
        );
        memory.unmap(0x10000).expect("unmap guest range");
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            1,
            "recycled backing retains its guest PFN until cache trim",
        );
        memory.trim_cached_backing_pages();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
    }

    #[test]
    fn gpu_write_pin_keeps_backing_alive_and_blocks_cpu_alias_writes() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).expect("guest memory");
        memory.map(0x10000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .expect("source mapping");
        memory.write(0x10000, &[0x11]).expect("commit source page");
        let identity = memory.mapped_region_identity(0x10000, PAGE_SIZE)
            .expect("source identity");
        let shared = memory.export_shared_region(0x10000, PAGE_SIZE, identity)
            .expect("export shared backing");
        memory.map_shared_region_alias(0x20000, &shared, Permissions::READ_WRITE)
            .expect("map shared alias");

        let pin = memory.retain_gpu_submission_range(0x10000, PAGE_SIZE, true)
            .expect("retain GPU-write backing");
        assert_eq!(memory.active_gpu_submission_pin_count(), 1);
        assert_eq!(memory.write(0x10000, &[0x22]), Err(MemoryError::GpuWriteBusy));
        assert_eq!(memory.write(0x20000, &[0x33]), Err(MemoryError::GpuWriteBusy));
        assert_eq!(
            memory.write_batch_atomic(&[(0x20000, &[0x44][..])]),
            Err(MemoryError::GpuWriteBusy),
        );
        assert_eq!(
            memory.try_clone().err(),
            Some(MemoryError::DeviceMappingBusy),
            "a snapshot must not silently drop active GPU-write ownership",
        );

        // The GPU submission retains the actual slot, so unmapping the original
        // CPU VMA does not discard the bytes that the GPU may still be using.
        memory.unmap(0x10000).expect("unmap source mapping");
        let mut output = [0u8; 1];
        memory.read(0x20000, &mut output).expect("read backing through alias");
        assert_eq!(output, [0x11]);
        assert_eq!(memory.write(0x20000, &[0x55]), Err(MemoryError::GpuWriteBusy));

        assert!(memory.release_gpu_submission_range(pin));
        assert!(!memory.release_gpu_submission_range(pin));
        assert_eq!(memory.active_gpu_submission_pin_count(), 0);
        memory.write(0x20000, &[0x66]).expect("write after fence retirement");
        memory.read(0x20000, &mut output).expect("read updated alias");
        assert_eq!(output, [0x66]);
    }

    #[test]
    fn device_mapping_pin_blocks_guest_unmap_until_mapping_is_released() {
        let physical = test_physical_memory();
        let mut memory = GuestMemory::new(PAGE_SIZE as u64).expect("guest memory");
        memory.horizon_physical_memory = Some(physical.clone());
        memory.horizon_process_id = 77;
        memory.map(0x20000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .expect("guest mapping");
        memory.write(0x20000, &[0x5A]).expect("commit guest page");

        let (mapping_id, pins) = memory.register_device_mapping(0x20000, PAGE_SIZE)
            .expect("register device mapping");
        assert_eq!(pins.len(), 1);
        assert_eq!(memory.active_device_mapping_count(), 1);
        assert_eq!(memory.unmap(0x20000), Err(MemoryError::DeviceMappingBusy));

        memory.release_device_mapping(mapping_id).expect("release device mapping");
        drop(pins);
        assert_eq!(memory.active_device_mapping_count(), 0);
        memory.unmap(0x20000).expect("unmap after device retirement");
        memory.trim_cached_backing_pages();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
    }
}
