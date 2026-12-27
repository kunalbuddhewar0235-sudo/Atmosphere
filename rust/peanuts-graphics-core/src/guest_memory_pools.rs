//! Guest memory-pool policy inspired by Atmosphère's Mesosphere/Stratosphere split.
//!
//! This is an Android userspace policy, not a replacement for the Switch kernel's
//! physical memory manager. Guest memory mode is selected from guest firmware
//! metadata when available; Android host RAM is used only to constrain resident
//! backing. The pool limits are logical ceilings and are never eagerly reserved.

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, MutexGuard};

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
pub const APPLICATION_POOL_6GB_BYTES: u64 = 4916 * MIB;
pub const APPLET_POOL_6GB_BYTES: u64 = 562 * MIB;
pub const APPLICATION_POOL_8GB_BYTES: u64 = 6964 * MIB;
pub const APPLET_POOL_8GB_BYTES: u64 = 562 * MIB;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestMemoryMode {
    /// Resolve from guest firmware/boot metadata. If unavailable, use retail 4 GB mode.
    Auto,
    FourGb,
    SixGb,
    EightGb,
}

/// Read Atmosphère's [exosphere] enable_mem_mode key. A missing key or
/// missing section keeps retail 4 GB behavior; value 1 opts into boot-config
/// memory-mode selection, whose default is Auto.
pub fn exosphere_enable_mem_mode_enabled(contents: &str) -> bool {
    let mut in_exosphere_section = false;
    for line in contents.lines() {
        let line = line.split(|ch| ch == '#' || ch == ';').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_exosphere_section = line[1..line.len() - 1].trim().eq_ignore_ascii_case("exosphere");
            continue;
        }
        if !in_exosphere_section {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim().eq_ignore_ascii_case("enable_mem_mode") {
                return matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
        }
    }
    false
}

/// Mirror exosphere.ini: disabled selects the 4 GB retail cap; enabled selects
/// the guest boot-config mode and therefore resolves Auto from guest metadata.
pub fn guest_memory_mode_from_exosphere_ini(contents: &str) -> GuestMemoryMode {
    if exosphere_enable_mem_mode_enabled(contents) {
        GuestMemoryMode::Auto
    } else {
        GuestMemoryMode::FourGb
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolvedGuestMemoryMode {
    FourGb,
    SixGb,
    EightGb,
}

impl ResolvedGuestMemoryMode {
    pub const fn physical_limit_bytes(self) -> u64 {
        match self {
            Self::FourGb => 4 * GIB,
            Self::SixGb => 6 * GIB,
            Self::EightGb => 8 * GIB,
        }
    }

    pub const fn application_pool_bytes(self) -> u64 {
        match self {
            Self::FourGb => APPLICATION_POOL_4GB_BYTES,
            Self::SixGb => APPLICATION_POOL_6GB_BYTES,
            Self::EightGb => APPLICATION_POOL_8GB_BYTES,
        }
    }

    pub const fn applet_partition_bytes(self) -> u64 {
        match self {
            Self::FourGb => APPLET_POOL_4GB_BYTES,
            Self::SixGb | Self::EightGb => APPLET_POOL_6GB_BYTES,
        }
    }
}

/// Resolve only from guest-console memory metadata, never Android totalMem.
/// Auto uses the same conservative retail 4 GB default when guest metadata is absent.
pub fn resolve_guest_memory_mode(
    requested: GuestMemoryMode,
    guest_physical_memory_bytes: Option<u64>,
) -> ResolvedGuestMemoryMode {
    match requested {
        GuestMemoryMode::FourGb => ResolvedGuestMemoryMode::FourGb,
        GuestMemoryMode::SixGb => ResolvedGuestMemoryMode::SixGb,
        GuestMemoryMode::EightGb => ResolvedGuestMemoryMode::EightGb,
        GuestMemoryMode::Auto => match guest_physical_memory_bytes.unwrap_or(4 * GIB) {
            bytes if bytes >= 7 * GIB => ResolvedGuestMemoryMode::EightGb,
            bytes if bytes >= 5 * GIB => ResolvedGuestMemoryMode::SixGb,
            _ => ResolvedGuestMemoryMode::FourGb,
        },
    }
}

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
    pub requested_mode: GuestMemoryMode,
    pub resolved_mode: ResolvedGuestMemoryMode,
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
        requested_mode: GuestMemoryMode,
        guest_physical_memory_bytes: Option<u64>,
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

        let resolved_mode = resolve_guest_memory_mode(
            requested_mode,
            guest_physical_memory_bytes,
        );
        let guest_physical_limit_bytes = resolved_mode.physical_limit_bytes();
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
            .min(resolved_mode.application_pool_bytes());
        let application_emergency_borrow_bytes =
            application_pool_bytes.min(APPLICATION_EMERGENCY_BORROW_LIMIT_BYTES);
        let application_gameplay_bytes = application_pool_bytes
            .checked_sub(application_emergency_borrow_bytes)
            .ok_or(GuestMemoryPoolError::BudgetTooSmall)?;

        if application_gameplay_bytes < MINIMUM_APPLICATION_GAMEPLAY_BYTES {
            return Err(GuestMemoryPoolError::BudgetTooSmall);
        }

        Ok(Self {
            requested_mode,
            resolved_mode,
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
    ApplicationEmergency,
    Applet,
    SystemCoreTemporary,
    SystemModAsset,
    FatalCrash,
}

#[derive(Debug)]
struct PoolLedger {
    plan: GuestMemoryPoolPlan,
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
    ledger: Arc<Mutex<PoolLedger>>,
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
pub struct PoolReservation {
    _lease: PoolLease,
}

/// Owned host buffer whose quota is returned automatically when dropped.
#[derive(Debug)]
pub struct PoolBuffer {
    bytes: Vec<u8>,
    _lease: PoolLease,
}

impl PoolBuffer {
    fn try_new(
        ledger: &Arc<Mutex<PoolLedger>>,
        class: AllocationClass,
        bytes: u64,
    ) -> Result<Self, GuestMemoryPoolError> {
        let size = usize::try_from(bytes).map_err(|_| GuestMemoryPoolError::AllocationFailure)?;
        {
            lock_ledger(ledger).reserve(class, bytes)?;
        }
        let lease = PoolLease { ledger: Arc::clone(ledger), class, bytes };
        let mut storage = Vec::new();
        if storage.try_reserve_exact(size).is_err() {
            drop(lease);
            return Err(GuestMemoryPoolError::AllocationFailure);
        }
        storage.resize(size, 0);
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
#[derive(Clone)]
pub struct GuestMemoryPools {
    ledger: Arc<Mutex<PoolLedger>>,
}

impl GuestMemoryPools {
    pub fn new(plan: GuestMemoryPoolPlan) -> Self {
        Self {
            ledger: Arc::new(Mutex::new(PoolLedger {
                plan,
                applet_limit_bytes: plan.applet_gameplay_bytes,
                application_emergency_borrowed_bytes: 0,
                applet_used_bytes: 0,
                system_core_used_bytes: 0,
                system_mod_asset_used_bytes: 0,
                fatal_crash_buffer_bytes: 0,
            })),
        }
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
                ledger: Arc::clone(&self.ledger),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(budget: u64) -> GuestMemoryPoolPlan {
        GuestMemoryPoolPlan::calculate(
            GuestMemoryMode::FourGb,
            None,
            budget,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap()
    }

    #[test]
    fn exosphere_mem_mode_config_is_scoped_and_defaults_to_retail_four_gb() {
        assert_eq!(
            guest_memory_mode_from_exosphere_ini("[exosphere]\nenable_mem_mode=0"),
            GuestMemoryMode::FourGb,
        );
        assert_eq!(
            guest_memory_mode_from_exosphere_ini("[exosphere]\nenable_mem_mode=1"),
            GuestMemoryMode::Auto,
        );
        assert_eq!(
            guest_memory_mode_from_exosphere_ini("[other]\nenable_mem_mode=1\n[exosphere]\nenable_mem_mode=0"),
            GuestMemoryMode::FourGb,
        );
        assert_eq!(
            guest_memory_mode_from_exosphere_ini("# comment\n[exosphere]\nenable_mem_mode = true ; enabled"),
            GuestMemoryMode::Auto,
        );
    }

    #[test]
    fn auto_mode_uses_guest_physical_profile_not_android_host_ram() {
        assert_eq!(
            resolve_guest_memory_mode(GuestMemoryMode::Auto, None),
            ResolvedGuestMemoryMode::FourGb,
        );
        assert_eq!(
            resolve_guest_memory_mode(GuestMemoryMode::Auto, Some(6 * GIB)),
            ResolvedGuestMemoryMode::SixGb,
        );
        assert_eq!(
            resolve_guest_memory_mode(GuestMemoryMode::Auto, Some(8 * GIB)),
            ResolvedGuestMemoryMode::EightGb,
        );
    }

    #[test]
    fn four_gb_pool_layout_respects_application_applet_and_system_discipline() {
        let plan = plan(4 * GIB);
        assert_eq!(plan.resolved_mode, ResolvedGuestMemoryMode::FourGb);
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
    fn explicit_six_and_eight_gb_modes_use_distinct_application_partitions() {
        let six = GuestMemoryPoolPlan::calculate(
            GuestMemoryMode::SixGb,
            Some(6 * GIB),
            6 * GIB,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        assert_eq!(six.resolved_mode, ResolvedGuestMemoryMode::SixGb);
        assert_eq!(six.guest_physical_limit_bytes, 6 * GIB);
        assert_eq!(six.application_pool_bytes, APPLICATION_POOL_6GB_BYTES);

        let eight = GuestMemoryPoolPlan::calculate(
            GuestMemoryMode::EightGb,
            Some(8 * GIB),
            8 * GIB,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        assert_eq!(eight.resolved_mode, ResolvedGuestMemoryMode::EightGb);
        assert_eq!(eight.guest_physical_limit_bytes, 8 * GIB);
        assert_eq!(eight.application_pool_bytes, APPLICATION_POOL_8GB_BYTES);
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
            GuestMemoryPoolPlan::calculate(GuestMemoryMode::Auto, None, 0, 40 * MIB),
            Err(GuestMemoryPoolError::InvalidBudget),
        );
        assert_eq!(
            GuestMemoryPoolPlan::calculate(GuestMemoryMode::FourGb, None, 128 * MIB, 40 * MIB),
            Err(GuestMemoryPoolError::BudgetTooSmall),
        );
        assert_eq!(
            GuestMemoryPoolPlan::calculate(GuestMemoryMode::FourGb, None, 4 * GIB, 15 * MIB),
            Err(GuestMemoryPoolError::InvalidAppletLimit),
        );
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
}
