//! Guest memory-pool policy inspired by Atmosphère's Mesosphere/Stratosphere split.
//!
//! This is an Android userspace policy, not a replacement for the Switch kernel's
//! physical memory manager. This build uses a fixed 4 GiB guest ceiling;
//! Android host RAM is used only to constrain resident backing. The pool limits
//! are logical ceilings and are never eagerly reserved.

use std::alloc::Layout;
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard};
use crate::fallible_shared::FallibleShared;
use crate::horizon_physical_memory::{
    HorizonMemoryPool, PhysicalMemoryError, PhysicalPageLease, SharedHorizonPhysicalMemory,
};

pub const MIB: u64 = 1024 * 1024;
pub const GIB: u64 = 1024 * MIB;

pub const APPLICATION_EMERGENCY_BORROW_LIMIT_BYTES: u64 = 10 * MIB;
pub const APPLET_GAMEPLAY_MIN_BYTES: u64 = 16 * MIB;
pub const APPLET_GAMEPLAY_MAX_BYTES: u64 = 40 * MIB;
pub const APPLET_GAMEPLAY_DEFAULT_BYTES: u64 = APPLET_GAMEPLAY_MAX_BYTES;
pub const SYSTEM_CORE_DISCIPLINE_BYTES: u64 = 12_478_874; // 11.9 MiB
pub const SYSTEM_MOD_ASSET_HEAP_BYTES: u64 = 32 * MIB;
pub const MINIMUM_APPLICATION_GAMEPLAY_BYTES: u64 = 64 * MIB;
pub const DEFAULT_FATAL_CRASH_BUFFER_BYTES: u64 = 1024 * 1024;

pub const APPLICATION_POOL_4GB_BYTES: u64 = 3285 * MIB;
pub const APPLET_POOL_4GB_BYTES: u64 = 507 * MIB;
pub const MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES: u64 = 4 * GIB;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuestMemoryPoolError {
    InvalidBudget,
    BudgetTooSmall,
    InvalidAppletLimit,
    InvalidAllocationSize,
    PoolExhausted,
    EmergencyBorrowLimitExceeded,
    ArithmeticOverflow,
    AllocationFailure,
    PhysicalMemory(PhysicalMemoryError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestMemoryPoolPlan {
    /// Fixed Switch retail guest physical-memory ceiling for this Android build.
    pub guest_physical_limit_bytes: u64,
    /// Android's dynamic guest-resident budget after host reserve and low-memory checks.
    pub host_constrained_budget_bytes: u64,
    /// Total logical Application pool. This never exceeds the selected mode's upstream pool.
    pub application_pool_bytes: u64,
    /// Portion of Application reserved for bounded emergency borrowing (at most 10 MiB).
    pub application_emergency_borrow_bytes: u64,
    /// Protected Application budget passed to the guest address-space allocator.
    pub application_gameplay_bytes: u64,
    /// Gameplay allocation ceiling for UI, overlays and applet assets (16–40 MiB).
    pub applet_gameplay_bytes: u64,
    /// Separate system core and mod/asset heap ceilings.
    pub system_core_bytes: u64,
    pub system_mod_asset_heap_bytes: u64,
}

impl GuestMemoryPoolPlan {
    pub fn calculate(
        host_constrained_budget_bytes: u64,
        applet_gameplay_bytes: u64,
    ) -> Result<Self, GuestMemoryPoolError> {
        if host_constrained_budget_bytes == 0 {
            return Err(GuestMemoryPoolError::InvalidBudget);
        }
        if !(APPLET_GAMEPLAY_MIN_BYTES..=APPLET_GAMEPLAY_MAX_BYTES)
            .contains(&applet_gameplay_bytes)
        {
            return Err(GuestMemoryPoolError::InvalidAppletLimit);
        }

        let guest_physical_limit_bytes = MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES;
        let effective_budget = host_constrained_budget_bytes.min(guest_physical_limit_bytes);
        let system_bytes = SYSTEM_CORE_DISCIPLINE_BYTES
            .checked_add(SYSTEM_MOD_ASSET_HEAP_BYTES)
            .ok_or(GuestMemoryPoolError::ArithmeticOverflow)?;
        let non_application_reserve = applet_gameplay_bytes
            .checked_add(system_bytes)
            .ok_or(GuestMemoryPoolError::ArithmeticOverflow)?;
        let remaining_for_application = effective_budget
            .checked_sub(non_application_reserve)
            .ok_or(GuestMemoryPoolError::BudgetTooSmall)?;
        let application_pool_bytes = remaining_for_application
            .min(APPLICATION_POOL_4GB_BYTES);
        let application_emergency_borrow_bytes =
            application_pool_bytes.min(APPLICATION_EMERGENCY_BORROW_LIMIT_BYTES);
        let application_gameplay_bytes = application_pool_bytes
            .checked_sub(application_emergency_borrow_bytes)
            .ok_or(GuestMemoryPoolError::BudgetTooSmall)?;

        if application_gameplay_bytes < MINIMUM_APPLICATION_GAMEPLAY_BYTES {
            return Err(GuestMemoryPoolError::BudgetTooSmall);
        }

        Ok(Self {
            guest_physical_limit_bytes,
            host_constrained_budget_bytes: effective_budget,
            application_pool_bytes,
            application_emergency_borrow_bytes,
            application_gameplay_bytes,
            applet_gameplay_bytes,
            system_core_bytes: SYSTEM_CORE_DISCIPLINE_BYTES,
            system_mod_asset_heap_bytes: SYSTEM_MOD_ASSET_HEAP_BYTES,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestMemoryPoolSnapshot {
    pub application_gameplay_used_bytes: u64,
    pub application_emergency_borrowed_bytes: u64,
    pub applet_used_bytes: u64,
    pub system_core_used_bytes: u64,
    pub system_mod_asset_used_bytes: u64,
    pub fatal_crash_buffer_bytes: u64,
    pub applet_limit_bytes: u64,
    pub system_core_limit_bytes: u64,
    pub system_mod_asset_limit_bytes: u64,
    pub application_emergency_borrow_limit_bytes: u64,
    /// Current aggregate CPU-side admission ceiling across all three pools.
    pub backing_budget_limit_bytes: u64,
    /// Sum of live leases across Application, Applet and System pools.
    pub total_used_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AllocationClass {
    ApplicationGameplay,
    ApplicationEmergency,
    Applet,
    SystemCoreTemporary,
    SystemModAsset,
    FatalCrash,
}

#[derive(Debug)]
struct PoolLedger {
    plan: GuestMemoryPoolPlan,
    backing_budget_limit_bytes: u64,
    application_gameplay_used_bytes: u64,
    applet_limit_bytes: u64,
    application_emergency_borrowed_bytes: u64,
    applet_used_bytes: u64,
    system_core_used_bytes: u64,
    system_mod_asset_used_bytes: u64,
    fatal_crash_buffer_bytes: u64,
}

impl PoolLedger {
    fn checked_total_used_bytes(&self) -> Result<u64, GuestMemoryPoolError> {
        self.application_gameplay_used_bytes
            .checked_add(self.application_emergency_borrowed_bytes)
            .and_then(|total| total.checked_add(self.applet_used_bytes))
            .and_then(|total| total.checked_add(self.system_core_used_bytes))
            .and_then(|total| total.checked_add(self.system_mod_asset_used_bytes))
            .and_then(|total| total.checked_add(self.fatal_crash_buffer_bytes))
            .ok_or(GuestMemoryPoolError::ArithmeticOverflow)
    }

    fn total_used_bytes(&self) -> u64 {
        self.application_gameplay_used_bytes
            .saturating_add(self.application_emergency_borrowed_bytes)
            .saturating_add(self.applet_used_bytes)
            .saturating_add(self.system_core_used_bytes)
            .saturating_add(self.system_mod_asset_used_bytes)
            .saturating_add(self.fatal_crash_buffer_bytes)
    }

    fn snapshot(&self) -> GuestMemoryPoolSnapshot {
        GuestMemoryPoolSnapshot {
            application_gameplay_used_bytes: self.application_gameplay_used_bytes,
            application_emergency_borrowed_bytes: self.application_emergency_borrowed_bytes,
            applet_used_bytes: self.applet_used_bytes,
            system_core_used_bytes: self.system_core_used_bytes,
            system_mod_asset_used_bytes: self.system_mod_asset_used_bytes,
            fatal_crash_buffer_bytes: self.fatal_crash_buffer_bytes,
            applet_limit_bytes: self.applet_limit_bytes,
            system_core_limit_bytes: self.plan.system_core_bytes,
            system_mod_asset_limit_bytes: self.plan.system_mod_asset_heap_bytes,
            application_emergency_borrow_limit_bytes: self.plan.application_emergency_borrow_bytes,
            backing_budget_limit_bytes: self.backing_budget_limit_bytes,
            total_used_bytes: self.total_used_bytes(),
        }
    }

    fn reserve(&mut self, class: AllocationClass, bytes: u64) -> Result<(), GuestMemoryPoolError> {
        if bytes == 0 {
            return Err(GuestMemoryPoolError::InvalidAllocationSize);
        }
        // All pool classes share one aggregate CPU-side cap. This admission
        // check occurs before any class counter is mutated, so a cross-pool
        // failure is atomic and existing leases remain valid.
        let total_after = self.checked_total_used_bytes()?
            .checked_add(bytes)
            .ok_or(GuestMemoryPoolError::ArithmeticOverflow)?;
        if total_after > self.backing_budget_limit_bytes {
            return Err(GuestMemoryPoolError::PoolExhausted);
        }
        if matches!(class, AllocationClass::SystemCoreTemporary | AllocationClass::FatalCrash) {
            let combined = self.system_core_used_bytes
                .checked_add(self.fatal_crash_buffer_bytes)
                .and_then(|used| used.checked_add(bytes))
                .ok_or(GuestMemoryPoolError::ArithmeticOverflow)?;
            if combined > self.plan.system_core_bytes {
                return Err(GuestMemoryPoolError::PoolExhausted);
            }
        }
        let (used, limit) = match class {
            AllocationClass::ApplicationGameplay => (
                &mut self.application_gameplay_used_bytes,
                self.plan.application_gameplay_bytes,
            ),
            AllocationClass::ApplicationEmergency => (
                &mut self.application_emergency_borrowed_bytes,
                self.plan.application_emergency_borrow_bytes,
            ),
            AllocationClass::Applet => (&mut self.applet_used_bytes, self.applet_limit_bytes),
            AllocationClass::SystemCoreTemporary => (
                &mut self.system_core_used_bytes,
                self.plan.system_core_bytes,
            ),
            AllocationClass::SystemModAsset => (
                &mut self.system_mod_asset_used_bytes,
                self.plan.system_mod_asset_heap_bytes,
            ),
            AllocationClass::FatalCrash => (
                &mut self.fatal_crash_buffer_bytes,
                self.plan.system_core_bytes,
            ),
        };
        let next = used.checked_add(bytes).ok_or(GuestMemoryPoolError::ArithmeticOverflow)?;
        if next > limit {
            return Err(match class {
                AllocationClass::ApplicationEmergency => GuestMemoryPoolError::EmergencyBorrowLimitExceeded,
                _ => GuestMemoryPoolError::PoolExhausted,
            });
        }
        *used = next;
        Ok(())
    }

    fn release(&mut self, class: AllocationClass, bytes: u64) {
        let used = match class {
            AllocationClass::ApplicationGameplay => &mut self.application_gameplay_used_bytes,
            AllocationClass::ApplicationEmergency => &mut self.application_emergency_borrowed_bytes,
            AllocationClass::Applet => &mut self.applet_used_bytes,
            AllocationClass::SystemCoreTemporary => &mut self.system_core_used_bytes,
            AllocationClass::SystemModAsset => &mut self.system_mod_asset_used_bytes,
            AllocationClass::FatalCrash => &mut self.fatal_crash_buffer_bytes,
        };
        // A lease can only be released once. Saturating subtraction keeps Drop
        // panic-free if a future caller violates that invariant.
        *used = used.saturating_sub(bytes);
    }
}


fn physical_pool_for_class(class: AllocationClass) -> Option<HorizonMemoryPool> {
    match class {
        AllocationClass::ApplicationGameplay => None,
        AllocationClass::ApplicationEmergency => Some(HorizonMemoryPool::Application),
        AllocationClass::Applet => Some(HorizonMemoryPool::Applet),
        AllocationClass::SystemCoreTemporary
        | AllocationClass::SystemModAsset
        | AllocationClass::FatalCrash => Some(HorizonMemoryPool::System),
    }
}

fn map_physical_pool_error(error: PhysicalMemoryError) -> GuestMemoryPoolError {
    match error {
        PhysicalMemoryError::AllocationFailure => GuestMemoryPoolError::AllocationFailure,
        PhysicalMemoryError::PoolExhausted | PhysicalMemoryError::ProcessLimitExceeded =>
            GuestMemoryPoolError::PoolExhausted,
        other => GuestMemoryPoolError::PhysicalMemory(other),
    }
}

fn lock_ledger(ledger: &Mutex<PoolLedger>) -> MutexGuard<'_, PoolLedger> {
    ledger.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug)]
struct PoolLease {
    ledger: FallibleShared<Mutex<PoolLedger>>,
    class: AllocationClass,
    bytes: u64,
    /// Physical PFN lease for Applet/System/emergency/crash-owned buffers.
    /// Application guest pages use GuestMemory's own page lease instead.
    _physical: Option<PhysicalPageLease>,
}

impl Drop for PoolLease {
    fn drop(&mut self) {
        lock_ledger(&self.ledger).release(self.class, self.bytes);
    }
}

/// Quota-only reservation for temporary workspaces whose data is allocated by
/// an existing subsystem. Dropping it returns the reserved bytes on all paths.
#[derive(Debug)]
pub struct PoolReservation {
    _lease: PoolLease,
}

impl PoolLease {
    fn try_clone(&self) -> Result<Self, GuestMemoryPoolError> {
        lock_ledger(&self.ledger).reserve(self.class, self.bytes)?;
        let physical = match self._physical.as_ref() {
            Some(existing) => match existing.try_clone() {
                Ok(clone) => Some(clone),
                Err(error) => {
                    lock_ledger(&self.ledger).release(self.class, self.bytes);
                    return Err(map_physical_pool_error(error));
                }
            },
            None => None,
        };
        Ok(Self {
            ledger: self.ledger.clone(),
            class: self.class,
            bytes: self.bytes,
            _physical: physical,
        })
    }
}

impl PoolReservation {
    pub(crate) fn try_clone(&self) -> Result<Self, GuestMemoryPoolError> {
        Ok(Self { _lease: self._lease.try_clone()? })
    }
}

/// Owned host buffer whose quota is returned automatically when dropped.
#[derive(Debug)]
pub struct PoolBuffer {
    bytes: Vec<u8>,
    _lease: PoolLease,
}

impl PoolBuffer {
    fn try_new(
        ledger: &FallibleShared<Mutex<PoolLedger>>,
        class: AllocationClass,
        bytes: u64,
    ) -> Result<Self, GuestMemoryPoolError> {
        Self::try_new_with(ledger, class, bytes, |size| {
            let mut storage = Vec::new();
            storage.try_reserve_exact(size)
                .map_err(|_| GuestMemoryPoolError::AllocationFailure)?;
            storage.resize(size, 0);
            Ok(storage)
        })
    }

    fn try_new_with_physical(
        ledger: &FallibleShared<Mutex<PoolLedger>>,
        physical_memory: Option<&SharedHorizonPhysicalMemory>,
        process_id: u64,
        class: AllocationClass,
        bytes: u64,
    ) -> Result<Self, GuestMemoryPoolError> {
        Self::try_new_with_physical_and_allocator(
            ledger,
            physical_memory,
            process_id,
            class,
            bytes,
            |size| {
                let mut storage = Vec::new();
                storage.try_reserve_exact(size)
                    .map_err(|_| GuestMemoryPoolError::AllocationFailure)?;
                storage.resize(size, 0);
                Ok(storage)
            },
        )
    }

    fn try_new_with_physical_and_allocator(
        ledger: &FallibleShared<Mutex<PoolLedger>>,
        physical_memory: Option<&SharedHorizonPhysicalMemory>,
        process_id: u64,
        class: AllocationClass,
        bytes: u64,
        allocate: impl FnOnce(usize) -> Result<Vec<u8>, GuestMemoryPoolError>,
    ) -> Result<Self, GuestMemoryPoolError> {
        let size = usize::try_from(bytes).map_err(|_| GuestMemoryPoolError::AllocationFailure)?;
        let physical_request = match physical_memory {
            Some(_) => {
                let pool = physical_pool_for_class(class)
                    .ok_or(GuestMemoryPoolError::PhysicalMemory(PhysicalMemoryError::InvalidSize))?;
                let page_count = bytes.checked_add(crate::horizon_physical_memory::HORIZON_PAGE_SIZE - 1)
                    .ok_or(GuestMemoryPoolError::ArithmeticOverflow)?
                    / crate::horizon_physical_memory::HORIZON_PAGE_SIZE;
                Some((pool, page_count))
            }
            None => None,
        };
        lock_ledger(ledger).reserve(class, bytes)?;
        let physical = match (physical_memory, physical_request) {
            (Some(memory), Some((pool, page_count))) => {
                let result = memory.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .allocate(process_id, pool, page_count, 1);
                match result {
                    Ok(allocation) => Some(PhysicalPageLease::from_shared_allocation(
                        memory, allocation, process_id,
                    )),
                    Err(error) => {
                        lock_ledger(ledger).release(class, bytes);
                        return Err(map_physical_pool_error(error));
                    }
                }
            }
            (None, None) => None,
            _ => {
                lock_ledger(ledger).release(class, bytes);
                return Err(GuestMemoryPoolError::PhysicalMemory(PhysicalMemoryError::InvalidState));
            }
        };
        let lease = PoolLease {
            ledger: ledger.clone(),
            class,
            bytes,
            _physical: physical,
        };
        let storage = match allocate(size) {
            Ok(storage) => storage,
            Err(error) => return Err(error),
        };
        if storage.len() != size {
            return Err(GuestMemoryPoolError::AllocationFailure);
        }
        Ok(Self { bytes: storage, _lease: lease })
    }

    /// Injectable allocator boundary used to prove that a failed host allocation
    /// drops its already-acquired quota lease before returning to the caller.
    fn try_new_with(
        ledger: &FallibleShared<Mutex<PoolLedger>>,
        class: AllocationClass,
        bytes: u64,
        allocate: impl FnOnce(usize) -> Result<Vec<u8>, GuestMemoryPoolError>,
    ) -> Result<Self, GuestMemoryPoolError> {
        Self::try_new_with_physical_and_allocator(
            ledger, None, 0, class, bytes, allocate,
        )
    }

    pub fn len(&self) -> usize { self.bytes.len() }
    pub fn is_empty(&self) -> bool { self.bytes.is_empty() }
}

impl Deref for PoolBuffer {
    type Target = [u8];
    fn deref(&self) -> &Self::Target { &self.bytes }
}

impl DerefMut for PoolBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.bytes }
}

/// Runtime-owned, bounded allocation pools. Clones share accounting, so every
/// live buffer has one ledger and its lease releases exactly once.
#[derive(Clone, Debug)]
pub struct GuestMemoryPools {
    ledger: FallibleShared<Mutex<PoolLedger>>,
    horizon_physical_memory: Option<SharedHorizonPhysicalMemory>,
    horizon_process_id: u64,
}

impl GuestMemoryPools {
    fn try_new_with(
        plan: GuestMemoryPoolPlan,
        allocate: impl FnOnce(Layout) -> *mut u8,
    ) -> Result<Self, GuestMemoryPoolError> {
        let ledger = FallibleShared::try_new_with(Mutex::new(PoolLedger {
            plan,
            backing_budget_limit_bytes: plan.host_constrained_budget_bytes,
            application_gameplay_used_bytes: 0,
            applet_limit_bytes: plan.applet_gameplay_bytes,
            application_emergency_borrowed_bytes: 0,
            applet_used_bytes: 0,
            system_core_used_bytes: 0,
            system_mod_asset_used_bytes: 0,
            fatal_crash_buffer_bytes: 0,
        }), allocate)
        .map_err(|_| GuestMemoryPoolError::AllocationFailure)?;
        Ok(Self { ledger, horizon_physical_memory: None, horizon_process_id: 0 })
    }

    /// Create the shared pool ledger without an infallible host allocation.
    pub fn try_new(plan: GuestMemoryPoolPlan) -> Result<Self, GuestMemoryPoolError> {
        Self::try_new_with(plan, |layout| unsafe { std::alloc::alloc(layout) })
    }

    /// Test-only convenience constructor. Production launch and diagnostic
    /// paths must handle the recoverable allocation result from try_new().
    #[cfg(test)]
    pub fn new(plan: GuestMemoryPoolPlan) -> Self {
        Self::try_new(plan).expect("test pool ledger allocation must succeed")
    }

    pub(crate) fn attach_horizon_physical_memory(
        &mut self,
        physical_memory: SharedHorizonPhysicalMemory,
        process_id: u64,
    ) -> Result<(), GuestMemoryPoolError> {
        if process_id == 0 || self.horizon_physical_memory.is_some() {
            return Err(GuestMemoryPoolError::PhysicalMemory(PhysicalMemoryError::InvalidState));
        }
        self.horizon_physical_memory = Some(physical_memory);
        self.horizon_process_id = process_id;
        Ok(())
    }

    pub fn plan(&self) -> GuestMemoryPoolPlan {
        lock_ledger(&self.ledger).plan
    }

    pub fn snapshot(&self) -> GuestMemoryPoolSnapshot {
        lock_ledger(&self.ledger).snapshot()
    }

    /// Apply the dynamic CPU-side share from the same aggregate Android memory
    /// plan used by guest pages and native GPU backing. The cap never rises above
    /// this title's launch allocation; leases already issued are not invalidated.
    pub fn set_backing_budget_limit(
        &self,
        requested_bytes: u64,
    ) -> Result<(), GuestMemoryPoolError> {
        let mut ledger = lock_ledger(&self.ledger);
        let live_used = ledger.checked_total_used_bytes()?;
        let applied = requested_bytes.min(ledger.plan.host_constrained_budget_bytes);
        ledger.backing_budget_limit_bytes = applied;
        if live_used > applied {
            return Err(GuestMemoryPoolError::PoolExhausted);
        }
        Ok(())
    }

    /// Fast low-memory policy immediately shrinks the future Applet allocation
    /// ceiling to 16 MiB. Existing leases remain valid; if live usage is already
    /// above 16 MiB, no further Applet allocation succeeds until leases drain.
    pub fn apply_low_memory_pressure(&self) -> Result<(), GuestMemoryPoolError> {
        let mut ledger = lock_ledger(&self.ledger);
        ledger.applet_limit_bytes = APPLET_GAMEPLAY_MIN_BYTES;
        if ledger.applet_used_bytes > APPLET_GAMEPLAY_MIN_BYTES {
            return Err(GuestMemoryPoolError::PoolExhausted);
        }
        Ok(())
    }

    pub fn restore_applet_gameplay_limit(&self) {
        let mut ledger = lock_ledger(&self.ledger);
        ledger.applet_limit_bytes = ledger.plan.applet_gameplay_bytes;
    }

    /// Charge a lazily committed guest physical page to the Application pool.
    /// The returned lease must live as long as the page, including while cached.
    pub(crate) fn reserve_application_page(
        &self,
        bytes: u64,
    ) -> Result<PoolReservation, GuestMemoryPoolError> {
        lock_ledger(&self.ledger).reserve(AllocationClass::ApplicationGameplay, bytes)?;
        Ok(PoolReservation {
            _lease: PoolLease {
                ledger: self.ledger.clone(),
                class: AllocationClass::ApplicationGameplay,
                bytes,
                _physical: None,
            },
        })
    }

    pub fn allocate_applet_buffer(&self, bytes: u64) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new_with_physical(
            &self.ledger,
            self.horizon_physical_memory.as_ref(),
            self.horizon_process_id,
            AllocationClass::Applet,
            bytes,
        )
    }

    /// Allocate from the 32 MiB System base heap for mod/asset redirection.
    pub fn allocate_system_mod_asset_buffer(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new_with_physical(
            &self.ledger,
            self.horizon_physical_memory.as_ref(),
            self.horizon_process_id,
            AllocationClass::SystemModAsset,
            bytes,
        )
    }

    /// Temporary memlet-style borrow. The buffer is zero-initialized and its
    /// quota is returned automatically on every exit path, including errors.
    pub fn borrow_system_temporary(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new_with_physical(
            &self.ledger,
            self.horizon_physical_memory.as_ref(),
            self.horizon_process_id,
            AllocationClass::SystemCoreTemporary,
            bytes,
        )
    }

    /// Reserve System-core quota around a subsystem's own temporary allocations,
    /// without allocating a second buffer or duplicating the workspace in memory.
    pub fn reserve_system_temporary(
        &self,
        bytes: u64,
    ) -> Result<PoolReservation, GuestMemoryPoolError> {
        let page_count = if self.horizon_physical_memory.is_some() {
            Some(
                bytes.checked_add(crate::horizon_physical_memory::HORIZON_PAGE_SIZE - 1)
                    .ok_or(GuestMemoryPoolError::ArithmeticOverflow)?
                    / crate::horizon_physical_memory::HORIZON_PAGE_SIZE,
            )
        } else {
            None
        };
        lock_ledger(&self.ledger).reserve(AllocationClass::SystemCoreTemporary, bytes)?;
        let physical = match self.horizon_physical_memory.as_ref() {
            Some(memory) => {
                let page_count = page_count.ok_or(GuestMemoryPoolError::ArithmeticOverflow)?;
                let allocation = memory.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .allocate(
                        self.horizon_process_id,
                        HorizonMemoryPool::System,
                        page_count,
                        1,
                    )
                    .map_err(map_physical_pool_error);
                match allocation {
                    Ok(allocation) => Some(PhysicalPageLease::from_shared_allocation(
                        memory, allocation, self.horizon_process_id,
                    )),
                    Err(error) => {
                        lock_ledger(&self.ledger).release(AllocationClass::SystemCoreTemporary, bytes);
                        return Err(error);
                    }
                }
            }
            None => None,
        };
        Ok(PoolReservation {
            _lease: PoolLease {
                ledger: self.ledger.clone(),
                class: AllocationClass::SystemCoreTemporary,
                bytes,
                _physical: physical,
            },
        })
    }

    /// The only permitted emergency borrow from the protected Application pool.
    /// The aggregate live borrow is bounded to 10 MiB and is released on Drop.
    pub fn borrow_application_emergency(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new_with_physical(
            &self.ledger,
            self.horizon_physical_memory.as_ref(),
            self.horizon_process_id,
            AllocationClass::ApplicationEmergency,
            bytes,
        )
    }

    /// Allocate fatal/crash data only when a fault is being captured. The default
    /// buffer is 1 MiB; no crash-buffer memory is retained by this manager at idle.
    pub fn allocate_fatal_crash_buffer(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new_with_physical(
            &self.ledger,
            self.horizon_physical_memory.as_ref(),
            self.horizon_process_id,
            AllocationClass::FatalCrash,
            bytes,
        )
    }
}


/// Pure Rust ABI and fixed-policy guard for the shared pool ledger.
pub fn abi_self_check() -> bool {
    MIB == 1024 * 1024
        && GIB == 1024 * MIB
        && MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES == 4 * GIB
        && APPLICATION_EMERGENCY_BORROW_LIMIT_BYTES == 10 * MIB
        && APPLET_GAMEPLAY_MIN_BYTES == 16 * MIB
        && APPLET_GAMEPLAY_DEFAULT_BYTES == 40 * MIB
        && SYSTEM_MOD_ASSET_HEAP_BYTES == 32 * MIB
        && SYSTEM_CORE_DISCIPLINE_BYTES == 12_478_874
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use crate::horizon_physical_memory::HorizonPhysicalMemory;

    fn four_gib_plan() -> GuestMemoryPoolPlan {
        GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).expect("4 GiB plan must be valid")
    }

    fn test_horizon_physical_memory() -> SharedHorizonPhysicalMemory {
        let mut physical = HorizonPhysicalMemory::new(64, &[
            crate::horizon_physical_memory::HorizonPoolRegion {
                pool: HorizonMemoryPool::Application,
                range: crate::horizon_physical_memory::PhysicalPageRange {
                    start_page: 0,
                    page_count: 32,
                },
            },
            crate::horizon_physical_memory::HorizonPoolRegion {
                pool: HorizonMemoryPool::Applet,
                range: crate::horizon_physical_memory::PhysicalPageRange {
                    start_page: 32,
                    page_count: 16,
                },
            },
            crate::horizon_physical_memory::HorizonPoolRegion {
                pool: HorizonMemoryPool::System,
                range: crate::horizon_physical_memory::PhysicalPageRange {
                    start_page: 48,
                    page_count: 16,
                },
            },
        ]).expect("test Horizon PFN layout");
        for (pool, maximum_pages) in [
            (HorizonMemoryPool::Application, 32),
            (HorizonMemoryPool::Applet, 16),
            (HorizonMemoryPool::System, 16),
        ] {
            physical.set_process_limit(crate::horizon_physical_memory::ProcessPoolLimit {
                process_id: 77,
                pool,
                maximum_pages,
            }).expect("test per-process Horizon pool limit");
        }
        physical.into_shared().expect("shared test Horizon PFN manager")
    }

    #[test]
    fn applet_and_system_pool_buffers_hold_matching_horizon_pfn_leases() {
        let physical = test_horizon_physical_memory();
        let mut pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        pools.attach_horizon_physical_memory(physical.clone(), 77).unwrap();

        let applet = pools.allocate_applet_buffer(4097).unwrap();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Applet).allocated_pages,
            2,
        );
        drop(applet);
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Applet).allocated_pages,
            0,
        );

        let mod_asset = pools.allocate_system_mod_asset_buffer(4096).unwrap();
        let temporary = pools.borrow_system_temporary(1).unwrap();
        let system_reservation = pools.reserve_system_temporary(4097).unwrap();
        let cloned_reservation = system_reservation.try_clone().unwrap();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::System).allocated_pages,
            6,
        );
        drop(mod_asset);
        drop(temporary);
        drop(system_reservation);
        drop(cloned_reservation);
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::System).allocated_pages,
            0,
        );
    }

    #[test]
    fn physical_pool_exhaustion_rolls_back_applet_and_system_quota() {
        let mut physical = HorizonPhysicalMemory::new(4, &[
            crate::horizon_physical_memory::HorizonPoolRegion {
                pool: HorizonMemoryPool::Application,
                range: crate::horizon_physical_memory::PhysicalPageRange { start_page: 0, page_count: 2 },
            },
            crate::horizon_physical_memory::HorizonPoolRegion {
                pool: HorizonMemoryPool::Applet,
                range: crate::horizon_physical_memory::PhysicalPageRange { start_page: 2, page_count: 1 },
            },
            crate::horizon_physical_memory::HorizonPoolRegion {
                pool: HorizonMemoryPool::System,
                range: crate::horizon_physical_memory::PhysicalPageRange { start_page: 3, page_count: 1 },
            },
        ]).expect("small test PFN layout");
        for (pool, maximum_pages) in [
            (HorizonMemoryPool::Application, 2),
            (HorizonMemoryPool::Applet, 1),
            (HorizonMemoryPool::System, 1),
        ] {
            physical.set_process_limit(crate::horizon_physical_memory::ProcessPoolLimit {
                process_id: 78,
                pool,
                maximum_pages,
            }).expect("small test pool limit");
        }
        let physical = physical.into_shared().expect("shared test PFNs");
        let mut pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        pools.attach_horizon_physical_memory(physical.clone(), 78).unwrap();

        let applet = pools.allocate_applet_buffer(4096).unwrap();
        assert_eq!(
            pools.allocate_applet_buffer(1).err(),
            Some(GuestMemoryPoolError::PoolExhausted),
        );
        assert_eq!(pools.snapshot().applet_used_bytes, 4096);
        drop(applet);
        assert_eq!(pools.snapshot().applet_used_bytes, 0);
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Applet).allocated_pages,
            0,
        );

        let system_reservation = pools.reserve_system_temporary(4096).unwrap();
        assert_eq!(
            system_reservation.try_clone().err(),
            Some(GuestMemoryPoolError::PoolExhausted),
        );
        assert_eq!(pools.snapshot().system_core_used_bytes, 4096);
        drop(system_reservation);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::System).allocated_pages,
            0,
        );
    }

    #[test]
    fn application_emergency_buffer_uses_application_pfns_and_releases_them() {
        let physical = test_horizon_physical_memory();
        let mut pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        pools.attach_horizon_physical_memory(physical.clone(), 77).unwrap();
        let emergency = pools.borrow_application_emergency(8192).unwrap();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            2,
        );
        drop(emergency);
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
        );
    }

    #[test]
    fn fixed_four_gib_plan_preserves_application_applet_and_system_limits() {
        let plan = four_gib_plan();
        assert_eq!(plan.guest_physical_limit_bytes, 4 * GIB);
        assert_eq!(plan.application_pool_bytes, APPLICATION_POOL_4GB_BYTES);
        assert_eq!(plan.application_emergency_borrow_bytes, 10 * MIB);
        assert_eq!(
            plan.application_gameplay_bytes + plan.application_emergency_borrow_bytes,
            plan.application_pool_bytes,
        );
        assert_eq!(plan.applet_gameplay_bytes, 40 * MIB);
        assert_eq!(plan.system_core_bytes, SYSTEM_CORE_DISCIPLINE_BYTES);
        assert_eq!(plan.system_mod_asset_heap_bytes, 32 * MIB);
    }

    #[test]
    fn pool_plan_rejects_invalid_host_budgets_and_applet_limits() {
        assert_eq!(
            GuestMemoryPoolPlan::calculate(0, APPLET_GAMEPLAY_DEFAULT_BYTES),
            Err(GuestMemoryPoolError::InvalidBudget),
        );
        assert_eq!(
            GuestMemoryPoolPlan::calculate(4 * GIB, APPLET_GAMEPLAY_MIN_BYTES - 1),
            Err(GuestMemoryPoolError::InvalidAppletLimit),
        );
        assert_eq!(
            GuestMemoryPoolPlan::calculate(4 * GIB, APPLET_GAMEPLAY_MAX_BYTES + 1),
            Err(GuestMemoryPoolError::InvalidAppletLimit),
        );
        assert_eq!(
            GuestMemoryPoolPlan::calculate(64 * MIB, APPLET_GAMEPLAY_DEFAULT_BYTES),
            Err(GuestMemoryPoolError::BudgetTooSmall),
        );
    }

    #[test]
    fn application_page_reservation_is_charged_until_its_last_lease_drops() {
        let pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        let first = pools.reserve_application_page(4096).unwrap();
        let second = first.try_clone().unwrap();
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 8192);
        drop(first);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 4096);
        drop(second);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 0);
    }

    #[test]
    fn applet_low_memory_clamps_new_allocations_without_invalidating_live_buffers() {
        let pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        let live = pools.allocate_applet_buffer(APPLET_GAMEPLAY_MAX_BYTES).unwrap();
        assert_eq!(live.len() as u64, APPLET_GAMEPLAY_MAX_BYTES);
        assert_eq!(
            pools.apply_low_memory_pressure(),
            Err(GuestMemoryPoolError::PoolExhausted),
        );
        assert_eq!(
            pools.allocate_applet_buffer(1).err(),
            Some(GuestMemoryPoolError::PoolExhausted),
        );
        drop(live);
        let small = pools.allocate_applet_buffer(APPLET_GAMEPLAY_MIN_BYTES).unwrap();
        assert_eq!(small.len() as u64, APPLET_GAMEPLAY_MIN_BYTES);
        pools.restore_applet_gameplay_limit();
        let remainder = pools.allocate_applet_buffer(
            APPLET_GAMEPLAY_MAX_BYTES - APPLET_GAMEPLAY_MIN_BYTES,
        ).unwrap();
        assert_eq!(
            pools.snapshot().applet_used_bytes,
            APPLET_GAMEPLAY_MAX_BYTES,
        );
        drop((small, remainder));
        assert_eq!(pools.snapshot().applet_used_bytes, 0);
    }

    #[test]
    fn system_temporary_fatal_and_mod_asset_allocations_have_separate_limits() {
        let pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        let temporary = pools.borrow_system_temporary(10 * MIB).unwrap();
        let fatal = pools.allocate_fatal_crash_buffer(2 * MIB);
        assert_eq!(fatal.err(), Some(GuestMemoryPoolError::PoolExhausted));
        drop(temporary);
        let fatal = pools.allocate_fatal_crash_buffer(1024 * 1024).unwrap();
        let temporary = pools.borrow_system_temporary(10 * MIB).unwrap();
        let mod_assets = pools.allocate_system_mod_asset_buffer(32 * MIB).unwrap();
        assert_eq!(mod_assets.len() as u64, 32 * MIB);
        assert_eq!(
            pools.allocate_system_mod_asset_buffer(1).err(),
            Some(GuestMemoryPoolError::PoolExhausted),
        );
        drop((fatal, temporary, mod_assets));
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
        assert_eq!(pools.snapshot().fatal_crash_buffer_bytes, 0);
        assert_eq!(pools.snapshot().system_mod_asset_used_bytes, 0);
    }

    #[test]
    fn emergency_application_borrow_is_bounded_and_released_on_drop() {
        let pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        let emergency = pools.borrow_application_emergency(10 * MIB).unwrap();
        assert_eq!(
            pools.borrow_application_emergency(1).err(),
            Some(GuestMemoryPoolError::EmergencyBorrowLimitExceeded),
        );
        drop(emergency);
        assert_eq!(pools.snapshot().application_emergency_borrowed_bytes, 0);
    }

    #[test]
    fn concurrent_applet_reservations_never_exceed_the_shared_pool_limit() {
        let pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        let barrier = Arc::new(Barrier::new(5));
        let mut workers = Vec::new();
        for _ in 0..4 {
            let pools = pools.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                let allocation = pools.allocate_applet_buffer(16 * MIB);
                barrier.wait();
                allocation.is_ok()
            }));
        }
        barrier.wait();
        assert!(pools.snapshot().applet_used_bytes <= APPLET_GAMEPLAY_DEFAULT_BYTES);
        let successes = workers.into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|succeeded| *succeeded)
            .count();
        assert!(successes <= 2);
        assert_eq!(pools.snapshot().applet_used_bytes, 0);
    }

    #[test]
    fn dynamic_cpu_limit_covers_application_applet_and_system_leases_together() {
        let pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        let application = pools.reserve_application_page(64 * MIB).unwrap();
        let applet = pools.allocate_applet_buffer(20 * MIB).unwrap();
        let system = pools.allocate_system_mod_asset_buffer(12 * MIB).unwrap();

        assert_eq!(pools.snapshot().total_used_bytes, 96 * MIB);
        assert_eq!(
            pools.set_backing_budget_limit(80 * MIB),
            Err(GuestMemoryPoolError::PoolExhausted),
        );
        let reduced = pools.snapshot();
        assert_eq!(reduced.backing_budget_limit_bytes, 80 * MIB);
        assert_eq!(reduced.total_used_bytes, 96 * MIB);

        assert_eq!(
            pools.allocate_applet_buffer(1).err(),
            Some(GuestMemoryPoolError::PoolExhausted),
        );
        assert_eq!(
            pools.allocate_system_mod_asset_buffer(1).err(),
            Some(GuestMemoryPoolError::PoolExhausted),
        );
        drop(application);
        assert_eq!(pools.snapshot().total_used_bytes, 32 * MIB);

        let more_applet = pools.allocate_applet_buffer(8 * MIB).unwrap();
        assert_eq!(pools.snapshot().total_used_bytes, 40 * MIB);
        drop((applet, system, more_applet));
        assert_eq!(pools.snapshot().total_used_bytes, 0);
    }

    #[test]
    fn concurrent_allocations_from_different_pools_share_one_aggregate_cap() {
        let pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        pools.set_backing_budget_limit(32 * MIB).unwrap();
        let barrier = Arc::new(Barrier::new(4));
        let release_barrier = Arc::new(Barrier::new(4));
        let app = pools.clone();
        let applet = pools.clone();
        let system = pools.clone();
        let first_barrier = barrier.clone();
        let second_barrier = barrier.clone();
        let third_barrier = barrier.clone();
        let first_release = release_barrier.clone();
        let second_release = release_barrier.clone();
        let third_release = release_barrier.clone();

        let first = std::thread::spawn(move || {
            let allocation = app.reserve_application_page(32 * MIB);
            let succeeded = allocation.is_ok();
            first_barrier.wait();
            first_release.wait();
            succeeded
        });
        let second = std::thread::spawn(move || {
            let allocation = applet.allocate_applet_buffer(32 * MIB);
            let succeeded = allocation.is_ok();
            second_barrier.wait();
            second_release.wait();
            succeeded
        });
        let third = std::thread::spawn(move || {
            let allocation = system.allocate_system_mod_asset_buffer(32 * MIB);
            let succeeded = allocation.is_ok();
            third_barrier.wait();
            third_release.wait();
            succeeded
        });

        barrier.wait();
        assert_eq!(pools.snapshot().total_used_bytes, 32 * MIB);
        release_barrier.wait();
        let successes = [first.join().unwrap(), second.join().unwrap(), third.join().unwrap()]
            .into_iter()
            .filter(|succeeded| *succeeded)
            .count();
        assert_eq!(successes, 1);
        assert_eq!(pools.snapshot().total_used_bytes, 0);
    }

    #[test]
    fn failed_host_buffer_allocation_releases_its_pool_lease() {
        let pools = GuestMemoryPools::try_new(four_gib_plan()).unwrap();
        let failure = PoolBuffer::try_new_with(
            &pools.ledger,
            AllocationClass::Applet,
            1024,
            |_size| Err(GuestMemoryPoolError::AllocationFailure),
        );
        assert_eq!(failure.err(), Some(GuestMemoryPoolError::AllocationFailure));
        assert_eq!(pools.snapshot().applet_used_bytes, 0);
    }
}
