//! Three-pool resident-memory policy for the Switch guest runtime on Android.
//!
//! This is an application-level budget, not a physical DRAM reservation and not
//! an attempt to reconfigure Android's kernel ZRAM. Switch guest DRAM remains
//! 4 GiB; the amount backed by host pages is bounded by current Android
//! availability after host, applet and system reserves.
//!
//! Application backing is enforced by GuestMemory. Applet and System leases
//! provide bounded accounting for UI/assets and runtime/mod support. Temporary
//! borrowing is RAII-scoped, is limited to Applet/System sources, and can never
//! take bytes from the active Application pool.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};

pub const MEMORY_POOL_PAGE_SIZE: u64 = 4096;
pub const SWITCH_GUEST_DRAM_LIMIT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Atmosphere's standard Switch 1 4 GiB-mode title ApplicationPool.
pub const SWITCH_APPLICATION_POOL_LIMIT_BYTES: u64 = 3285 * 1024 * 1024;
pub const MINIMUM_APPLICATION_POOL_BYTES: u64 = 128 * 1024 * 1024;

pub const MINIMUM_ANDROID_HOST_RESERVE_BYTES: u64 = 768 * 1024 * 1024;
pub const NORMAL_HOST_RESERVE_DIVISOR: u64 = 4;
pub const MAXIMUM_NORMAL_HOST_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
pub const LOW_RAM_HOST_RESERVE_DIVISOR: u64 = 3;

pub const APPLET_POOL_GAMEPLAY_BYTES: u64 = 16 * 1024 * 1024;
pub const APPLET_POOL_IDLE_LIMIT_BYTES: u64 = 40 * 1024 * 1024;
pub const SYSTEM_POOL_LIMIT_BYTES: u64 = 48 * 1024 * 1024;
pub const SYSTEM_CORE_TARGET_BYTES: u64 = 12 * 1024 * 1024;
pub const SYSTEM_MOD_ASSET_HEAP_BYTES: u64 = 32 * 1024 * 1024;
pub const SYSTEM_METADATA_RESERVE_BYTES: u64 = 4 * 1024 * 1024;
/// Resident bytes unavailable to mod/asset work and temporary loans.
pub const SYSTEM_BASE_RESERVED_BYTES: u64 =
    SYSTEM_CORE_TARGET_BYTES + SYSTEM_METADATA_RESERVE_BYTES;
/// Upper bound for the renderer's transient vertex/index/UBO staging allocation.
pub const RENDERER_STAGING_RESERVE_BYTES: u64 = 16 * 1024 * 1024;
pub const TEMPORARY_BORROW_LIMIT_BYTES: u64 = 10 * 1024 * 1024;

pub const POOL_PLAN_FLAG_LOW_MEMORY: u32 = 1 << 0;
pub const POOL_PLAN_FLAG_LOW_RAM_DEVICE: u32 = 1 << 1;
pub const POOL_PLAN_FLAG_ACTIVE_GAMEPLAY: u32 = 1 << 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryPoolSample {
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub memory_threshold_bytes: u64,
    pub low_memory: bool,
    pub low_ram_device: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryPoolPlanStatus {
    Ready,
    InvalidSample,
    AndroidLowMemory,
    InsufficientAvailableMemory,
}

impl MemoryPoolPlanStatus {
    pub const fn code(self) -> i32 {
        match self {
            Self::Ready => 0,
            Self::InvalidSample => -1,
            Self::AndroidLowMemory | Self::InsufficientAvailableMemory => -13,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryPoolPlan {
    pub status: i32,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub host_reserve_bytes: u64,
    pub application_pool_limit_bytes: u64,
    pub applet_pool_limit_bytes: u64,
    pub system_pool_limit_bytes: u64,
    pub temporary_borrow_limit_bytes: u64,
    pub guest_dram_limit_bytes: u64,
    pub flags: u32,
}

/// Compute the Vulkan backing allowance from the *remaining* Application
/// envelope after CPU-committed guest pages and the renderer's bounded staging
/// reservation. This avoids a fixed CPU/GPU percentage split while ensuring
/// the two independent allocators cannot spend the same host bytes.
pub fn application_gpu_backing_limit_bytes(
    plan: MemoryPoolPlan,
    cpu_committed_bytes: u64,
    renderer_reserved_bytes: u64,
) -> u64 {
    if plan.status != MemoryPoolPlanStatus::Ready.code() {
        return 0;
    }
    let remaining = plan.application_pool_limit_bytes
        .saturating_sub(cpu_committed_bytes)
        .saturating_sub(renderer_reserved_bytes);
    remaining - (remaining % MEMORY_POOL_PAGE_SIZE)
}

/// Compute the CPU guest-page ceiling from the same shared Application
/// envelope after subtracting live Vulkan allocations and renderer staging.
pub fn application_cpu_backing_limit_bytes(
    plan: MemoryPoolPlan,
    gpu_committed_bytes: u64,
    renderer_reserved_bytes: u64,
) -> u64 {
    if plan.status != MemoryPoolPlanStatus::Ready.code() {
        return 0;
    }
    let remaining = plan.application_pool_limit_bytes
        .saturating_sub(gpu_committed_bytes)
        .saturating_sub(renderer_reserved_bytes);
    remaining - (remaining % MEMORY_POOL_PAGE_SIZE)
}

/// Calculate the three-pool limits from a fresh Android memory observation.
///
/// The low-RAM signal increases host headroom; it does not impose an unrelated
/// 512 MiB guest cap. Guest DRAM remains the Switch-defined 4 GiB maximum.
pub fn calculate_memory_pool_plan(
    sample: MemoryPoolSample,
    active_gameplay: bool,
) -> MemoryPoolPlan {
    let applet_limit = if active_gameplay {
        APPLET_POOL_GAMEPLAY_BYTES
    } else {
        APPLET_POOL_IDLE_LIMIT_BYTES
    };
    let flags = (if sample.low_memory { POOL_PLAN_FLAG_LOW_MEMORY } else { 0 })
        | (if sample.low_ram_device { POOL_PLAN_FLAG_LOW_RAM_DEVICE } else { 0 })
        | (if active_gameplay { POOL_PLAN_FLAG_ACTIVE_GAMEPLAY } else { 0 });
    let divisor = if sample.low_ram_device {
        LOW_RAM_HOST_RESERVE_DIVISOR
    } else {
        NORMAL_HOST_RESERVE_DIVISOR
    };
    let proportional_reserve = if sample.low_ram_device {
        sample.total_memory_bytes / divisor
    } else {
        (sample.total_memory_bytes / divisor).min(MAXIMUM_NORMAL_HOST_RESERVE_BYTES)
    };
    let host_reserve = MINIMUM_ANDROID_HOST_RESERVE_BYTES
        .max(sample.memory_threshold_bytes)
        .max(proportional_reserve);

    let mut plan = MemoryPoolPlan {
        status: MemoryPoolPlanStatus::InvalidSample.code(),
        total_memory_bytes: sample.total_memory_bytes,
        available_memory_bytes: sample.available_memory_bytes,
        host_reserve_bytes: host_reserve,
        application_pool_limit_bytes: 0,
        applet_pool_limit_bytes: applet_limit,
        system_pool_limit_bytes: SYSTEM_POOL_LIMIT_BYTES,
        temporary_borrow_limit_bytes: TEMPORARY_BORROW_LIMIT_BYTES,
        guest_dram_limit_bytes: SWITCH_GUEST_DRAM_LIMIT_BYTES,
        flags,
    };

    if sample.total_memory_bytes == 0
        || sample.available_memory_bytes > sample.total_memory_bytes
        || sample.memory_threshold_bytes > sample.total_memory_bytes
    {
        return plan;
    }

    if sample.low_memory {
        plan.status = MemoryPoolPlanStatus::AndroidLowMemory.code();
        return plan;
    }

    let non_game_reserve = host_reserve
        .saturating_add(applet_limit)
        .saturating_add(SYSTEM_POOL_LIMIT_BYTES);
    let available_for_application = sample
        .available_memory_bytes
        .saturating_sub(non_game_reserve);
    // The 4 GiB value is total guest DRAM. A title may use only the distinct
    // 3,285 MiB ApplicationPool in Atmosphere's standard 4 GiB arrangement.
    let bounded = available_for_application.min(SWITCH_APPLICATION_POOL_LIMIT_BYTES);
    let application_limit =
        bounded - (bounded % MEMORY_POOL_PAGE_SIZE);

    if application_limit < MINIMUM_APPLICATION_POOL_BYTES {
        plan.status = MemoryPoolPlanStatus::InsufficientAvailableMemory.code();
        return plan;
    }

    plan.status = MemoryPoolPlanStatus::Ready.code();
    plan.application_pool_limit_bytes = application_limit;
    plan
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryPoolKind {
    Application = 0,
    Applet = 1,
    System = 2,
}

impl MemoryPoolKind {
    const fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryPoolUsage {
    pub limit_bytes: u64,
    pub used_bytes: u64,
    pub borrowed_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryPoolSnapshot {
    pub application: MemoryPoolUsage,
    pub applet: MemoryPoolUsage,
    pub system: MemoryPoolUsage,
    pub total_temporary_borrowed_bytes: u64,
    pub temporary_borrow_limit_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryPoolError {
    InvalidConfiguration,
    InvalidPool,
    ApplicationPoolCannotBeBorrowed,
    SamePoolBorrow,
    PoolLimitExceeded {
        pool: MemoryPoolKind,
        requested_bytes: u64,
        available_bytes: u64,
    },
    TemporaryBorrowLimitExceeded {
        requested_bytes: u64,
        available_bytes: u64,
    },
    CounterOverflow,
}

#[derive(Debug)]
struct PoolState {
    limits: [u64; 3],
    used: [u64; 3],
    /// Additional Application allocations with independent RAII lifetimes.
    application_reserved_bytes: u64,
    /// Additional Applet allocations with independent RAII lifetimes.
    applet_reserved_bytes: u64,
    borrowed: [u64; 3],
    temporary_borrowed: u64,
    temporary_borrow_limit: u64,
}

impl PoolState {
    fn snapshot(&self) -> MemoryPoolSnapshot {
        MemoryPoolSnapshot {
            application: MemoryPoolUsage {
                limit_bytes: self.limits[0],
                used_bytes: self.used[0],
                borrowed_bytes: self.borrowed[0],
            },
            applet: MemoryPoolUsage {
                limit_bytes: self.limits[1],
                used_bytes: self.used[1],
                borrowed_bytes: self.borrowed[1],
            },
            system: MemoryPoolUsage {
                limit_bytes: self.limits[2],
                used_bytes: self.used[2],
                borrowed_bytes: self.borrowed[2],
            },
            total_temporary_borrowed_bytes: self.temporary_borrowed,
            temporary_borrow_limit_bytes: self.temporary_borrow_limit,
        }
    }
}

/// Thread-safe pool accounting. Leases release their accounting on Drop.
#[derive(Clone, Debug)]
pub struct MemoryPoolManager {
    state: Arc<Mutex<PoolState>>,
}

static ACTIVE_MEMORY_POOL_MANAGER: OnceLock<Mutex<Option<MemoryPoolManager>>> = OnceLock::new();
/// Whether callers may consume the retained manager. The manager itself stays
/// resident across pressure resets so outstanding leases remain observable.
static ACTIVE_MEMORY_POOL_ENABLED: AtomicBool = AtomicBool::new(false);

fn active_memory_pool_manager_slot() -> &'static Mutex<Option<MemoryPoolManager>> {
    ACTIVE_MEMORY_POOL_MANAGER.get_or_init(|| Mutex::new(None))
}

/// Configure the process-wide pool accountant from a fresh Android memory plan.
/// Existing leases survive reconfiguration and continue to release against the
/// old shared state; new operations use the newly configured pool limits.
pub fn configure_active_memory_pools(
    plan: MemoryPoolPlan,
) -> Result<MemoryPoolSnapshot, MemoryPoolError> {
    if plan.status != MemoryPoolPlanStatus::Ready.code() {
        clear_active_memory_pools();
        return Err(MemoryPoolError::InvalidConfiguration);
    }
    let mut slot = active_memory_pool_manager_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let result = if let Some(manager) = slot.as_ref() {
        manager.reconfigure(plan)
    } else {
        let manager = MemoryPoolManager::new(plan)?;
        let snapshot = manager.snapshot();
        *slot = Some(manager);
        Ok(snapshot)
    };
    if result.is_ok() {
        ACTIVE_MEMORY_POOL_ENABLED.store(true, Ordering::Release);
    }
    result
}

/// Disable new pool allocations during invalid or low-memory samples.
/// Keep the manager itself: outstanding RAII leases and the next valid sample
/// must share the same counters. Dropping the manager here would orphan live
/// allocations from the next process-wide accounting snapshot.
pub fn clear_active_memory_pools() {
    let _slot = active_memory_pool_manager_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    ACTIVE_MEMORY_POOL_ENABLED.store(false, Ordering::Release);
}

/// Temporarily borrow from the active process-wide pool manager. Ok(None)
/// means the Android shell has not supplied a valid sample yet; an actual
/// configured pool-limit violation is returned as an error.
pub fn borrow_active_memory_pool(
    source: MemoryPoolKind,
    borrower: MemoryPoolKind,
    bytes: u64,
) -> Result<Option<TemporaryMemoryBorrow>, MemoryPoolError> {
    let slot = active_memory_pool_manager_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(manager) = slot.as_ref() else { return Ok(None); };
    if !ACTIVE_MEMORY_POOL_ENABLED.load(Ordering::Acquire) {
        return Err(MemoryPoolError::InvalidConfiguration);
    }
    manager.borrow_temporary(source, borrower, bytes).map(Some)
}

/// Synchronize the shared Application backing baseline from committed CPU
/// guest pages and live Tegra Vulkan backing. Independent RAII allocations are additive.
pub fn set_active_application_usage(
    committed_bytes: u64,
) -> Result<Option<MemoryPoolSnapshot>, MemoryPoolError> {
    let slot = active_memory_pool_manager_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(manager) = slot.as_ref() else { return Ok(None); };
    if !ACTIVE_MEMORY_POOL_ENABLED.load(Ordering::Acquire) { return Ok(None); }
    manager.set_application_usage(committed_bytes).map(Some)
}

/// Synchronize Android-owned Applet UI usage (menu allowance plus live bitmap
/// allocations) while preserving independent Applet RAII leases.
pub fn set_active_applet_usage(
    committed_bytes: u64,
) -> Result<Option<MemoryPoolSnapshot>, MemoryPoolError> {
    let slot = active_memory_pool_manager_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(manager) = slot.as_ref() else { return Ok(None); };
    if !ACTIVE_MEMORY_POOL_ENABLED.load(Ordering::Acquire) { return Ok(None); }
    manager.set_applet_usage(committed_bytes).map(Some)
}

/// Return the bytes held by independent Application-pool RAII leases.
pub fn active_application_reserved_bytes() -> u64 {
    active_memory_pool_manager_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map_or(0, MemoryPoolManager::application_reserved_bytes)
}

/// Reserve memory in the active process-wide pool. `Ok(None)` means Android
/// has not supplied a valid memory sample; a configured limit is enforced.
pub fn reserve_active_memory_pool(
    pool: MemoryPoolKind,
    bytes: u64,
) -> Result<Option<MemoryPoolLease>, MemoryPoolError> {
    if bytes == 0 { return Err(MemoryPoolError::InvalidConfiguration); }
    let slot = active_memory_pool_manager_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(manager) = slot.as_ref() else { return Ok(None); };
    if !ACTIVE_MEMORY_POOL_ENABLED.load(Ordering::Acquire) {
        return Err(MemoryPoolError::InvalidConfiguration);
    }
    manager.reserve(pool, bytes).map(Some)
}

/// Keep a persistent allocation lease synchronized with the current active
/// manager. A new Android sample reuses the same state; after a low-memory
/// disable/re-enable transition the lease is rebound to the new manager.
pub fn resize_active_memory_pool_lease(
    lease: &mut Option<MemoryPoolLease>,
    pool: MemoryPoolKind,
    bytes: u64,
) -> Result<(), MemoryPoolError> {
    if bytes == 0 { lease.take(); return Ok(()); }
    let slot = active_memory_pool_manager_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(manager) = slot.as_ref() else {
        lease.take();
        return Ok(());
    };
    if !ACTIVE_MEMORY_POOL_ENABLED.load(Ordering::Acquire) {
        // While disabled, existing owners may release or shrink their charge,
        // but no allocation may grow into a stale pre-pressure allowance.
        return match lease.as_mut() {
            Some(current) if current.pool == pool && bytes <= current.bytes => current.resize(bytes),
            Some(_) => Err(MemoryPoolError::InvalidConfiguration),
            None => Err(MemoryPoolError::InvalidConfiguration),
        };
    }
    match lease.as_mut() {
        Some(current) if Arc::ptr_eq(&current.state, &manager.state) && current.pool == pool => {
            current.resize(bytes)
        }
        _ => {
            // Reserve against the retained manager before releasing an older
            // owner lease; a failed reservation leaves the old charge intact.
            let replacement = manager.reserve(pool, bytes)?;
            *lease = Some(replacement);
            Ok(())
        }
    }
}

impl MemoryPoolManager {
    pub fn new(plan: MemoryPoolPlan) -> Result<Self, MemoryPoolError> {
        if plan.status != MemoryPoolPlanStatus::Ready.code()
            || !(MINIMUM_APPLICATION_POOL_BYTES..=SWITCH_APPLICATION_POOL_LIMIT_BYTES)
                .contains(&plan.application_pool_limit_bytes)
            || !(APPLET_POOL_GAMEPLAY_BYTES..=APPLET_POOL_IDLE_LIMIT_BYTES)
                .contains(&plan.applet_pool_limit_bytes)
            || plan.system_pool_limit_bytes != SYSTEM_POOL_LIMIT_BYTES
            || plan.temporary_borrow_limit_bytes > TEMPORARY_BORROW_LIMIT_BYTES
        {
            return Err(MemoryPoolError::InvalidConfiguration);
        }
        Ok(Self {
            state: Arc::new(Mutex::new(PoolState {
                limits: [
                    plan.application_pool_limit_bytes,
                    plan.applet_pool_limit_bytes,
                    plan.system_pool_limit_bytes,
                ],
                // Keep the runtime's core and metadata budget unavailable to
                // mod staging and temporary loans. The remaining 32 MiB is the
                // bounded mod/asset heap plus the 10 MiB temporary loan ceiling.
                used: [0, 0, SYSTEM_BASE_RESERVED_BYTES],
                application_reserved_bytes: 0,
                applet_reserved_bytes: 0,
                borrowed: [0; 3],
                temporary_borrowed: 0,
                temporary_borrow_limit: plan.temporary_borrow_limit_bytes,
            })),
        })
    }

    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn snapshot(&self) -> MemoryPoolSnapshot {
        self.lock().snapshot()
    }

    pub fn application_reserved_bytes(&self) -> u64 {
        self.lock().application_reserved_bytes
    }

    /// Reserve bytes from one pool. The returned lease releases the reservation
    /// even if the caller exits through an error path or panic unwind.
    pub fn reserve(
        &self,
        pool: MemoryPoolKind,
        bytes: u64,
    ) -> Result<MemoryPoolLease, MemoryPoolError> {
        if bytes == 0 {
            return Err(MemoryPoolError::InvalidConfiguration);
        }
        let mut state = self.lock();
        let index = pool.index();
        let available = state.limits[index].saturating_sub(state.used[index]);
        if bytes > available {
            return Err(MemoryPoolError::PoolLimitExceeded {
                pool,
                requested_bytes: bytes,
                available_bytes: available,
            });
        }
        let next_used = state.used[index]
            .checked_add(bytes)
            .ok_or(MemoryPoolError::CounterOverflow)?;
        let next_app_reserved = if pool == MemoryPoolKind::Application {
            Some(state.application_reserved_bytes.checked_add(bytes)
                .ok_or(MemoryPoolError::CounterOverflow)?)
        } else { None };
        let next_applet_reserved = if pool == MemoryPoolKind::Applet {
            Some(state.applet_reserved_bytes.checked_add(bytes)
                .ok_or(MemoryPoolError::CounterOverflow)?)
        } else { None };
        state.used[index] = next_used;
        if let Some(reserved) = next_app_reserved { state.application_reserved_bytes = reserved; }
        if let Some(reserved) = next_applet_reserved { state.applet_reserved_bytes = reserved; }
        Ok(MemoryPoolLease {
            state: Arc::clone(&self.state),
            pool,
            bytes,
            borrowed: false,
        })
    }

    /// Temporarily charge a non-Application pool while work owned by another
    /// pool uses its allowance. The Application pool is never a borrow source.
    pub fn borrow_temporary(
        &self,
        source: MemoryPoolKind,
        borrower: MemoryPoolKind,
        bytes: u64,
    ) -> Result<TemporaryMemoryBorrow, MemoryPoolError> {
        if bytes == 0 {
            return Err(MemoryPoolError::InvalidConfiguration);
        }
        if source == MemoryPoolKind::Application {
            return Err(MemoryPoolError::ApplicationPoolCannotBeBorrowed);
        }
        if source == borrower {
            return Err(MemoryPoolError::SamePoolBorrow);
        }

        let mut state = self.lock();
        let index = source.index();
        let pool_available = state.limits[index].saturating_sub(state.used[index]);
        if bytes > pool_available {
            return Err(MemoryPoolError::PoolLimitExceeded {
                pool: source,
                requested_bytes: bytes,
                available_bytes: pool_available,
            });
        }
        let borrow_available = state
            .temporary_borrow_limit
            .saturating_sub(state.temporary_borrowed);
        if bytes > borrow_available {
            return Err(MemoryPoolError::TemporaryBorrowLimitExceeded {
                requested_bytes: bytes,
                available_bytes: borrow_available,
            });
        }

        let new_used = state.used[index]
            .checked_add(bytes)
            .ok_or(MemoryPoolError::CounterOverflow)?;
        let new_borrowed = state.borrowed[index]
            .checked_add(bytes)
            .ok_or(MemoryPoolError::CounterOverflow)?;
        let new_total_borrowed = state.temporary_borrowed
            .checked_add(bytes)
            .ok_or(MemoryPoolError::CounterOverflow)?;
        state.used[index] = new_used;
        state.borrowed[index] = new_borrowed;
        state.temporary_borrowed = new_total_borrowed;

        Ok(TemporaryMemoryBorrow {
            lease: Some(MemoryPoolLease {
                state: Arc::clone(&self.state),
                pool: source,
                bytes,
                borrowed: true,
            }),
            borrower,
        })
    }

    /// Synchronize the shared Application backing baseline with the guest CPU
    /// and Tegra buffer allocators without overwriting auxiliary RAII leases.
    pub fn set_applet_usage(&self, committed_ui_bytes: u64) -> Result<MemoryPoolSnapshot, MemoryPoolError> {
        let mut state = self.lock();
        let index = MemoryPoolKind::Applet.index();
        let combined = committed_ui_bytes
            .checked_add(state.applet_reserved_bytes)
            .and_then(|value| value.checked_add(state.borrowed[index]))
            .ok_or(MemoryPoolError::CounterOverflow)?;
        if combined > state.limits[index] {
            return Err(MemoryPoolError::PoolLimitExceeded {
                pool: MemoryPoolKind::Applet,
                requested_bytes: combined,
                available_bytes: state.limits[index],
            });
        }
        state.used[index] = combined;
        Ok(state.snapshot())
    }

    pub fn set_application_usage(&self, committed_guest_bytes: u64) -> Result<MemoryPoolSnapshot, MemoryPoolError> {
        let mut state = self.lock();
        let index = MemoryPoolKind::Application.index();
        let combined = committed_guest_bytes.checked_add(state.application_reserved_bytes)
            .ok_or(MemoryPoolError::CounterOverflow)?;
        if combined > state.limits[index] {
            return Err(MemoryPoolError::PoolLimitExceeded {
                pool: MemoryPoolKind::Application,
                requested_bytes: combined,
                available_bytes: state.limits[index],
            });
        }
        state.used[index] = combined;
        Ok(state.snapshot())
    }

    /// Lower or raise the Application ceiling without invalidating live pages.
    pub fn set_application_limit(&self, requested_bytes: u64) -> Result<MemoryPoolSnapshot, MemoryPoolError> {
        // Zero is the explicit "recompute from current pressure" request used
        // by the live guest-memory owner. It may shrink the resident budget, but
        // never below the minimum backing envelope or currently committed pages.
        if requested_bytes != 0
            && !(MINIMUM_APPLICATION_POOL_BYTES..=SWITCH_APPLICATION_POOL_LIMIT_BYTES)
                .contains(&requested_bytes)
        {
            return Err(MemoryPoolError::InvalidConfiguration);
        }
        let mut state = self.lock();
        let index = MemoryPoolKind::Application.index();
        let requested = if requested_bytes == 0 {
            MINIMUM_APPLICATION_POOL_BYTES
        } else {
            requested_bytes
        };
        state.limits[index] = requested.max(state.used[index]).max(MINIMUM_APPLICATION_POOL_BYTES);
        Ok(state.snapshot())
    }
    /// Change limits after a new Android sample. Existing leases are never
    /// invalidated; a lowered limit bottoms out at current usage until leases
    /// retire naturally.
    pub fn reconfigure(&self, plan: MemoryPoolPlan) -> Result<MemoryPoolSnapshot, MemoryPoolError> {
        if plan.status != MemoryPoolPlanStatus::Ready.code()
            || !(MINIMUM_APPLICATION_POOL_BYTES..=SWITCH_APPLICATION_POOL_LIMIT_BYTES)
                .contains(&plan.application_pool_limit_bytes)
            || !(APPLET_POOL_GAMEPLAY_BYTES..=APPLET_POOL_IDLE_LIMIT_BYTES)
                .contains(&plan.applet_pool_limit_bytes)
            || plan.system_pool_limit_bytes != SYSTEM_POOL_LIMIT_BYTES
            || plan.temporary_borrow_limit_bytes > TEMPORARY_BORROW_LIMIT_BYTES
        {
            return Err(MemoryPoolError::InvalidConfiguration);
        }
        let mut state = self.lock();
        let requested = [
            plan.application_pool_limit_bytes,
            plan.applet_pool_limit_bytes,
            plan.system_pool_limit_bytes,
        ];
        for (index, limit) in requested.into_iter().enumerate() {
            state.limits[index] = limit.max(state.used[index]);
        }
        state.temporary_borrow_limit =
            plan.temporary_borrow_limit_bytes.max(state.temporary_borrowed);
        Ok(state.snapshot())
    }
}

/// A normal reservation. It is intentionally non-Clone so it is released once.
#[derive(Debug)]
pub struct MemoryPoolLease {
    state: Arc<Mutex<PoolState>>,
    pool: MemoryPoolKind,
    bytes: u64,
    borrowed: bool,
}

impl MemoryPoolLease {
    pub const fn pool(&self) -> MemoryPoolKind { self.pool }
    pub const fn bytes(&self) -> u64 { self.bytes }

    /// Resize a normal reservation while preserving its pool charge. Borrow
    /// leases are fixed-size so a temporary loan cannot exceed its ceiling.
    pub fn resize(&mut self, bytes: u64) -> Result<(), MemoryPoolError> {
        if self.borrowed || bytes == 0 { return Err(MemoryPoolError::InvalidConfiguration); }
        let mut state = self.state.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let index = self.pool.index();
        if bytes > self.bytes {
            let additional = bytes - self.bytes;
            let available = state.limits[index].saturating_sub(state.used[index]);
            if additional > available {
                return Err(MemoryPoolError::PoolLimitExceeded {
                    pool: self.pool,
                    requested_bytes: additional,
                    available_bytes: available,
                });
            }
            let next_used = state.used[index].checked_add(additional)
                .ok_or(MemoryPoolError::CounterOverflow)?;
            let next_app_reserved = if self.pool == MemoryPoolKind::Application {
                Some(state.application_reserved_bytes.checked_add(additional)
                    .ok_or(MemoryPoolError::CounterOverflow)?)
            } else { None };
            let next_applet_reserved = if self.pool == MemoryPoolKind::Applet {
                Some(state.applet_reserved_bytes.checked_add(additional)
                    .ok_or(MemoryPoolError::CounterOverflow)?)
            } else { None };
            state.used[index] = next_used;
            if let Some(reserved) = next_app_reserved { state.application_reserved_bytes = reserved; }
            if let Some(reserved) = next_applet_reserved { state.applet_reserved_bytes = reserved; }
        } else {
            let released = self.bytes - bytes;
            state.used[index] = state.used[index].saturating_sub(released);
            if self.pool == MemoryPoolKind::Application {
                state.application_reserved_bytes = state.application_reserved_bytes.saturating_sub(released);
            }
            if self.pool == MemoryPoolKind::Applet {
                state.applet_reserved_bytes = state.applet_reserved_bytes.saturating_sub(released);
            }
        }
        self.bytes = bytes;
        Ok(())
    }
}

impl Drop for MemoryPoolLease {
    fn drop(&mut self) {
        let mut state = self.state.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let index = self.pool.index();
        state.used[index] = state.used[index].saturating_sub(self.bytes);
        if self.pool == MemoryPoolKind::Application && !self.borrowed {
            state.application_reserved_bytes = state.application_reserved_bytes.saturating_sub(self.bytes);
        }
        if self.pool == MemoryPoolKind::Applet && !self.borrowed {
            state.applet_reserved_bytes = state.applet_reserved_bytes.saturating_sub(self.bytes);
        }
        if self.borrowed {
            state.borrowed[index] = state.borrowed[index].saturating_sub(self.bytes);
            state.temporary_borrowed =
                state.temporary_borrowed.saturating_sub(self.bytes);
        }
    }
}

impl PartialEq for MemoryPoolLease {
    fn eq(&self, other: &Self) -> bool {
        self.pool == other.pool && self.bytes == other.bytes && self.borrowed == other.borrowed
    }
}
impl Eq for MemoryPoolLease {}

/// A scoped temporary loan. Dropping it returns the source pool's allowance.
#[derive(Debug)]
pub struct TemporaryMemoryBorrow {
    lease: Option<MemoryPoolLease>,
    borrower: MemoryPoolKind,
}

impl TemporaryMemoryBorrow {
    pub const fn borrower(&self) -> MemoryPoolKind { self.borrower }
    pub fn bytes(&self) -> u64 {
        self.lease.as_ref().map_or(0, MemoryPoolLease::bytes)
    }

    pub fn release(mut self) {
        // Taking the lease drops it immediately and returns bytes to its source pool.
        self.lease.take();
    }
}

pub fn abi_self_check() -> bool {
    MEMORY_POOL_PAGE_SIZE == 0x1000
        && SWITCH_GUEST_DRAM_LIMIT_BYTES == 4 * 1024 * 1024 * 1024
        && SWITCH_APPLICATION_POOL_LIMIT_BYTES == 3285 * 1024 * 1024
        && APPLET_POOL_GAMEPLAY_BYTES == 16 * 1024 * 1024
        && APPLET_POOL_IDLE_LIMIT_BYTES == 40 * 1024 * 1024
        && SYSTEM_POOL_LIMIT_BYTES == 48 * 1024 * 1024
        && SYSTEM_CORE_TARGET_BYTES + SYSTEM_MOD_ASSET_HEAP_BYTES
            + SYSTEM_METADATA_RESERVE_BYTES == SYSTEM_POOL_LIMIT_BYTES
        && SYSTEM_BASE_RESERVED_BYTES == 16 * 1024 * 1024
        && TEMPORARY_BORROW_LIMIT_BYTES == 10 * 1024 * 1024
        && RENDERER_STAGING_RESERVE_BYTES == 16 * 1024 * 1024
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(total: u64, available: u64) -> MemoryPoolSample {
        MemoryPoolSample {
            total_memory_bytes: total,
            available_memory_bytes: available,
            memory_threshold_bytes: 512 * 1024 * 1024,
            low_memory: false,
            low_ram_device: false,
        }
    }

    #[test]
    fn gpu_backing_uses_remaining_application_envelope_without_fixed_split() {
        let plan = calculate_memory_pool_plan(
            sample(8 * 1024 * 1024 * 1024, 5 * 1024 * 1024 * 1024),
            true,
        );
        let cpu_committed = 700 * 1024 * 1024;
        let renderer_reserve = RENDERER_STAGING_RESERVE_BYTES;
        let expected = plan.application_pool_limit_bytes - cpu_committed - renderer_reserve;
        assert_eq!(
            application_gpu_backing_limit_bytes(plan, cpu_committed, renderer_reserve),
            expected - expected % MEMORY_POOL_PAGE_SIZE,
        );
    }

    #[test]
    fn gpu_backing_fails_closed_when_cpu_and_renderer_consume_the_application_envelope() {
        let plan = calculate_memory_pool_plan(
            sample(8 * 1024 * 1024 * 1024, 5 * 1024 * 1024 * 1024),
            true,
        );
        assert_eq!(
            application_gpu_backing_limit_bytes(
                plan,
                plan.application_pool_limit_bytes,
                RENDERER_STAGING_RESERVE_BYTES,
            ),
            0,
        );
    }

    #[test]
    fn gameplay_plan_reserves_applet_and_system_before_guest_backing() {
        let plan = calculate_memory_pool_plan(
            sample(8 * 1024 * 1024 * 1024, 5 * 1024 * 1024 * 1024),
            true,
        );
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, 1024 * 1024 * 1024);
        assert_eq!(plan.applet_pool_limit_bytes, 16 * 1024 * 1024);
        assert_eq!(plan.system_pool_limit_bytes, 48 * 1024 * 1024);
        assert_eq!(plan.application_pool_limit_bytes, SWITCH_APPLICATION_POOL_LIMIT_BYTES);
    }

    #[test]
    fn idle_ui_can_use_forty_mib_without_changing_guest_dram_model() {
        let plan = calculate_memory_pool_plan(
            sample(8 * 1024 * 1024 * 1024, 5 * 1024 * 1024 * 1024),
            false,
        );
        assert_eq!(plan.applet_pool_limit_bytes, APPLET_POOL_IDLE_LIMIT_BYTES);
        assert_eq!(plan.guest_dram_limit_bytes, SWITCH_GUEST_DRAM_LIMIT_BYTES);
        assert_eq!(plan.application_pool_limit_bytes, SWITCH_APPLICATION_POOL_LIMIT_BYTES);
    }

    #[test]
    fn application_pool_never_exceeds_the_standard_3285_mib_switch_limit() {
        let plan = calculate_memory_pool_plan(
            sample(16 * 1024 * 1024 * 1024, 15 * 1024 * 1024 * 1024),
            true,
        );
        assert_eq!(plan.status, 0);
        assert_eq!(plan.guest_dram_limit_bytes, SWITCH_GUEST_DRAM_LIMIT_BYTES);
        assert_eq!(plan.application_pool_limit_bytes, SWITCH_APPLICATION_POOL_LIMIT_BYTES);
        assert!(plan.application_pool_limit_bytes < plan.guest_dram_limit_bytes);
    }

    #[test]
    fn low_ram_signal_increases_host_reserve_but_does_not_apply_a_512_mib_guest_cap() {
        let mut input = sample(
            4 * 1024 * 1024 * 1024,
            3 * 1024 * 1024 * 1024,
        );
        input.low_ram_device = true;
        let plan = calculate_memory_pool_plan(input, true);
        assert_eq!(plan.status, 0);
        assert!(plan.application_pool_limit_bytes > 512 * 1024 * 1024);
        assert_eq!(plan.guest_dram_limit_bytes, SWITCH_GUEST_DRAM_LIMIT_BYTES);
    }

    #[test]
    fn android_low_memory_stops_new_application_commitment() {
        let mut input = sample(
            8 * 1024 * 1024 * 1024,
            6 * 1024 * 1024 * 1024,
        );
        input.low_memory = true;
        let plan = calculate_memory_pool_plan(input, true);
        assert_eq!(plan.status, MemoryPoolPlanStatus::AndroidLowMemory.code());
        assert_eq!(plan.application_pool_limit_bytes, 0);
    }

    #[test]
    fn invalid_samples_fail_closed() {
        for input in [
            sample(0, 0),
            sample(8 * 1024 * 1024 * 1024, 9 * 1024 * 1024 * 1024),
        ] {
            assert_eq!(
                calculate_memory_pool_plan(input, true).status,
                MemoryPoolPlanStatus::InvalidSample.code(),
            );
        }
    }

    #[test]
    fn active_pool_manager_accounts_live_usage_and_releases_raii_borrows() {
        clear_active_memory_pools();
        let plan = MemoryPoolPlan {
            status: MemoryPoolPlanStatus::Ready.code(),
            application_pool_limit_bytes: 1024 * 1024 * 1024,
            applet_pool_limit_bytes: APPLET_POOL_GAMEPLAY_BYTES,
            system_pool_limit_bytes: SYSTEM_POOL_LIMIT_BYTES,
            temporary_borrow_limit_bytes: TEMPORARY_BORROW_LIMIT_BYTES,
            ..MemoryPoolPlan::default()
        };
        let configured = configure_active_memory_pools(plan).unwrap();
        assert_eq!(configured.system.used_bytes, SYSTEM_BASE_RESERVED_BYTES);

        let application = set_active_application_usage(256 * 1024 * 1024)
            .unwrap()
            .unwrap();
        assert_eq!(application.application.used_bytes, 256 * 1024 * 1024);

        {
            let borrow = borrow_active_memory_pool(
                MemoryPoolKind::System,
                MemoryPoolKind::Application,
                TEMPORARY_BORROW_LIMIT_BYTES,
            )
            .unwrap()
            .unwrap();
            assert_eq!(borrow.bytes(), TEMPORARY_BORROW_LIMIT_BYTES);
        }

        // A second full-size loan succeeds only if Drop returned the first one.
        let second = borrow_active_memory_pool(
            MemoryPoolKind::System,
            MemoryPoolKind::Application,
            TEMPORARY_BORROW_LIMIT_BYTES,
        )
        .unwrap()
        .unwrap();
        drop(second);

        let live_application = reserve_active_memory_pool(
            MemoryPoolKind::Application,
            5 * 1024 * 1024,
        ).unwrap().unwrap();
        let before_reset = active_application_reserved_bytes();
        assert_eq!(before_reset, 5 * 1024 * 1024);
        clear_active_memory_pools();
        assert!(reserve_active_memory_pool(
            MemoryPoolKind::Application,
            MEMORY_POOL_PAGE_SIZE,
        ).is_err());
        configure_active_memory_pools(plan).unwrap();
        assert_eq!(active_application_reserved_bytes(), before_reset);
        let refreshed = set_active_application_usage(256 * 1024 * 1024).unwrap().unwrap();
        assert_eq!(refreshed.application.used_bytes, 261 * 1024 * 1024);
        drop(live_application);
        assert_eq!(active_application_reserved_bytes(), 0);
        clear_active_memory_pools();
    }

    fn manager() -> MemoryPoolManager {
        MemoryPoolManager::new(MemoryPoolPlan {
            status: 0,
            application_pool_limit_bytes: 1024 * 1024 * 1024,
            applet_pool_limit_bytes: 16 * 1024 * 1024,
            system_pool_limit_bytes: 48 * 1024 * 1024,
            temporary_borrow_limit_bytes: TEMPORARY_BORROW_LIMIT_BYTES,
            ..MemoryPoolPlan::default()
        }).unwrap()
    }

    #[test]
    fn system_pool_keeps_core_and_metadata_reserves_and_bounds_mod_heap() {
        let pools = manager();
        assert_eq!(pools.snapshot().system.used_bytes, SYSTEM_BASE_RESERVED_BYTES);
        assert_eq!(
            pools.snapshot().system.limit_bytes - pools.snapshot().system.used_bytes,
            SYSTEM_MOD_ASSET_HEAP_BYTES,
        );

        let mod_heap = pools
            .reserve(MemoryPoolKind::System, SYSTEM_MOD_ASSET_HEAP_BYTES)
            .unwrap();
        assert_eq!(
            pools.snapshot().system.used_bytes,
            SYSTEM_POOL_LIMIT_BYTES,
        );
        assert!(matches!(
            pools.reserve(MemoryPoolKind::System, MEMORY_POOL_PAGE_SIZE),
            Err(MemoryPoolError::PoolLimitExceeded { .. })
        ));
        drop(mod_heap);
        assert_eq!(
            pools.snapshot().system.used_bytes,
            SYSTEM_BASE_RESERVED_BYTES,
        );
    }

    #[test]
    fn normal_leases_are_bounded_and_return_on_drop() {
        let pools = manager();
        let lease = pools.reserve(MemoryPoolKind::Applet, 8 * 1024 * 1024).unwrap();
        assert_eq!(pools.snapshot().applet.used_bytes, 8 * 1024 * 1024);
        assert!(matches!(
            pools.reserve(MemoryPoolKind::Applet, 9 * 1024 * 1024),
            Err(MemoryPoolError::PoolLimitExceeded { .. })
        ));
        drop(lease);
        assert_eq!(pools.snapshot().applet.used_bytes, 0);
    }

    #[test]
    fn temporary_borrow_is_capped_and_returns_to_source_pool() {
        let pools = manager();
        let borrowed = pools.borrow_temporary(
            MemoryPoolKind::System,
            MemoryPoolKind::Application,
            TEMPORARY_BORROW_LIMIT_BYTES,
        ).unwrap();
        let snapshot = pools.snapshot();
        assert_eq!(snapshot.system.borrowed_bytes, TEMPORARY_BORROW_LIMIT_BYTES);
        assert_eq!(snapshot.total_temporary_borrowed_bytes, TEMPORARY_BORROW_LIMIT_BYTES);
        assert!(matches!(
            pools.borrow_temporary(
                MemoryPoolKind::Applet,
                MemoryPoolKind::Application,
                1,
            ),
            Err(MemoryPoolError::TemporaryBorrowLimitExceeded { .. })
        ));
        drop(borrowed);
        let snapshot = pools.snapshot();
        assert_eq!(snapshot.system.used_bytes, SYSTEM_BASE_RESERVED_BYTES);
        assert_eq!(snapshot.system.borrowed_bytes, 0);
        assert_eq!(snapshot.total_temporary_borrowed_bytes, 0);
    }

    #[test]
    fn application_pool_cannot_be_used_as_a_temporary_borrow_source() {
        let pools = manager();
        assert_eq!(
            pools.borrow_temporary(
                MemoryPoolKind::Application,
                MemoryPoolKind::System,
                1,
            ).err(),
            Some(MemoryPoolError::ApplicationPoolCannotBeBorrowed),
        );
    }

    #[test]
    fn applet_ui_baseline_and_raii_assets_share_one_limit() {
        let pools = manager();
        let baseline = 3 * 1024 * 1024;
        let first = pools.set_applet_usage(baseline).unwrap();
        assert_eq!(first.applet.used_bytes, baseline);
        let mut asset = pools.reserve(MemoryPoolKind::Applet, 2 * 1024 * 1024).unwrap();
        assert_eq!(pools.snapshot().applet.used_bytes, baseline + 2 * 1024 * 1024);
        assert!(matches!(
            pools.set_applet_usage(15 * 1024 * 1024),
            Err(MemoryPoolError::PoolLimitExceeded { pool: MemoryPoolKind::Applet, .. })
        ));
        asset.resize(1024 * 1024).unwrap();
        assert_eq!(pools.snapshot().applet.used_bytes, baseline + 1024 * 1024);
        drop(asset);
        assert_eq!(pools.snapshot().applet.used_bytes, baseline);
    }

    #[test]
    fn applet_usage_refresh_preserves_temporary_borrow() {
        let pools = manager();
        let borrow = pools.borrow_temporary(
            MemoryPoolKind::Applet,
            MemoryPoolKind::System,
            1024 * 1024,
        ).unwrap();
        let snapshot = pools.set_applet_usage(2 * 1024 * 1024).unwrap();
        assert_eq!(snapshot.applet.used_bytes, 3 * 1024 * 1024);
        assert_eq!(snapshot.applet.borrowed_bytes, 1024 * 1024);
        drop(borrow);
        assert_eq!(pools.snapshot().applet.used_bytes, 2 * 1024 * 1024);
    }

    #[test]
    fn applet_usage_refresh_preserves_live_asset_leases() {
        let pools = manager();
        let lease = pools.reserve(MemoryPoolKind::Applet, 2 * 1024 * 1024).unwrap();
        let first = pools.set_applet_usage(1 * 1024 * 1024).unwrap();
        assert_eq!(first.applet.used_bytes, 3 * 1024 * 1024);
        let next = pools.set_applet_usage(4 * 1024 * 1024).unwrap();
        assert_eq!(next.applet.used_bytes, 6 * 1024 * 1024);
        drop(lease);
        assert_eq!(pools.snapshot().applet.used_bytes, 4 * 1024 * 1024);
    }

    #[test]
    fn application_backing_and_raii_allocations_share_one_limit() {
        let pools = manager();
        let limit = pools.snapshot().application.limit_bytes;
        pools.set_application_usage(limit - 8 * 1024 * 1024).unwrap();
        let mut lease = pools.reserve(MemoryPoolKind::Application, 4 * 1024 * 1024).unwrap();
        assert_eq!(pools.snapshot().application.used_bytes, limit - 4 * 1024 * 1024);
        assert!(matches!(
            pools.reserve(MemoryPoolKind::Application, 8 * 1024 * 1024),
            Err(MemoryPoolError::PoolLimitExceeded { pool: MemoryPoolKind::Application, .. })
        ));
        lease.resize(2 * 1024 * 1024).unwrap();
        assert_eq!(pools.snapshot().application.used_bytes, limit - 6 * 1024 * 1024);
        drop(lease);
        assert_eq!(pools.snapshot().application.used_bytes, limit - 8 * 1024 * 1024);
    }

    #[test]
    fn application_backing_refresh_preserves_outstanding_raii_leases() {
        let pools = manager();
        let lease = pools.reserve(MemoryPoolKind::Application, 8 * 1024 * 1024).unwrap();
        let first = pools.set_application_usage(32 * 1024 * 1024).unwrap();
        assert_eq!(first.application.used_bytes, 40 * 1024 * 1024);
        let next = pools.set_application_usage(48 * 1024 * 1024).unwrap();
        assert_eq!(next.application.used_bytes, 56 * 1024 * 1024);
        drop(lease);
        assert_eq!(pools.snapshot().application.used_bytes, 48 * 1024 * 1024);
    }

    #[test]
    fn application_backing_refresh_rejects_overcommit_without_mutating_baseline() {
        let pools = manager();
        let limit = pools.snapshot().application.limit_bytes;
        pools.set_application_usage(limit - 4 * 1024 * 1024).unwrap();
        let lease = pools.reserve(MemoryPoolKind::Application, 4 * 1024 * 1024).unwrap();
        assert!(matches!(
            pools.set_application_usage(limit),
            Err(MemoryPoolError::PoolLimitExceeded { pool: MemoryPoolKind::Application, .. })
        ));
        assert_eq!(pools.snapshot().application.used_bytes, limit);
        drop(lease);
        assert_eq!(pools.snapshot().application.used_bytes, limit - 4 * 1024 * 1024);
    }

    #[test]
    fn application_limit_never_falls_below_live_guest_pages() {
        let pools = manager();
        pools.set_application_usage(128 * 1024 * 1024).unwrap();
        let snapshot = pools.set_application_limit(0).unwrap();
        assert_eq!(snapshot.application.limit_bytes, 128 * 1024 * 1024);
        assert_eq!(snapshot.application.used_bytes, 128 * 1024 * 1024);
    }
    #[test]
    fn reconfiguration_never_revokes_live_leases() {
        let pools = manager();
        let lease = pools.reserve(MemoryPoolKind::Applet, 12 * 1024 * 1024).unwrap();
        let plan = MemoryPoolPlan {
            status: 0,
            application_pool_limit_bytes: 512 * 1024 * 1024,
            applet_pool_limit_bytes: APPLET_POOL_GAMEPLAY_BYTES,
            system_pool_limit_bytes: SYSTEM_POOL_LIMIT_BYTES,
            temporary_borrow_limit_bytes: TEMPORARY_BORROW_LIMIT_BYTES,
            ..MemoryPoolPlan::default()
        };
        let snapshot = pools.reconfigure(plan).unwrap();
        assert_eq!(snapshot.applet.limit_bytes, APPLET_POOL_GAMEPLAY_BYTES);
        assert_eq!(snapshot.applet.used_bytes, 12 * 1024 * 1024);
        assert!(matches!(
            pools.reserve(MemoryPoolKind::Applet, 5 * 1024 * 1024),
            Err(MemoryPoolError::PoolLimitExceeded { .. })
        ));
        drop(lease);
        assert_eq!(pools.snapshot().applet.used_bytes, 0);
    }

    #[test]
    fn application_pool_rejects_limits_below_the_minimum_backing_budget() {
        let pools = manager();
        assert_eq!(
            pools.set_application_limit(MINIMUM_APPLICATION_POOL_BYTES - 1).err(),
            Some(MemoryPoolError::InvalidConfiguration),
        );
        let mut plan = MemoryPoolPlan {
            status: 0,
            application_pool_limit_bytes: MINIMUM_APPLICATION_POOL_BYTES - 1,
            applet_pool_limit_bytes: APPLET_POOL_GAMEPLAY_BYTES,
            system_pool_limit_bytes: SYSTEM_POOL_LIMIT_BYTES,
            temporary_borrow_limit_bytes: TEMPORARY_BORROW_LIMIT_BYTES,
            ..MemoryPoolPlan::default()
        };
        assert_eq!(
            MemoryPoolManager::new(plan).err(),
            Some(MemoryPoolError::InvalidConfiguration),
        );
        plan.application_pool_limit_bytes = MINIMUM_APPLICATION_POOL_BYTES;
        assert!(MemoryPoolManager::new(plan).is_ok());
    }

    #[test]
    fn explicit_temporary_borrow_release_returns_bytes_immediately() {
        let pools = manager();
        let borrowed = pools.borrow_temporary(
            MemoryPoolKind::System,
            MemoryPoolKind::Application,
            1024,
        ).unwrap();
        assert_eq!(pools.snapshot().total_temporary_borrowed_bytes, 1024);
        borrowed.release();
        let snapshot = pools.snapshot();
        assert_eq!(snapshot.total_temporary_borrowed_bytes, 0);
        assert_eq!(snapshot.system.borrowed_bytes, 0);
        assert_eq!(snapshot.system.used_bytes, SYSTEM_BASE_RESERVED_BYTES);
    }

    #[test]
    fn failed_memory_sample_produces_no_gpu_backing_allowance() {
        let plan = calculate_memory_pool_plan(sample(0, 0), true);
        assert_eq!(application_gpu_backing_limit_bytes(plan, 0, RENDERER_STAGING_RESERVE_BYTES), 0);
    }

    #[test]
    fn cpu_and_gpu_limits_are_symmetric_residuals_of_one_envelope() {
        let plan = calculate_memory_pool_plan(
            sample(8 * 1024 * 1024 * 1024, 2 * 1024 * 1024 * 1024),
            true,
        );
        let cpu = application_cpu_backing_limit_bytes(plan, 128 * 1024 * 1024, RENDERER_STAGING_RESERVE_BYTES);
        let gpu = application_gpu_backing_limit_bytes(plan, 256 * 1024 * 1024, RENDERER_STAGING_RESERVE_BYTES);
        assert_eq!(cpu, plan.application_pool_limit_bytes - 128 * 1024 * 1024 - RENDERER_STAGING_RESERVE_BYTES);
        assert_eq!(gpu, plan.application_pool_limit_bytes - 256 * 1024 * 1024 - RENDERER_STAGING_RESERVE_BYTES);
        assert_eq!(application_cpu_backing_limit_bytes(plan, u64::MAX, 0), 0);
    }

    #[test]
    fn gpu_budget_is_page_aligned_and_saturates_at_zero() {
        let plan = calculate_memory_pool_plan(
            sample(8 * 1024 * 1024 * 1024, 2 * 1024 * 1024 * 1024),
            true,
        );
        let budget = application_gpu_backing_limit_bytes(plan, 128 * 1024 * 1024, RENDERER_STAGING_RESERVE_BYTES);
        assert_eq!(budget % MEMORY_POOL_PAGE_SIZE, 0);
        assert!(budget < plan.application_pool_limit_bytes);
        assert_eq!(application_gpu_backing_limit_bytes(plan, u64::MAX, 0), 0);
    }

    #[test]
    fn abi_constants_are_stable() {
        assert!(abi_self_check());
    }
}
