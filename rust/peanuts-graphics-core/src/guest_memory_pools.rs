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
use std::sync::atomic::Ordering;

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
    application_gameplay_used_bytes: u64,
    applet_limit_bytes: u64,
    application_emergency_borrowed_bytes: u64,
    applet_used_bytes: u64,
    system_core_used_bytes: u64,
    system_mod_asset_used_bytes: u64,
    fatal_crash_buffer_bytes: u64,
}

impl PoolLedger {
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
        }
    }

    fn reserve(&mut self, class: AllocationClass, bytes: u64) -> Result<(), GuestMemoryPoolError> {
        if bytes == 0 {
            return Err(GuestMemoryPoolError::InvalidAllocationSize);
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

fn lock_ledger(ledger: &Mutex<PoolLedger>) -> MutexGuard<'_, PoolLedger> {
    ledger.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug)]
struct PoolLease {
    ledger: FallibleShared<Mutex<PoolLedger>>,
    class: AllocationClass,
    bytes: u64,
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
        Ok(Self {
            ledger: self.ledger.clone(),
            class: self.class,
            bytes: self.bytes,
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

    /// Injectable allocator boundary used to prove that a failed host allocation
    /// drops its already-acquired quota lease before returning to the caller.
    fn try_new_with(
        ledger: &FallibleShared<Mutex<PoolLedger>>,
        class: AllocationClass,
        bytes: u64,
        allocate: impl FnOnce(usize) -> Result<Vec<u8>, GuestMemoryPoolError>,
    ) -> Result<Self, GuestMemoryPoolError> {
        let size = usize::try_from(bytes).map_err(|_| GuestMemoryPoolError::AllocationFailure)?;
        lock_ledger(ledger).reserve(class, bytes)?;
        let lease = PoolLease { ledger: ledger.clone(), class, bytes };
        let storage = allocate(size)?;
        if storage.len() != size {
            return Err(GuestMemoryPoolError::AllocationFailure);
        }
        Ok(Self { bytes: storage, _lease: lease })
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
}

impl GuestMemoryPools {
    fn try_new_with(
        plan: GuestMemoryPoolPlan,
        allocate: impl FnOnce(Layout) -> *mut u8,
    ) -> Result<Self, GuestMemoryPoolError> {
        let ledger = FallibleShared::try_new_with(Mutex::new(PoolLedger {
            plan,
            application_gameplay_used_bytes: 0,
            applet_limit_bytes: plan.applet_gameplay_bytes,
            application_emergency_borrowed_bytes: 0,
            applet_used_bytes: 0,
            system_core_used_bytes: 0,
            system_mod_asset_used_bytes: 0,
            fatal_crash_buffer_bytes: 0,
        }), allocate)
        .map_err(|_| GuestMemoryPoolError::AllocationFailure)?;
        Ok(Self { ledger })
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

    pub fn plan(&self) -> GuestMemoryPoolPlan {
        lock_ledger(&self.ledger).plan
    }

    pub fn snapshot(&self) -> GuestMemoryPoolSnapshot {
        lock_ledger(&self.ledger).snapshot()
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
            },
        })
    }

    pub fn allocate_applet_buffer(&self, bytes: u64) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new(&self.ledger, AllocationClass::Applet, bytes)
    }

    /// Allocate from the 32 MiB System base heap for mod/asset redirection.
    pub fn allocate_system_mod_asset_buffer(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new(&self.ledger, AllocationClass::SystemModAsset, bytes)
    }

    /// Temporary memlet-style borrow. The buffer is zero-initialized and its
    /// quota is returned automatically on every exit path, including errors.
    pub fn borrow_system_temporary(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new(&self.ledger, AllocationClass::SystemCoreTemporary, bytes)
    }

    /// Reserve System-core quota around a subsystem's own temporary allocations,
    /// without allocating a second buffer or duplicating the workspace in memory.
    pub fn reserve_system_temporary(
        &self,
        bytes: u64,
    ) -> Result<PoolReservation, GuestMemoryPoolError> {
        lock_ledger(&self.ledger).reserve(AllocationClass::SystemCoreTemporary, bytes)?;
        Ok(PoolReservation {
            _lease: PoolLease {
                ledger: self.ledger.clone(),
                class: AllocationClass::SystemCoreTemporary,
                bytes,
            },
        })
    }

    /// The only permitted emergency borrow from the protected Application pool.
    /// The aggregate live borrow is bounded to 10 MiB and is released on Drop.
    pub fn borrow_application_emergency(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new(&self.ledger, AllocationClass::ApplicationEmergency, bytes)
    }

    /// Allocate fatal/crash data only when a fault is being captured. The default
    /// buffer is 1 MiB; no crash-buffer memory is retained by this manager at idle.
    pub fn allocate_fatal_crash_buffer(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, GuestMemoryPoolError> {
        PoolBuffer::try_new(&self.ledger, AllocationClass::FatalCrash, bytes)
    }
}

/// Stable report for the real Rust guest-memory pool diagnostic invoked by Android JNI.
/// Every flag describes an operation against a fresh GuestMemoryPools ledger.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GuestMemoryPoolDeviceDiagnosticReport {
    pub abi_version: u32,
    pub status: i32,
    pub checks_requested: u32,
    pub checks_passed: u32,
    pub application_exhaustion_verified: u32,
    pub applet_exhaustion_verified: u32,
    pub system_core_exhaustion_verified: u32,
    pub system_mod_asset_exhaustion_verified: u32,
    pub emergency_limit_verified: u32,
    pub overflow_rejected: u32,
    pub allocation_failure_rollback_verified: u32,
    pub concurrent_accounting_verified: u32,
    pub low_memory_lease_preserved: u32,
    pub reclamation_verified: u32,
    pub cloned_ledger_shared: u32,
    pub final_accounting_zero: u32,
}

fn diagnostic_plan(application_gameplay_bytes: u64) -> GuestMemoryPoolPlan {
    GuestMemoryPoolPlan {
        guest_physical_limit_bytes: MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
        host_constrained_budget_bytes: 256 * MIB,
        application_pool_bytes: application_gameplay_bytes + 16 * 1024,
        application_emergency_borrow_bytes: 16 * 1024,
        application_gameplay_bytes,
        applet_gameplay_bytes: APPLET_GAMEPLAY_DEFAULT_BYTES,
        system_core_bytes: SYSTEM_CORE_DISCIPLINE_BYTES,
        system_mod_asset_heap_bytes: SYSTEM_MOD_ASSET_HEAP_BYTES,
    }
}

fn record_diagnostic(report: &mut GuestMemoryPoolDeviceDiagnosticReport, passed: bool) -> u32 {
    report.checks_requested = report.checks_requested.saturating_add(1);
    if passed {
        report.checks_passed = report.checks_passed.saturating_add(1);
        1
    } else {
        0
    }
}

/// Validate the stable diagnostic report layout used by the Android C ABI.
pub fn abi_self_check() -> bool {
    core::mem::size_of::<GuestMemoryPoolDeviceDiagnosticReport>() == 64
        && core::mem::align_of::<GuestMemoryPoolDeviceDiagnosticReport>() == 4
}

fn run_guest_memory_pool_device_diagnostics() -> GuestMemoryPoolDeviceDiagnosticReport {
    const ABI_VERSION: u32 = 1;
    const APPLICATION_TEST_BYTES: u64 = 112 * 1024;
    let mut report = GuestMemoryPoolDeviceDiagnosticReport {
        abi_version: ABI_VERSION,
        ..GuestMemoryPoolDeviceDiagnosticReport::default()
    };
    let pools = match GuestMemoryPools::try_new(diagnostic_plan(APPLICATION_TEST_BYTES)) {
        Ok(pools) => pools,
        Err(_) => {
            report.status = -1;
            return report;
        }
    };

    let application = pools.reserve_application_page(APPLICATION_TEST_BYTES);

    let application_ok = match application {
        Ok(lease) => {
            let exhausted = matches!(
                pools.reserve_application_page(1),
                Err(GuestMemoryPoolError::PoolExhausted)
            );
            let exact = pools.snapshot().application_gameplay_used_bytes == APPLICATION_TEST_BYTES;
            drop(lease);
            exhausted && exact && pools.snapshot().application_gameplay_used_bytes == 0
        }
        Err(_) => false,
    };
    report.application_exhaustion_verified =
        record_diagnostic(&mut report, application_ok);

    let applet_ok = match pools.allocate_applet_buffer(APPLET_GAMEPLAY_DEFAULT_BYTES) {
        Ok(buffer) => {
            let exhausted = matches!(
                pools.allocate_applet_buffer(1),
                Err(GuestMemoryPoolError::PoolExhausted)
            );
            let exact = buffer.len() as u64 == APPLET_GAMEPLAY_DEFAULT_BYTES
                && pools.snapshot().applet_used_bytes == APPLET_GAMEPLAY_DEFAULT_BYTES;
            drop(buffer);
            exhausted && exact && pools.snapshot().applet_used_bytes == 0
        }
        Err(_) => false,
    };
    report.applet_exhaustion_verified = record_diagnostic(&mut report, applet_ok);

    let system_core_ok = match pools.borrow_system_temporary(SYSTEM_CORE_DISCIPLINE_BYTES) {
        Ok(buffer) => {
            let exhausted = matches!(
                pools.borrow_system_temporary(1),
                Err(GuestMemoryPoolError::PoolExhausted)
            );
            let exact = buffer.len() as u64 == SYSTEM_CORE_DISCIPLINE_BYTES
                && pools.snapshot().system_core_used_bytes == SYSTEM_CORE_DISCIPLINE_BYTES;
            drop(buffer);
            exhausted && exact && pools.snapshot().system_core_used_bytes == 0
        }
        Err(_) => false,
    };
    report.system_core_exhaustion_verified =
        record_diagnostic(&mut report, system_core_ok);

    let system_mod_ok = match pools.allocate_system_mod_asset_buffer(SYSTEM_MOD_ASSET_HEAP_BYTES) {
        Ok(buffer) => {
            let exhausted = matches!(
                pools.allocate_system_mod_asset_buffer(1),
                Err(GuestMemoryPoolError::PoolExhausted)
            );
            let exact = buffer.len() as u64 == SYSTEM_MOD_ASSET_HEAP_BYTES
                && pools.snapshot().system_mod_asset_used_bytes == SYSTEM_MOD_ASSET_HEAP_BYTES;
            drop(buffer);
            exhausted && exact && pools.snapshot().system_mod_asset_used_bytes == 0
        }
        Err(_) => false,
    };
    report.system_mod_asset_exhaustion_verified =
        record_diagnostic(&mut report, system_mod_ok);

    let emergency_ok = match pools.borrow_application_emergency(16 * 1024) {
        Ok(buffer) => {
            let rejected = matches!(
                pools.borrow_application_emergency(1),
                Err(GuestMemoryPoolError::EmergencyBorrowLimitExceeded)
            );
            let exact = buffer.len() as u64 == 16 * 1024
                && pools.snapshot().application_emergency_borrowed_bytes == 16 * 1024;
            drop(buffer);
            rejected && exact
                && pools.snapshot().application_emergency_borrowed_bytes == 0
        }
        Err(_) => false,
    };
    report.emergency_limit_verified = record_diagnostic(&mut report, emergency_ok);

    // Force only the ledger's checked-add boundary in this isolated fixture.
    // Restore the local ledger immediately after observing the expected error.
    let overflow_ok = {
        let mut ledger = lock_ledger(&pools.ledger);
        ledger.application_gameplay_used_bytes = u64::MAX - 7;
        let before = ledger.application_gameplay_used_bytes;
        let rejected = matches!(
            ledger.reserve(AllocationClass::ApplicationGameplay, 8),
            Err(GuestMemoryPoolError::ArithmeticOverflow)
        );
        let unchanged = ledger.application_gameplay_used_bytes == before;
        ledger.application_gameplay_used_bytes = 0;
        rejected && unchanged
    };
    report.overflow_rejected = record_diagnostic(&mut report, overflow_ok);

    let before_failure = pools.snapshot();
    let failed_allocation = PoolBuffer::try_new_with(
        &pools.ledger,
        AllocationClass::ApplicationGameplay,
        4096,
        |_size| Err(GuestMemoryPoolError::AllocationFailure),
    );
    let rollback_ok = matches!(failed_allocation, Err(GuestMemoryPoolError::AllocationFailure))
        && pools.snapshot() == before_failure;
    report.allocation_failure_rollback_verified =
        record_diagnostic(&mut report, rollback_ok);

    // Four host threads share one ledger. Their 8 KiB reservations fit exactly
    // in the 32 KiB test quota, and every lease must retire to zero.
    let concurrent_pools = match GuestMemoryPools::try_new(diagnostic_plan(32 * 1024)) {
        Ok(pools) => pools,
        Err(_) => {
            report.status = -1;
            return report;
        }
    };
    let mut workers = Vec::new();
    let worker_capacity_ok = workers.try_reserve_exact(4).is_ok();
    let concurrent_good = match FallibleShared::try_new(
        std::sync::atomic::AtomicBool::new(worker_capacity_ok),
    ) {
        Ok(value) => value,
        Err(_) => {
            report.status = -1;
            return report;
        }
    };
    let concurrent_count = match FallibleShared::try_new(
        std::sync::atomic::AtomicU32::new(0),
    ) {
        Ok(value) => value,
        Err(_) => {
            report.status = -1;
            return report;
        }
    };
    if worker_capacity_ok {
        for _ in 0..4 {
            let worker_pools = concurrent_pools.clone();
            let good = concurrent_good.clone();
            let count = concurrent_count.clone();
            let spawn = std::thread::Builder::new().spawn(move || {
                for _ in 0..64 {
                    match worker_pools.reserve_application_page(8 * 1024) {
                        Ok(lease) => {
                            let used = worker_pools.snapshot().application_gameplay_used_bytes;
                            if used > worker_pools.plan().application_gameplay_bytes {
                                good.store(false, Ordering::Release);
                            }
                            count.fetch_add(1, Ordering::Relaxed);
                            std::thread::yield_now();
                            drop(lease);
                        }
                        Err(_) => good.store(false, Ordering::Release),
                    }
                }
            });
            match spawn {
                Ok(worker) => workers.push(worker),
                Err(_) => concurrent_good.store(false, Ordering::Release),
            }
        }
    }
    for worker in workers {
        if worker.join().is_err() {
            concurrent_good.store(false, Ordering::Release);
        }
    }
    let concurrent_ok = concurrent_good.load(Ordering::Acquire)
        && concurrent_count.load(Ordering::Relaxed) == 4 * 64
        && concurrent_pools.snapshot().application_gameplay_used_bytes == 0;
    report.concurrent_accounting_verified =
        record_diagnostic(&mut report, concurrent_ok);

    // A low-memory clamp must not invalidate a live lease, but it must reject
    // new allocations until usage drains below the policy limit.
    let pressure_buffer = pools.allocate_applet_buffer(17 * MIB);
    let pressure_ok = match pressure_buffer {
        Ok(mut buffer) => {
            buffer[0] = 0xA5;
            let pressure = pools.apply_low_memory_pressure();
            let snapshot = pools.snapshot();
            let still_live = buffer.len() == (17 * MIB) as usize
                && buffer[0] == 0xA5
                && snapshot.applet_used_bytes == 17 * MIB
                && snapshot.applet_limit_bytes == APPLET_GAMEPLAY_MIN_BYTES;
            let future_rejected = matches!(
                pools.allocate_applet_buffer(1),
                Err(GuestMemoryPoolError::PoolExhausted)
            );
            drop(buffer);
            let reclaimed = pools.snapshot().applet_used_bytes == 0;
            pools.restore_applet_gameplay_limit();
            still_live
                && matches!(pressure, Err(GuestMemoryPoolError::PoolExhausted))
                && future_rejected
                && reclaimed
                && pools.snapshot().applet_limit_bytes == APPLET_GAMEPLAY_DEFAULT_BYTES
        }
        Err(_) => false,
    };
    report.low_memory_lease_preserved =
        record_diagnostic(&mut report, pressure_ok);

    let clone_ok = {
        let clone = pools.clone();
        match clone.allocate_applet_buffer(4096) {
            Ok(buffer) => {
                let visible = pools.snapshot().applet_used_bytes == 4096;
                drop(buffer);
                visible && pools.snapshot().applet_used_bytes == 0
            }
            Err(_) => false,
        }
    };
    report.cloned_ledger_shared = record_diagnostic(&mut report, clone_ok);

    let reclaim_ok = {
        let applet = pools.allocate_applet_buffer(1024 * 1024);
        let mod_asset = pools.allocate_system_mod_asset_buffer(512 * 1024);
        let core = pools.borrow_system_temporary(256 * 1024);
        let emergency = pools.borrow_application_emergency(8 * 1024);
        let fatal = pools.allocate_fatal_crash_buffer(64 * 1024);
        let allocated = applet.is_ok() && mod_asset.is_ok() && core.is_ok()
            && emergency.is_ok() && fatal.is_ok();
        let snapshot = pools.snapshot();
        drop(applet);
        drop(mod_asset);
        drop(core);
        drop(emergency);
        drop(fatal);
        let final_snapshot = pools.snapshot();
        allocated
            && snapshot.applet_used_bytes == 1024 * 1024
            && snapshot.system_mod_asset_used_bytes == 512 * 1024
            && snapshot.system_core_used_bytes == 256 * 1024
            && snapshot.fatal_crash_buffer_bytes == 64 * 1024
            && snapshot.application_emergency_borrowed_bytes == 8 * 1024
            && final_snapshot.application_gameplay_used_bytes == 0
            && final_snapshot.application_emergency_borrowed_bytes == 0
            && final_snapshot.applet_used_bytes == 0
            && final_snapshot.system_core_used_bytes == 0
            && final_snapshot.system_mod_asset_used_bytes == 0
            && final_snapshot.fatal_crash_buffer_bytes == 0
    };
    report.reclamation_verified = record_diagnostic(&mut report, reclaim_ok);

    let final_snapshot = pools.snapshot();
    let zero = final_snapshot.application_gameplay_used_bytes == 0
        && final_snapshot.application_emergency_borrowed_bytes == 0
        && final_snapshot.applet_used_bytes == 0
        && final_snapshot.system_core_used_bytes == 0
        && final_snapshot.system_mod_asset_used_bytes == 0
        && final_snapshot.fatal_crash_buffer_bytes == 0;
    report.final_accounting_zero = record_diagnostic(&mut report, zero);

    report.status = if report.checks_requested == 12
        && report.checks_passed == report.checks_requested
    {
        0
    } else {
        -1
    };
    report
}

/// Execute bounded diagnostics against the production Rust pool ledger and RAII
/// allocation types. This is a diagnostic fixture with deliberately small
/// Application quotas; the Applet/System sizes exercise their configured limits.
#[no_mangle]
pub unsafe extern "C" fn peanuts_guest_memory_pool_run_device_diagnostics(
    output: *mut GuestMemoryPoolDeviceDiagnosticReport,
) -> i32 {
    let Some(output) = (unsafe { output.as_mut() }) else {
        return -1;
    };
    *output = GuestMemoryPoolDeviceDiagnosticReport::default();
    let report = run_guest_memory_pool_device_diagnostics();
    let status = report.status;
    *output = report;
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(budget: u64) -> GuestMemoryPoolPlan {
        GuestMemoryPoolPlan::calculate(
            budget,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap()
    }

    #[test]
    fn guest_memory_ceiling_is_fixed_at_four_gibibytes() {
        assert_eq!(MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES, 4 * GIB);
        assert_eq!(plan(8 * GIB).guest_physical_limit_bytes, 4 * GIB);
    }

    #[test]
    fn four_gb_pool_layout_respects_application_applet_and_system_discipline() {
        let plan = plan(4 * GIB);
        assert_eq!(plan.guest_physical_limit_bytes, 4 * GIB);
        assert_eq!(plan.application_pool_bytes, APPLICATION_POOL_4GB_BYTES);
        assert_eq!(plan.applet_gameplay_bytes, 40 * MIB);
        assert_eq!(plan.system_core_bytes, SYSTEM_CORE_DISCIPLINE_BYTES);
        assert_eq!(plan.system_mod_asset_heap_bytes, 32 * MIB);
        assert_eq!(
            plan.application_emergency_borrow_bytes,
            APPLICATION_EMERGENCY_BORROW_LIMIT_BYTES,
        );
        assert_eq!(
            plan.application_gameplay_bytes + plan.application_emergency_borrow_bytes,
            plan.application_pool_bytes,
        );
    }

    #[test]
    fn host_budget_scales_application_without_exceeding_guest_mode_partition() {
        let full = plan(4 * GIB);
        let constrained = plan(512 * MIB);
        assert!(constrained.application_pool_bytes < full.application_pool_bytes);
        assert!(constrained.application_gameplay_bytes >= MINIMUM_APPLICATION_GAMEPLAY_BYTES);
        assert_eq!(constrained.applet_gameplay_bytes, APPLET_GAMEPLAY_DEFAULT_BYTES);
    }

    #[test]
    fn invalid_and_too_small_budgets_fail_closed() {
        assert_eq!(
            GuestMemoryPoolPlan::calculate(0, 40 * MIB),
            Err(GuestMemoryPoolError::InvalidBudget),
        );
        assert_eq!(
            GuestMemoryPoolPlan::calculate(128 * MIB, 40 * MIB),
            Err(GuestMemoryPoolError::BudgetTooSmall),
        );
        assert_eq!(
            GuestMemoryPoolPlan::calculate(4 * GIB, 15 * MIB),
            Err(GuestMemoryPoolError::InvalidAppletLimit),
        );
    }

    #[test]
    fn pool_ledger_constructor_reports_host_oom_without_publishing_state() {
        let result = GuestMemoryPools::try_new_with(
            plan(4 * GIB),
            |_layout| core::ptr::null_mut(),
        );
        assert_eq!(result.err(), Some(GuestMemoryPoolError::AllocationFailure));
    }

    #[test]
    fn application_gameplay_page_reservations_are_bounded_and_released() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        {
            let first = pools.reserve_application_page(2 * MIB).unwrap();
            assert_eq!(pools.snapshot().application_gameplay_used_bytes, 2 * MIB);
            let second = pools.reserve_application_page(3 * MIB).unwrap();
            assert_eq!(pools.snapshot().application_gameplay_used_bytes, 5 * MIB);
            drop(second);
            assert_eq!(pools.snapshot().application_gameplay_used_bytes, 2 * MIB);
            drop(first);
        }
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 0);
    }

    #[test]
    fn applet_and_system_heap_allocations_are_bounded_and_reclaimed() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        let applet = pools.allocate_applet_buffer(32 * MIB).unwrap();
        assert_eq!(pools.snapshot().applet_used_bytes, 32 * MIB);
        assert_eq!(
            pools.allocate_applet_buffer(9 * MIB).unwrap_err(),
            GuestMemoryPoolError::PoolExhausted,
        );
        let system = pools.allocate_system_mod_asset_buffer(32 * MIB).unwrap();
        assert_eq!(pools.snapshot().system_mod_asset_used_bytes, 32 * MIB);
        assert_eq!(
            pools.allocate_system_mod_asset_buffer(1).unwrap_err(),
            GuestMemoryPoolError::PoolExhausted,
        );
        drop(system);
        drop(applet);
        let snapshot = pools.snapshot();
        assert_eq!(snapshot.applet_used_bytes, 0);
        assert_eq!(snapshot.system_mod_asset_used_bytes, 0);
    }

    #[test]
    fn temporary_borrows_release_on_scope_exit() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        {
            let mut temporary = pools.borrow_system_temporary(4 * MIB).unwrap();
            temporary[0] = 0xA5;
            assert_eq!(pools.snapshot().system_core_used_bytes, 4 * MIB);
        }
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn quota_only_system_temporary_reservation_releases_without_duplicate_storage() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
        {
            let _reservation = pools.reserve_system_temporary(8 * MIB).unwrap();
            assert_eq!(pools.snapshot().system_core_used_bytes, 8 * MIB);
        }
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn application_emergency_borrow_is_capped_at_ten_mib_and_released() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        let borrow = pools.borrow_application_emergency(8 * MIB).unwrap();
        assert_eq!(pools.snapshot().application_emergency_borrowed_bytes, 8 * MIB);
        assert_eq!(
            pools.borrow_application_emergency(3 * MIB).unwrap_err(),
            GuestMemoryPoolError::EmergencyBorrowLimitExceeded,
        );
        drop(borrow);
        assert_eq!(pools.snapshot().application_emergency_borrowed_bytes, 0);
    }

    #[test]
    fn fatal_buffer_is_zero_at_idle_and_allocated_only_during_capture() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        assert_eq!(pools.snapshot().fatal_crash_buffer_bytes, 0);
        {
            let crash = pools.allocate_fatal_crash_buffer(DEFAULT_FATAL_CRASH_BUFFER_BYTES).unwrap();
            assert_eq!(crash.len() as u64, DEFAULT_FATAL_CRASH_BUFFER_BYTES);
            assert_eq!(pools.snapshot().fatal_crash_buffer_bytes, DEFAULT_FATAL_CRASH_BUFFER_BYTES);
        }
        assert_eq!(pools.snapshot().fatal_crash_buffer_bytes, 0);
    }

    #[test]
    fn applet_pressure_reduces_limit_without_invalidating_live_buffers() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        let applet = pools.allocate_applet_buffer(16 * MIB).unwrap();
        pools.apply_low_memory_pressure().unwrap();
        assert_eq!(pools.snapshot().applet_limit_bytes, APPLET_GAMEPLAY_MIN_BYTES);
        drop(applet);
        pools.restore_applet_gameplay_limit();
        assert_eq!(pools.snapshot().applet_limit_bytes, 40 * MIB);
    }

    #[test]
    fn concurrent_applet_allocations_never_exceed_the_aggregate_pool_limit() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let pools = GuestMemoryPools::new(plan(4 * GIB));
        let thread_count = 10;
        let barrier = Arc::new(Barrier::new(thread_count));
        let mut workers = Vec::new();
        for _ in 0..thread_count {
            let pools = pools.clone();
            let barrier = Arc::clone(&barrier);
            workers.push(thread::spawn(move || {
                let allocation = pools.allocate_applet_buffer(8 * MIB);
                barrier.wait();
                allocation.is_ok()
            }));
        }
        let successes = workers.into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|success| *success)
            .count();
        assert_eq!(successes, 5);
        assert_eq!(pools.snapshot().applet_used_bytes, 0);
    }

    #[test]
    fn applet_pressure_clamps_future_allocations_without_invalidating_live_leases() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        let applet = pools.allocate_applet_buffer(17 * MIB).unwrap();
        assert_eq!(
            pools.apply_low_memory_pressure(),
            Err(GuestMemoryPoolError::PoolExhausted),
        );
        assert_eq!(pools.snapshot().applet_limit_bytes, APPLET_GAMEPLAY_MIN_BYTES);
        assert_eq!(pools.snapshot().applet_used_bytes, 17 * MIB);
        assert_eq!(
            pools.allocate_applet_buffer(1).unwrap_err(),
            GuestMemoryPoolError::PoolExhausted,
        );
        drop(applet);
        assert_eq!(pools.snapshot().applet_used_bytes, 0);
        assert_eq!(pools.snapshot().applet_limit_bytes, APPLET_GAMEPLAY_MIN_BYTES);
    }

    #[test]
    fn fatal_buffer_and_temporary_system_borrows_share_core_limit() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        let crash = pools.allocate_fatal_crash_buffer(8 * MIB).unwrap();
        assert_eq!(
            pools.borrow_system_temporary(4 * MIB).unwrap_err(),
            GuestMemoryPoolError::PoolExhausted,
        );
        drop(crash);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn injected_host_allocation_failure_rolls_back_pool_reservation() {
        let pools = GuestMemoryPools::new(plan(4 * GIB));
        let before = pools.snapshot();
        let result = PoolBuffer::try_new_with(
            &pools.ledger,
            AllocationClass::ApplicationGameplay,
            4096,
            |_size| Err(GuestMemoryPoolError::AllocationFailure),
        );
        assert_eq!(result.err(), Some(GuestMemoryPoolError::AllocationFailure));
        assert_eq!(pools.snapshot(), before);
    }

    #[test]
    fn guest_memory_pool_device_diagnostics_cover_every_required_invariant() {
        let report = run_guest_memory_pool_device_diagnostics();
        assert_eq!(report.status, 0);
        assert_eq!(report.checks_requested, 12);
        assert_eq!(report.checks_passed, 12);
        assert!(abi_self_check());
    }
}
