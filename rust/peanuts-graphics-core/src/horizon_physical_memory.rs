//! Horizon-style guest physical page ownership and reclamation.
//!
//! This models guest-visible physical pages independently of Android host
//! residency. It does not eagerly back the configured 4 GiB address space.
//! Page runs are logical guest-physical allocations; host backing is supplied
//! lazily by the existing guest-memory/Vulkan backends.

use crate::fallible_shared::FallibleShared;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

pub(crate) type SharedHorizonPhysicalMemory = FallibleShared<Mutex<HorizonPhysicalMemory>>;

pub const HORIZON_PAGE_SIZE: u64 = 0x1000;
pub const SWITCH_1_GUEST_PHYSICAL_MEMORY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const SWITCH_1_GUEST_PHYSICAL_PAGE_COUNT: u64 =
    SWITCH_1_GUEST_PHYSICAL_MEMORY_BYTES / HORIZON_PAGE_SIZE;

/// Atmosphère's Switch 1 retail 4 GiB Application and Applet base pool sizes.
pub const SWITCH_1_RETAIL_APPLICATION_POOL_BYTES: u64 = 3_285 * 1024 * 1024;
pub const SWITCH_1_RETAIL_APPLET_POOL_BASE_BYTES: u64 = 507 * 1024 * 1024;

/// Atmosphère 23.0.0+ moves 40 MiB from Applet to System for extra system memory.
pub const SWITCH_1_ATMOSPHERE_23_EXTRA_SYSTEM_BYTES: u64 = 40 * 1024 * 1024;

/// Current Horizon minimum non-secure System pool includes the fatal reserve.
pub const SWITCH_1_NONSECURE_SYSTEM_MINIMUM_BYTES: u64 = 0x2C0_4000;

/// Mesosphere reserves a separate 16 MiB KTrace buffer when tracing is enabled.
pub const SWITCH_1_KTRACE_BUFFER_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum HorizonMemoryPool {
    Application = 0,
    Applet = 1,
    /// Mesosphere Pool_System (also named Pool_Secure by its legacy alias).
    System = 2,
    /// Mesosphere Pool_SystemNonSecure, distinct from the secure System pool.
    NonSecureSystem = 3,
}

const POOL_COUNT: usize = 4;

impl HorizonMemoryPool {
    const fn index(self) -> usize { self as usize }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhysicalPageRange {
    pub start_page: u64,
    pub page_count: u64,
}

impl PhysicalPageRange {
    fn end_page(self) -> Option<u64> {
        self.start_page.checked_add(self.page_count)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HorizonPoolRegion {
    pub pool: HorizonMemoryPool,
    pub range: PhysicalPageRange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhysicalMemoryError {
    InvalidLayout,
    OverlappingRegions,
    UnknownPool,
    InvalidSize,
    InvalidAlignment,
    PoolExhausted,
    ProcessLimitExceeded,
    AllocationFailure,
    StaleAllocation,
    ReferenceUnderflow,
    ReferenceOverflow,
    InvalidState,
    ArithmeticOverflow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhysicalPageAllocation {
    pub id: u64,
    pub generation: u64,
    pub pool: HorizonMemoryPool,
    pub start_page: u64,
    pub page_count: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhysicalReferenceKind {
    CpuMapping,
    DeviceMapping,
    GpuSubmission,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HorizonPoolStats {
    pub total_pages: u64,
    pub free_pages: u64,
    pub allocated_pages: u64,
    pub live_allocations: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcessPoolLimit {
    pub process_id: u64,
    pub pool: HorizonMemoryPool,
    pub maximum_pages: u64,
}

#[derive(Debug)]
struct PoolLedger {
    free_ranges: Vec<PhysicalPageRange>,
    total_pages: u64,
    allocated_pages: u64,
}

#[derive(Clone, Copy, Debug)]
struct AllocationRecord {
    handle: PhysicalPageAllocation,
    process_id: u64,
    owner_live: bool,
    cpu_refs: u32,
    device_refs: u32,
    gpu_refs: u32,
}

impl AllocationRecord {
    fn reference_count(self) -> u64 {
        u64::from(self.cpu_refs) + u64::from(self.device_refs) + u64::from(self.gpu_refs)
    }
}

#[derive(Debug)]
pub struct HorizonPhysicalMemory {
    physical_page_count: u64,
    pools: [PoolLedger; POOL_COUNT],
    /// ID-indexed allocation records make per-page retain/release O(1) average.
    allocations: HashMap<u64, AllocationRecord>,
    /// Process/pool limits and live usage are keyed for constant-time admission.
    process_limits: HashMap<(u64, HorizonMemoryPool), u64>,
    process_usage: HashMap<(u64, HorizonMemoryPool), u64>,
    next_allocation_id: u64,
    next_generation: u64,
}

impl HorizonPhysicalMemory {
    /// Create the logical 4 GiB Switch 1 pool map for the Atmosphère 23.0.0+
    /// retail arrangement. It models pool capacities, not physical byte
    /// placement or the kernel's per-region page-manager metadata carveouts.
    /// The non-secure System pool uses Atmosphère's required minimum with fatal.
    pub fn switch1_retail_4gb_default() -> Result<Self, PhysicalMemoryError> {
        Self::switch1_retail_4gb_with_ktrace(false)
    }

    /// Build the same firmware-23.0.0+ pool policy with an optional KTrace
    /// carveout. When tracing is enabled, the 16 MiB buffer is reserved outside
    /// the Application/Applet/System-family allocatable pools.
    pub fn switch1_retail_4gb_with_ktrace(
        ktrace_enabled: bool,
    ) -> Result<Self, PhysicalMemoryError> {
        let application_pages = SWITCH_1_RETAIL_APPLICATION_POOL_BYTES / HORIZON_PAGE_SIZE;
        let ktrace_bytes = if ktrace_enabled { SWITCH_1_KTRACE_BUFFER_BYTES } else { 0 };
        let applet_bytes = SWITCH_1_RETAIL_APPLET_POOL_BASE_BYTES
            .checked_sub(SWITCH_1_ATMOSPHERE_23_EXTRA_SYSTEM_BYTES)
            .and_then(|bytes| bytes.checked_sub(ktrace_bytes))
            .ok_or(PhysicalMemoryError::InvalidLayout)?;
        let applet_pages = applet_bytes / HORIZON_PAGE_SIZE;
        let nonsecure_system_pages =
            SWITCH_1_NONSECURE_SYSTEM_MINIMUM_BYTES / HORIZON_PAGE_SIZE;
        let reserved_pages = ktrace_bytes / HORIZON_PAGE_SIZE;
        let allocatable_pages = SWITCH_1_GUEST_PHYSICAL_PAGE_COUNT
            .checked_sub(reserved_pages)
            .ok_or(PhysicalMemoryError::InvalidLayout)?;
        let system_pages = allocatable_pages
            .checked_sub(application_pages)
            .and_then(|remaining| remaining.checked_sub(applet_pages))
            .and_then(|remaining| remaining.checked_sub(nonsecure_system_pages))
            .ok_or(PhysicalMemoryError::InvalidLayout)?;

        let applet_start = application_pages;
        let nonsecure_system_start = applet_start
            .checked_add(applet_pages)
            .ok_or(PhysicalMemoryError::ArithmeticOverflow)?;
        let system_start = nonsecure_system_start
            .checked_add(nonsecure_system_pages)
            .ok_or(PhysicalMemoryError::ArithmeticOverflow)?;

        Self::new(SWITCH_1_GUEST_PHYSICAL_PAGE_COUNT, &[
            HorizonPoolRegion {
                pool: HorizonMemoryPool::Application,
                range: PhysicalPageRange { start_page: 0, page_count: application_pages },
            },
            HorizonPoolRegion {
                pool: HorizonMemoryPool::Applet,
                range: PhysicalPageRange {
                    start_page: applet_start,
                    page_count: applet_pages,
                },
            },
            HorizonPoolRegion {
                pool: HorizonMemoryPool::NonSecureSystem,
                range: PhysicalPageRange {
                    start_page: nonsecure_system_start,
                    page_count: nonsecure_system_pages,
                },
            },
            HorizonPoolRegion {
                pool: HorizonMemoryPool::System,
                range: PhysicalPageRange {
                    start_page: system_start,
                    page_count: system_pages,
                },
            },
        ])
    }

    pub(crate) fn into_shared(self) -> Result<SharedHorizonPhysicalMemory, PhysicalMemoryError> {
        FallibleShared::try_new(Mutex::new(self))
            .map_err(|_| PhysicalMemoryError::AllocationFailure)
    }

    /// Build a physical-pool map from firmware/version-specific regions.
    /// Regions must be page aligned, disjoint, and inside guest DRAM. Keeping
    /// the system-family regions explicit avoids guessing kernel carveouts.
    pub fn new(
        physical_page_count: u64,
        regions: &[HorizonPoolRegion],
    ) -> Result<Self, PhysicalMemoryError> {
        if physical_page_count == 0
            || physical_page_count > SWITCH_1_GUEST_PHYSICAL_PAGE_COUNT
            || regions.is_empty()
        {
            return Err(PhysicalMemoryError::InvalidLayout);
        }

        let mut ordered = Vec::new();
        ordered.try_reserve_exact(regions.len())
            .map_err(|_| PhysicalMemoryError::AllocationFailure)?;
        ordered.extend_from_slice(regions);
        ordered.sort_unstable_by_key(|region| region.range.start_page);

        let mut pools = [
            PoolLedger { free_ranges: Vec::new(), total_pages: 0, allocated_pages: 0 },
            PoolLedger { free_ranges: Vec::new(), total_pages: 0, allocated_pages: 0 },
            PoolLedger { free_ranges: Vec::new(), total_pages: 0, allocated_pages: 0 },
            PoolLedger { free_ranges: Vec::new(), total_pages: 0, allocated_pages: 0 },
        ];

        let mut previous_end = 0u64;
        for (index, region) in ordered.iter().enumerate() {
            let range = region.range;
            let end = range.end_page().ok_or(PhysicalMemoryError::ArithmeticOverflow)?;
            if range.page_count == 0 || end > physical_page_count {
                return Err(PhysicalMemoryError::InvalidLayout);
            }
            if index != 0 && range.start_page < previous_end {
                return Err(PhysicalMemoryError::OverlappingRegions);
            }
            previous_end = end;
            let pool = &mut pools[region.pool.index()];
            pool.free_ranges.try_reserve(1)
                .map_err(|_| PhysicalMemoryError::AllocationFailure)?;
            pool.free_ranges.push(range);
            pool.total_pages = pool.total_pages.checked_add(range.page_count)
                .ok_or(PhysicalMemoryError::ArithmeticOverflow)?;
        }

        Ok(Self {
            physical_page_count,
            pools,
            allocations: HashMap::new(),
            process_limits: HashMap::new(),
            process_usage: HashMap::new(),
            next_allocation_id: 1,
            next_generation: 1,
        })
    }

    pub fn physical_page_count(&self) -> u64 { self.physical_page_count }

    /// Pages intentionally outside the allocatable pools (for example KTrace).
    pub fn reserved_page_count(&self) -> u64 {
        let pool_pages = self.pools.iter().fold(0u64, |total, pool| {
            total.saturating_add(pool.total_pages)
        });
        self.physical_page_count.saturating_sub(pool_pages)
    }

    pub fn set_process_limit(
        &mut self,
        limit: ProcessPoolLimit,
    ) -> Result<(), PhysicalMemoryError> {
        if limit.process_id == 0 || limit.maximum_pages == 0 {
            return Err(PhysicalMemoryError::InvalidSize);
        }
        let key = (limit.process_id, limit.pool);
        let used = self.process_usage.get(&key).copied().unwrap_or(0);
        if limit.maximum_pages < used {
            return Err(PhysicalMemoryError::ProcessLimitExceeded);
        }
        self.process_limits.try_reserve(1)
            .map_err(|_| PhysicalMemoryError::AllocationFailure)?;
        self.process_limits.insert(key, limit.maximum_pages);
        Ok(())
    }

    pub fn allocate(
        &mut self,
        process_id: u64,
        pool_kind: HorizonMemoryPool,
        page_count: u64,
        alignment_pages: u64,
    ) -> Result<PhysicalPageAllocation, PhysicalMemoryError> {
        if process_id == 0 || page_count == 0 {
            return Err(PhysicalMemoryError::InvalidSize);
        }
        if alignment_pages == 0 || !alignment_pages.is_power_of_two() {
            return Err(PhysicalMemoryError::InvalidAlignment);
        }

        let process_key = (process_id, pool_kind);
        let current_process_pages = self.process_usage.get(&process_key).copied().unwrap_or(0);
        let next_process_pages = current_process_pages.checked_add(page_count)
            .ok_or(PhysicalMemoryError::ArithmeticOverflow)?;
        if let Some(limit) = self.process_limits.get(&process_key) {
            if next_process_pages > *limit {
                return Err(PhysicalMemoryError::ProcessLimitExceeded);
            }
        }

        if self.next_allocation_id == 0 || self.next_generation == 0 {
            return Err(PhysicalMemoryError::InvalidState);
        }

        // Complete all fallible metadata growth before mutating either the pool
        // partition or the process's quota ledger. Per-page allocations are a
        // hot path, so all ownership/quota lookups are hash-indexed rather than
        // linear scans over every live guest page.
        self.allocations.try_reserve(1)
            .map_err(|_| PhysicalMemoryError::AllocationFailure)?;
        if !self.process_usage.contains_key(&process_key) {
            self.process_usage.try_reserve(1)
                .map_err(|_| PhysicalMemoryError::AllocationFailure)?;
        }
        let future_range_capacity = self.allocations.len().checked_add(2)
            .ok_or(PhysicalMemoryError::ArithmeticOverflow)?;
        let pool = &mut self.pools[pool_kind.index()];
        pool.free_ranges.try_reserve(future_range_capacity)
            .map_err(|_| PhysicalMemoryError::AllocationFailure)?;

        let mut chosen = None;
        for (index, range) in pool.free_ranges.iter().copied().enumerate() {
            let mask = alignment_pages - 1;
            let aligned_start = range.start_page.checked_add(mask)
                .ok_or(PhysicalMemoryError::ArithmeticOverflow)? & !mask;
            let end = range.end_page().ok_or(PhysicalMemoryError::ArithmeticOverflow)?;
            let allocation_end = aligned_start.checked_add(page_count)
                .ok_or(PhysicalMemoryError::ArithmeticOverflow)?;
            if allocation_end <= end {
                chosen = Some((index, range, aligned_start, allocation_end, end));
                break;
            }
        }
        let (index, old, start, allocation_end, old_end) =
            chosen.ok_or(PhysicalMemoryError::PoolExhausted)?;

        let new_allocated_pages = pool.allocated_pages.checked_add(page_count)
            .ok_or(PhysicalMemoryError::ArithmeticOverflow)?;
        let prefix = start - old.start_page;
        let suffix = old_end - allocation_end;
        match (prefix != 0, suffix != 0) {
            (true, true) => {
                pool.free_ranges[index] = PhysicalPageRange {
                    start_page: old.start_page,
                    page_count: prefix,
                };
                pool.free_ranges.insert(index + 1, PhysicalPageRange {
                    start_page: allocation_end,
                    page_count: suffix,
                });
            }
            (true, false) => {
                pool.free_ranges[index].page_count = prefix;
            }
            (false, true) => {
                pool.free_ranges[index] = PhysicalPageRange {
                    start_page: allocation_end,
                    page_count: suffix,
                };
            }
            (false, false) => { pool.free_ranges.remove(index); }
        }

        let handle = PhysicalPageAllocation {
            id: self.next_allocation_id,
            generation: self.next_generation,
            pool: pool_kind,
            start_page: start,
            page_count,
        };
        self.next_allocation_id = self.next_allocation_id.checked_add(1).unwrap_or(0);
        self.next_generation = self.next_generation.checked_add(1).unwrap_or(0);
        pool.allocated_pages = new_allocated_pages;
        self.allocations.insert(handle.id, AllocationRecord {
            handle,
            process_id,
            owner_live: true,
            cpu_refs: 0,
            device_refs: 0,
            gpu_refs: 0,
        });
        self.process_usage.insert(process_key, next_process_pages);
        Ok(handle)
    }

    fn checked_record(
        &self,
        handle: PhysicalPageAllocation,
    ) -> Result<&AllocationRecord, PhysicalMemoryError> {
        self.allocations.get(&handle.id)
            .filter(|record| record.handle == handle)
            .ok_or(PhysicalMemoryError::StaleAllocation)
    }

    fn checked_record_mut(
        &mut self,
        handle: PhysicalPageAllocation,
    ) -> Result<&mut AllocationRecord, PhysicalMemoryError> {
        self.allocations.get_mut(&handle.id)
            .filter(|record| record.handle == handle)
            .ok_or(PhysicalMemoryError::StaleAllocation)
    }

    pub fn retain(
        &mut self,
        handle: PhysicalPageAllocation,
        kind: PhysicalReferenceKind,
    ) -> Result<(), PhysicalMemoryError> {
        let record = self.checked_record_mut(handle)?;
        // Once the process owner retires the allocation, only its already-held
        // references may release. New mappings/submissions cannot resurrect it.
        if !record.owner_live {
            return Err(PhysicalMemoryError::InvalidState);
        }
        let refs = match kind {
            PhysicalReferenceKind::CpuMapping => &mut record.cpu_refs,
            PhysicalReferenceKind::DeviceMapping => &mut record.device_refs,
            PhysicalReferenceKind::GpuSubmission => &mut record.gpu_refs,
        };
        *refs = refs.checked_add(1).ok_or(PhysicalMemoryError::ReferenceOverflow)?;
        Ok(())
    }

    pub fn release_reference(
        &mut self,
        handle: PhysicalPageAllocation,
        kind: PhysicalReferenceKind,
    ) -> Result<(), PhysicalMemoryError> {
        let record = self.checked_record_mut(handle)?;
        let refs = match kind {
            PhysicalReferenceKind::CpuMapping => &mut record.cpu_refs,
            PhysicalReferenceKind::DeviceMapping => &mut record.device_refs,
            PhysicalReferenceKind::GpuSubmission => &mut record.gpu_refs,
        };
        *refs = refs.checked_sub(1).ok_or(PhysicalMemoryError::ReferenceUnderflow)?;
        self.reclaim_if_unowned(handle.id);
        Ok(())
    }

    /// Drop the process's owning reference. CPU/device/GPU mappings keep the
    /// physical run alive until each reference is explicitly retired.
    pub fn release_owner(
        &mut self,
        handle: PhysicalPageAllocation,
    ) -> Result<(), PhysicalMemoryError> {
        let record = self.checked_record_mut(handle)?;
        if !record.owner_live {
            return Err(PhysicalMemoryError::InvalidState);
        }
        record.owner_live = false;
        self.reclaim_if_unowned(handle.id);
        Ok(())
    }

    fn reclaim_if_unowned(&mut self, allocation_id: u64) {
        let Some(record) = self.allocations.get(&allocation_id).copied() else {
            return;
        };
        if record.owner_live || record.reference_count() != 0 {
            return;
        }
        self.allocations.remove(&allocation_id);

        let process_key = (record.process_id, record.handle.pool);
        if let Some(used_pages) = self.process_usage.get_mut(&process_key) {
            *used_pages = used_pages.saturating_sub(record.handle.page_count);
            if *used_pages == 0 {
                self.process_usage.remove(&process_key);
            }
        }

        let pool = &mut self.pools[record.handle.pool.index()];
        let range = PhysicalPageRange {
            start_page: record.handle.start_page,
            page_count: record.handle.page_count,
        };
        let insert_at = pool.free_ranges.partition_point(|free| free.start_page < range.start_page);
        let mut merged = range;
        if insert_at > 0 {
            let previous = pool.free_ranges[insert_at - 1];
            if previous.end_page() == Some(merged.start_page) {
                merged.start_page = previous.start_page;
                merged.page_count += previous.page_count;
                pool.free_ranges.remove(insert_at - 1);
            }
        }
        let next_index = pool.free_ranges.partition_point(|free| free.start_page < merged.start_page);
        if next_index < pool.free_ranges.len()
            && merged.end_page() == Some(pool.free_ranges[next_index].start_page)
        {
            merged.page_count += pool.free_ranges[next_index].page_count;
            pool.free_ranges.remove(next_index);
        }
        pool.free_ranges.insert(next_index, merged);
        pool.allocated_pages = pool.allocated_pages.saturating_sub(record.handle.page_count);
    }

    pub fn pool_stats(&self, pool_kind: HorizonMemoryPool) -> HorizonPoolStats {
        let pool = &self.pools[pool_kind.index()];
        HorizonPoolStats {
            total_pages: pool.total_pages,
            free_pages: pool.total_pages.saturating_sub(pool.allocated_pages),
            allocated_pages: pool.allocated_pages,
            live_allocations: self.allocations.values()
                .filter(|record| record.handle.pool == pool_kind).count(),
        }
    }

    pub fn allocation_reference_count(
        &self,
        handle: PhysicalPageAllocation,
    ) -> Result<u64, PhysicalMemoryError> {
        Ok(self.checked_record(handle)?.reference_count())
    }
}

pub fn abi_self_check() -> bool {
    HORIZON_PAGE_SIZE == 0x1000
        && SWITCH_1_GUEST_PHYSICAL_MEMORY_BYTES == 4 * 1024 * 1024 * 1024
        && SWITCH_1_GUEST_PHYSICAL_PAGE_COUNT == 1_048_576
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> HorizonPhysicalMemory {
        HorizonPhysicalMemory::new(1024, &[
            HorizonPoolRegion { pool: HorizonMemoryPool::Application, range: PhysicalPageRange { start_page: 0, page_count: 700 } },
            HorizonPoolRegion { pool: HorizonMemoryPool::Applet, range: PhysicalPageRange { start_page: 700, page_count: 100 } },
            HorizonPoolRegion { pool: HorizonMemoryPool::System, range: PhysicalPageRange { start_page: 800, page_count: 224 } },
        ]).expect("test setup must succeed")
    }

    #[test]
    fn rejects_overlapping_or_out_of_range_physical_pool_regions() {
        let overlap = [
            HorizonPoolRegion { pool: HorizonMemoryPool::Application, range: PhysicalPageRange { start_page: 0, page_count: 700 } },
            HorizonPoolRegion { pool: HorizonMemoryPool::Applet, range: PhysicalPageRange { start_page: 699, page_count: 100 } },
        ];
        assert_eq!(
            HorizonPhysicalMemory::new(1024, &overlap).err(),
            Some(PhysicalMemoryError::OverlappingRegions),
        );
    }

    #[test]
    fn pool_allocations_obey_process_limits_and_page_alignment() {
        let mut memory = manager();
        memory.set_process_limit(ProcessPoolLimit {
            process_id: 7,
            pool: HorizonMemoryPool::Application,
            maximum_pages: 64,
        }).expect("test setup must succeed");
        let pages = memory.allocate(7, HorizonMemoryPool::Application, 16, 16).expect("test setup must succeed");
        assert_eq!(pages.start_page % 16, 0);
        assert_eq!(
            memory.allocate(7, HorizonMemoryPool::Application, 49, 1),
            Err(PhysicalMemoryError::ProcessLimitExceeded),
        );
    }

    #[test]
    fn device_and_gpu_references_prevent_early_page_reclamation() {
        let mut memory = manager();
        let pages = memory.allocate(7, HorizonMemoryPool::Application, 32, 1).expect("test setup must succeed");
        memory.retain(pages, PhysicalReferenceKind::DeviceMapping).expect("test setup must succeed");
        memory.retain(pages, PhysicalReferenceKind::GpuSubmission).expect("test setup must succeed");
        memory.release_owner(pages).expect("test setup must succeed");
        assert_eq!(memory.pool_stats(HorizonMemoryPool::Application).allocated_pages, 32);
        memory.release_reference(pages, PhysicalReferenceKind::GpuSubmission).expect("test setup must succeed");
        assert_eq!(memory.pool_stats(HorizonMemoryPool::Application).allocated_pages, 32);
        memory.release_reference(pages, PhysicalReferenceKind::DeviceMapping).expect("test setup must succeed");
        assert_eq!(memory.pool_stats(HorizonMemoryPool::Application).allocated_pages, 0);
        assert_eq!(memory.pool_stats(HorizonMemoryPool::Application).free_pages, 700);
    }

    #[test]
    fn released_owner_cannot_acquire_new_mapping_or_submission_pins() {
        let mut memory = manager();
        let pages = memory.allocate(3, HorizonMemoryPool::Application, 8, 1)
            .expect("allocate physical pages");
        memory.retain(pages, PhysicalReferenceKind::GpuSubmission)
            .expect("retain in-flight submission");
        memory.release_owner(pages).expect("release process ownership");

        assert_eq!(
            memory.retain(pages, PhysicalReferenceKind::DeviceMapping),
            Err(PhysicalMemoryError::InvalidState),
        );
        assert_eq!(
            memory.allocation_reference_count(pages),
            Ok(1),
        );

        memory.release_reference(pages, PhysicalReferenceKind::GpuSubmission)
            .expect("retire in-flight submission");
        assert_eq!(
            memory.allocation_reference_count(pages),
            Err(PhysicalMemoryError::StaleAllocation),
        );
        assert_eq!(
            memory.pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
    }

    #[test]
    fn lowering_process_limit_below_live_usage_is_rejected() {
        let mut memory = manager();
        memory.set_process_limit(ProcessPoolLimit {
            process_id: 8,
            pool: HorizonMemoryPool::Application,
            maximum_pages: 32,
        }).expect("set initial process quota");
        let pages = memory.allocate(8, HorizonMemoryPool::Application, 24, 1)
            .expect("allocate within quota");
        assert_eq!(
            memory.set_process_limit(ProcessPoolLimit {
                process_id: 8,
                pool: HorizonMemoryPool::Application,
                maximum_pages: 16,
            }),
            Err(PhysicalMemoryError::ProcessLimitExceeded),
        );
        assert_eq!(
            memory.allocate(8, HorizonMemoryPool::Application, 9, 1),
            Err(PhysicalMemoryError::ProcessLimitExceeded),
        );
        memory.release_owner(pages).expect("release pages");
        memory.set_process_limit(ProcessPoolLimit {
            process_id: 8,
            pool: HorizonMemoryPool::Application,
            maximum_pages: 16,
        }).expect("lower quota after usage is released");
    }

    #[test]
    fn per_page_allocation_and_reclamation_keep_process_usage_exact() {
        let mut memory = manager();
        memory.set_process_limit(ProcessPoolLimit {
            process_id: 21,
            pool: HorizonMemoryPool::Application,
            maximum_pages: 700,
        }).expect("set process quota");

        let mut pages = Vec::new();
        pages.try_reserve_exact(512).expect("reserve test handles");
        for _ in 0..512 {
            pages.push(memory.allocate(21, HorizonMemoryPool::Application, 1, 1)
                .expect("allocate one guest page"));
        }
        assert_eq!(
            memory.allocate(21, HorizonMemoryPool::Application, 189, 1),
            Ok(PhysicalPageAllocation {
                id: 513,
                generation: 513,
                pool: HorizonMemoryPool::Application,
                start_page: 512,
                page_count: 189,
            }),
        );
        for handle in pages {
            memory.release_owner(handle).expect("release page");
        }
        let final_run = PhysicalPageAllocation {
            id: 513,
            generation: 513,
            pool: HorizonMemoryPool::Application,
            start_page: 512,
            page_count: 189,
        };
        memory.release_owner(final_run).expect("release final run");
        assert_eq!(
            memory.pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
    }

    #[test]
    fn released_adjacent_runs_coalesce_for_fragmentation_recovery() {
        let mut memory = manager();
        let a = memory.allocate(1, HorizonMemoryPool::Application, 100, 1).expect("test setup must succeed");
        let b = memory.allocate(1, HorizonMemoryPool::Application, 100, 1).expect("test setup must succeed");
        memory.release_owner(a).expect("test setup must succeed");
        memory.release_owner(b).expect("test setup must succeed");
        let combined = memory.allocate(2, HorizonMemoryPool::Application, 200, 1).expect("test setup must succeed");
        assert_eq!(combined.start_page, 0);
    }


    #[test]
    fn process_quota_remains_charged_until_gpu_references_retire() {
        let mut memory = manager();
        memory.set_process_limit(ProcessPoolLimit {
            process_id: 11,
            pool: HorizonMemoryPool::Application,
            maximum_pages: 32,
        }).expect("test process limit");
        let pages = memory.allocate(11, HorizonMemoryPool::Application, 32, 1)
            .expect("test physical allocation");
        memory.retain(pages, PhysicalReferenceKind::GpuSubmission)
            .expect("test GPU pin");
        memory.release_owner(pages).expect("release process owner");
        assert_eq!(
            memory.allocate(11, HorizonMemoryPool::Application, 1, 1),
            Err(PhysicalMemoryError::ProcessLimitExceeded),
        );
        memory.release_reference(pages, PhysicalReferenceKind::GpuSubmission)
            .expect("retire GPU pin");
        assert_eq!(
            memory.pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
        assert_eq!(
            memory.allocate(11, HorizonMemoryPool::Application, 32, 1)
                .expect("quota becomes reusable").page_count,
            32,
        );
    }

    #[test]
    fn retail_4gb_pool_map_matches_atmosphere_23_pool_sizes_and_nonsecure_minimum() {
        let memory = HorizonPhysicalMemory::switch1_retail_4gb_default()
            .expect("retail pool layout");
        assert_eq!(memory.physical_page_count(), SWITCH_1_GUEST_PHYSICAL_PAGE_COUNT);
        assert_eq!(
            memory.pool_stats(HorizonMemoryPool::Application).total_pages * HORIZON_PAGE_SIZE,
            SWITCH_1_RETAIL_APPLICATION_POOL_BYTES,
        );
        assert_eq!(
            memory.pool_stats(HorizonMemoryPool::Applet).total_pages * HORIZON_PAGE_SIZE,
            SWITCH_1_RETAIL_APPLET_POOL_BASE_BYTES
                - SWITCH_1_ATMOSPHERE_23_EXTRA_SYSTEM_BYTES,
        );
        assert_eq!(
            memory.pool_stats(HorizonMemoryPool::NonSecureSystem).total_pages * HORIZON_PAGE_SIZE,
            SWITCH_1_NONSECURE_SYSTEM_MINIMUM_BYTES,
        );
        assert_eq!(
            memory.pool_stats(HorizonMemoryPool::System).total_pages * HORIZON_PAGE_SIZE,
            SWITCH_1_GUEST_PHYSICAL_MEMORY_BYTES
                - SWITCH_1_RETAIL_APPLICATION_POOL_BYTES
                - (SWITCH_1_RETAIL_APPLET_POOL_BASE_BYTES
                    - SWITCH_1_ATMOSPHERE_23_EXTRA_SYSTEM_BYTES)
                - SWITCH_1_NONSECURE_SYSTEM_MINIMUM_BYTES,
        );
        assert_eq!(memory.reserved_page_count(), 0);
    }

    #[test]
    fn ktrace_buffer_is_reserved_outside_the_four_horizon_pools() {
        let memory = HorizonPhysicalMemory::switch1_retail_4gb_with_ktrace(true)
            .expect("KTrace-enabled retail pool layout");
        assert_eq!(
            memory.pool_stats(HorizonMemoryPool::Applet).total_pages * HORIZON_PAGE_SIZE,
            SWITCH_1_RETAIL_APPLET_POOL_BASE_BYTES
                - SWITCH_1_ATMOSPHERE_23_EXTRA_SYSTEM_BYTES
                - SWITCH_1_KTRACE_BUFFER_BYTES,
        );
        assert_eq!(
            memory.pool_stats(HorizonMemoryPool::NonSecureSystem).total_pages * HORIZON_PAGE_SIZE,
            SWITCH_1_NONSECURE_SYSTEM_MINIMUM_BYTES,
        );
        assert_eq!(
            memory.reserved_page_count() * HORIZON_PAGE_SIZE,
            SWITCH_1_KTRACE_BUFFER_BYTES,
        );
    }

    #[test]
    fn stale_handles_and_unbalanced_reference_releases_are_rejected() {
        let mut memory = manager();
        let pages = memory.allocate(1, HorizonMemoryPool::Application, 8, 1).expect("test setup must succeed");
        assert_eq!(
            memory.release_reference(pages, PhysicalReferenceKind::GpuSubmission),
            Err(PhysicalMemoryError::ReferenceUnderflow),
        );
        memory.release_owner(pages).expect("test setup must succeed");
        assert_eq!(
            memory.release_owner(pages),
            Err(PhysicalMemoryError::StaleAllocation),
        );
    }
}


fn lock_shared_physical_memory(
    memory: &SharedHorizonPhysicalMemory,
) -> MutexGuard<'_, HorizonPhysicalMemory> {
    memory.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// RAII owner for one guest-physical page run. The logical frames return to
/// their originating Horizon pool only when the last backing-page owner drops.
#[derive(Debug)]
pub(crate) struct PhysicalPageLease {
    memory: SharedHorizonPhysicalMemory,
    allocation: PhysicalPageAllocation,
    process_id: u64,
}

impl PhysicalPageLease {
    pub(crate) fn from_shared_allocation(
        memory: &SharedHorizonPhysicalMemory,
        allocation: PhysicalPageAllocation,
        process_id: u64,
    ) -> Self {
        Self { memory: memory.clone(), allocation, process_id }
    }

    pub(crate) fn try_allocate(
        memory: &SharedHorizonPhysicalMemory,
        process_id: u64,
        pool: HorizonMemoryPool,
        page_count: u64,
    ) -> Result<Self, PhysicalMemoryError> {
        let allocation = lock_shared_physical_memory(memory)
            .allocate(process_id, pool, page_count, 1)?;
        Ok(Self::from_shared_allocation(memory, allocation, process_id))
    }

    pub(crate) fn allocation(&self) -> PhysicalPageAllocation { self.allocation }

    /// Clone backing bytes into a distinct guest-physical run for an
    /// independent GuestMemory snapshot; aliases keep the original lease.
    pub(crate) fn try_clone(&self) -> Result<Self, PhysicalMemoryError> {
        Self::try_allocate(
            &self.memory,
            self.process_id,
            self.allocation.pool,
            self.allocation.page_count,
        )
    }

    pub(crate) fn retain(
        &self,
        kind: PhysicalReferenceKind,
    ) -> Result<PhysicalPageReferenceLease, PhysicalMemoryError> {
        lock_shared_physical_memory(&self.memory).retain(self.allocation, kind)?;
        Ok(PhysicalPageReferenceLease {
            memory: self.memory.clone(),
            allocation: self.allocation,
            kind,
        })
    }
}

impl Drop for PhysicalPageLease {
    fn drop(&mut self) {
        let _ = lock_shared_physical_memory(&self.memory).release_owner(self.allocation);
    }
}

/// A mapping/submission reference which prevents physical-frame reclamation
/// after the owning guest virtual mapping has been released.
#[derive(Debug)]
pub(crate) struct PhysicalPageReferenceLease {
    memory: SharedHorizonPhysicalMemory,
    allocation: PhysicalPageAllocation,
    kind: PhysicalReferenceKind,
}

impl Drop for PhysicalPageReferenceLease {
    fn drop(&mut self) {
        let _ = lock_shared_physical_memory(&self.memory)
            .release_reference(self.allocation, self.kind);
    }
}
