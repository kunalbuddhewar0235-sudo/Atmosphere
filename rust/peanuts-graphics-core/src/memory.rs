//! Hard-capped Vulkan/guest-GPU allocation accounting with safe LRU eviction planning.
//!
//! The manager deliberately does not destroy Vulkan objects. The C++ Vulkan owner
//! must first prove that an allocation has no outstanding lease and that its last
//! submission has completed, then destroy the object and call `forget`. This keeps
//! Vulkan lifetime rules on the side that owns VkDevice and submission fences.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

pub const DEFAULT_VRAM_BUDGET_BYTES: u64 = 1_395_864_371; // 1.3 GiB
pub const DEFAULT_SOFT_LIMIT_PERCENT: u32 = 80;

pub const STATUS_OK: i32 = 0;
pub const STATUS_EVICTION_REQUIRED: i32 = 1;
pub const STATUS_HARD_LIMIT_BLOCKED: i32 = 2;
pub const STATUS_BUFFER_TOO_SMALL: i32 = 3;
pub const STATUS_INVALID_ARGUMENT: i32 = -1;
pub const STATUS_DUPLICATE_ID: i32 = -2;
pub const STATUS_NOT_FOUND: i32 = -3;
pub const STATUS_HARD_CAP_EXCEEDED: i32 = -4;
pub const STATUS_UNSAFE_EVICTION: i32 = -5;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MemoryStats {
    pub budget_bytes: u64,
    pub soft_limit_bytes: u64,
    pub used_bytes: u64,
    pub allocation_count: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EvictionPlan {
    pub allocation_ids: Vec<u64>,
    pub projected_after_bytes: u64,
    pub soft_pressure: bool,
    pub reaches_soft_limit: bool,
    pub hard_limit_blocked: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Allocation {
    bytes: u64,
    last_use_serial: u64,
    last_touch: u64,
    pinned: bool,
}

struct State {
    budget_bytes: u64,
    soft_limit_bytes: u64,
    soft_limit_percent: u32,
    used_bytes: u64,
    next_touch: u64,
    // Zero is the exhausted sentinel. IDs are never wrapped or reused.
    next_allocation_id: u64,
    allocations: BTreeMap<u64, Allocation>,
}

pub struct VramManager {
    state: Mutex<State>,
}

impl VramManager {
    pub fn new(budget_bytes: u64, soft_limit_percent: u32) -> Option<Self> {
        if budget_bytes == 0 || !(1..=100).contains(&soft_limit_percent) {
            return None;
        }
        let soft_limit_bytes = budget_bytes
            .saturating_mul(u64::from(soft_limit_percent))
            / 100;
        Some(Self {
            state: Mutex::new(State {
                budget_bytes,
                soft_limit_bytes,
                soft_limit_percent,
                used_bytes: 0,
                next_touch: 1,
                next_allocation_id: 1,
                allocations: BTreeMap::new(),
            }),
        })
    }

    pub fn new_default() -> Self {
        Self::new(DEFAULT_VRAM_BUDGET_BYTES, DEFAULT_SOFT_LIMIT_PERCENT)
            .expect("validated default VRAM manager configuration")
    }

    /// Reconfigure the hard budget without invalidating live allocations.
    /// A reduced limit bottoms out at current use, blocking new allocations until
    /// fence-safe cache retirement brings usage below the requested ceiling.
    /// A zero request therefore closes the allocator to new allocations.
    pub fn set_budget_bytes(&self, requested_bytes: u64) -> u64 {
        let mut state = self.lock();
        let applied = requested_bytes.max(state.used_bytes);
        state.budget_bytes = applied;
        state.soft_limit_bytes = applied
            .saturating_mul(u64::from(state.soft_limit_percent))
            / 100;
        applied
    }


    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Allocate a manager-scoped ID. Zero means the 64-bit ID space is exhausted.
    /// The mutex makes concurrent allocation linearizable, and checked_add prevents
    /// wraparound from reissuing IDs that may still be retained by C++ Vulkan owners.
    pub fn allocate_id(&self) -> u64 {
        let mut state = self.lock();
        while state.next_allocation_id != 0 {
            let allocation_id = state.next_allocation_id;
            state.next_allocation_id = allocation_id.checked_add(1).unwrap_or(0);
            if !state.allocations.contains_key(&allocation_id) {
                return allocation_id;
            }
        }
        0
    }

    fn next_touch(state: &mut State) -> u64 {
        if state.next_touch == u64::MAX {
            let mut order: Vec<(u64, u64)> = state
                .allocations
                .iter()
                .map(|(&id, allocation)| (allocation.last_touch, id))
                .collect();
            order.sort_unstable();
            for (index, (_, id)) in order.into_iter().enumerate() {
                if let Some(allocation) = state.allocations.get_mut(&id) {
                    allocation.last_touch = index as u64 + 1;
                }
            }
            state.next_touch = state.allocations.len() as u64 + 1;
        }
        let touch = state.next_touch;
        state.next_touch += 1;
        touch
    }

    /// Register an allocation after its Vulkan backing allocation has succeeded.
    /// The caller must destroy the Vulkan object before calling `forget`.
    pub fn track(
        &self,
        allocation_id: u64,
        bytes: u64,
        last_use_serial: u64,
        pinned: bool,
    ) -> i32 {
        if allocation_id == 0 || bytes == 0 {
            return STATUS_INVALID_ARGUMENT;
        }
        let mut state = self.lock();
        if state.allocations.contains_key(&allocation_id) {
            return STATUS_DUPLICATE_ID;
        }
        let Some(new_used) = state.used_bytes.checked_add(bytes) else {
            return STATUS_HARD_CAP_EXCEEDED;
        };
        if new_used > state.budget_bytes {
            return STATUS_HARD_CAP_EXCEEDED;
        }
        // Explicitly tracked IDs may come from callers that do not use
        // allocate_id(). Advance the cursor past them so a later forget()
        // cannot make that ID eligible for re-issuance.
        if allocation_id >= state.next_allocation_id {
            state.next_allocation_id = allocation_id.checked_add(1).unwrap_or(0);
        }
        let touch = Self::next_touch(&mut state);
        state.allocations.insert(
            allocation_id,
            Allocation {
                bytes,
                last_use_serial,
                last_touch: touch,
                pinned,
            },
        );
        state.used_bytes = new_used;
        STATUS_OK
    }

    /// Update recency and the most recent submission that references an allocation.
    pub fn touch(&self, allocation_id: u64, last_use_serial: u64) -> i32 {
        let mut state = self.lock();
        let touch = Self::next_touch(&mut state);
        let Some(allocation) = state.allocations.get_mut(&allocation_id) else {
            return STATUS_NOT_FOUND;
        };
        allocation.last_touch = touch;
        allocation.last_use_serial = allocation.last_use_serial.max(last_use_serial);
        STATUS_OK
    }

    pub fn set_pinned(&self, allocation_id: u64, pinned: bool) -> i32 {
        let mut state = self.lock();
        let Some(allocation) = state.allocations.get_mut(&allocation_id) else {
            return STATUS_NOT_FOUND;
        };
        allocation.pinned = pinned;
        STATUS_OK
    }

    /// Commit an eviction only after the caller has destroyed the Vulkan resource.
    /// Pinned or in-flight resources are rejected even if a stale plan named them.
    pub fn commit_eviction(&self, allocation_id: u64, completed_submission_serial: u64) -> i32 {
        let mut state = self.lock();
        let Some(allocation) = state.allocations.get(&allocation_id).copied() else {
            return STATUS_NOT_FOUND;
        };
        if allocation.pinned || allocation.last_use_serial > completed_submission_serial {
            return STATUS_UNSAFE_EVICTION;
        }
        state.allocations.remove(&allocation_id);
        state.used_bytes = state.used_bytes.saturating_sub(allocation.bytes);
        STATUS_OK
    }

    /// Remove an allocation that was explicitly destroyed by its Vulkan owner.
    pub fn forget(&self, allocation_id: u64) -> i32 {
        let mut state = self.lock();
        let Some(allocation) = state.allocations.remove(&allocation_id) else {
            return STATUS_NOT_FOUND;
        };
        state.used_bytes = state.used_bytes.saturating_sub(allocation.bytes);
        STATUS_OK
    }

    /// Plan LRU evictions for an incoming allocation. No accounting is changed.
    /// The caller must execute the plan and commit each successfully destroyed
    /// object, then retry admission. In-flight and pinned resources are excluded.
    pub fn plan_eviction(
        &self,
        additional_bytes: u64,
        completed_submission_serial: u64,
    ) -> EvictionPlan {
        let state = self.lock();
        let projected = state.used_bytes.saturating_add(additional_bytes);
        let soft_pressure = projected > state.soft_limit_bytes;
        if !soft_pressure {
            return EvictionPlan {
                projected_after_bytes: projected,
                ..EvictionPlan::default()
            };
        }

        // Evict back to the soft watermark even when admission crosses the
        // hard cap. Stopping at the hard cap would leave avoidable pressure.
        let target = state.soft_limit_bytes;
        let mut candidates: Vec<(u64, u64, u64)> = state
            .allocations
            .iter()
            .filter_map(|(&id, allocation)| {
                (!allocation.pinned
                    && allocation.last_use_serial <= completed_submission_serial)
                    .then_some((allocation.last_touch, id, allocation.bytes))
            })
            .collect();
        candidates.sort_unstable_by_key(|&(touch, id, _)| (touch, id));

        let mut plan = EvictionPlan {
            projected_after_bytes: projected,
            soft_pressure: true,
            ..EvictionPlan::default()
        };
        for (_, id, bytes) in candidates {
            if plan.projected_after_bytes <= target {
                break;
            }
            plan.allocation_ids.push(id);
            plan.projected_after_bytes =
                plan.projected_after_bytes.saturating_sub(bytes);
        }
        plan.reaches_soft_limit = plan.projected_after_bytes <= state.soft_limit_bytes;
        plan.hard_limit_blocked = plan.projected_after_bytes > state.budget_bytes;
        plan
    }

    /// Plan a memory-pressure trim to an explicit target. This is intended for
    /// Android onTrimMemory callbacks; the host still decides which resources are
    /// genuinely safe to destroy.
    pub fn plan_trim(
        &self,
        target_bytes: u64,
        completed_submission_serial: u64,
    ) -> EvictionPlan {
        let state = self.lock();
        let target = target_bytes.min(state.budget_bytes);
        let mut plan = EvictionPlan {
            projected_after_bytes: state.used_bytes,
            soft_pressure: state.used_bytes > state.soft_limit_bytes,
            reaches_soft_limit: state.used_bytes <= state.soft_limit_bytes,
            ..EvictionPlan::default()
        };
        if state.used_bytes <= target {
            return plan;
        }
        let mut candidates: Vec<(u64, u64, u64)> = state
            .allocations
            .iter()
            .filter_map(|(&id, allocation)| {
                (!allocation.pinned
                    && allocation.last_use_serial <= completed_submission_serial)
                    .then_some((allocation.last_touch, id, allocation.bytes))
            })
            .collect();
        candidates.sort_unstable_by_key(|&(touch, id, _)| (touch, id));
        for (_, id, bytes) in candidates {
            if plan.projected_after_bytes <= target {
                break;
            }
            plan.allocation_ids.push(id);
            plan.projected_after_bytes =
                plan.projected_after_bytes.saturating_sub(bytes);
        }
        plan.reaches_soft_limit = plan.projected_after_bytes <= state.soft_limit_bytes;
        plan.hard_limit_blocked = plan.projected_after_bytes > target;
        plan
    }

    pub fn stats(&self) -> MemoryStats {
        let state = self.lock();
        MemoryStats {
            budget_bytes: state.budget_bytes,
            soft_limit_bytes: state.soft_limit_bytes,
            used_bytes: state.used_bytes,
            allocation_count: state.allocations.len() as u64,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VramManagerStatsFfi {
    pub budget_bytes: u64,
    pub soft_limit_bytes: u64,
    pub used_bytes: u64,
    pub allocation_count: u64,
}

#[repr(C)]
pub struct VramManagerOpaque {
    manager: VramManager,
}

fn write_plan(
    plan: EvictionPlan,
    output_ids: *mut u64,
    output_capacity: usize,
    out_count: *mut usize,
    out_projected_after_bytes: *mut u64,
    out_flags: *mut u32,
) -> i32 {
    if out_count.is_null() || out_projected_after_bytes.is_null() || out_flags.is_null()
        || (output_capacity != 0 && output_ids.is_null())
    {
        return STATUS_INVALID_ARGUMENT;
    }
    unsafe {
        *out_count = plan.allocation_ids.len();
        *out_projected_after_bytes = plan.projected_after_bytes;
        *out_flags = (if plan.soft_pressure { 1 } else { 0 })
            | ((if plan.reaches_soft_limit { 1 } else { 0 }) << 1)
            | ((if plan.hard_limit_blocked { 1 } else { 0 }) << 2);
    }
    if plan.allocation_ids.len() > output_capacity {
        return STATUS_BUFFER_TOO_SMALL;
    }
    if !plan.allocation_ids.is_empty() {
        unsafe {
            core::ptr::copy_nonoverlapping(
                plan.allocation_ids.as_ptr(),
                output_ids,
                plan.allocation_ids.len(),
            );
        }
    }
    if plan.hard_limit_blocked {
        STATUS_HARD_LIMIT_BLOCKED
    } else if !plan.allocation_ids.is_empty() {
        STATUS_EVICTION_REQUIRED
    } else {
        STATUS_OK
    }
}

#[no_mangle]
pub extern "C" fn peanuts_vram_manager_create(
    budget_bytes: u64,
    soft_limit_percent: u32,
) -> *mut VramManagerOpaque {
    let budget = if budget_bytes == 0 {
        DEFAULT_VRAM_BUDGET_BYTES
    } else {
        budget_bytes
    };
    let percentage = if soft_limit_percent == 0 {
        DEFAULT_SOFT_LIMIT_PERCENT
    } else {
        soft_limit_percent
    };
    let Some(manager) = VramManager::new(budget, percentage) else {
        return core::ptr::null_mut();
    };
    Box::into_raw(Box::new(VramManagerOpaque { manager }))
}

#[no_mangle]
pub extern "C" fn peanuts_vram_manager_create_default() -> *mut VramManagerOpaque {
    peanuts_vram_manager_create(0, 0)
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_vram_manager_destroy(manager: *mut VramManagerOpaque) {
    if !manager.is_null() {
        drop(unsafe { Box::from_raw(manager) });
    }
}

/// Returns a unique, manager-scoped allocation ID, or zero for an invalid manager
/// or exhausted ID space.
#[no_mangle]
pub unsafe extern "C" fn peanuts_vram_manager_allocate_id(
    manager: *mut VramManagerOpaque,
) -> u64 {
    let Some(manager) = (unsafe { manager.as_ref() }) else {
        return 0;
    };
    manager.manager.allocate_id()
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_vram_manager_track(
    manager: *mut VramManagerOpaque,
    allocation_id: u64,
    bytes: u64,
    last_use_serial: u64,
    pinned: u32,
) -> i32 {
    let Some(manager) = (unsafe { manager.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    manager.manager.track(allocation_id, bytes, last_use_serial, pinned != 0)
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_vram_manager_touch(
    manager: *mut VramManagerOpaque,
    allocation_id: u64,
    last_use_serial: u64,
) -> i32 {
    let Some(manager) = (unsafe { manager.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    manager.manager.touch(allocation_id, last_use_serial)
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_vram_manager_set_pinned(
    manager: *mut VramManagerOpaque,
    allocation_id: u64,
    pinned: u32,
) -> i32 {
    let Some(manager) = (unsafe { manager.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    manager.manager.set_pinned(allocation_id, pinned != 0)
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_vram_manager_commit_eviction(
    manager: *mut VramManagerOpaque,
    allocation_id: u64,
    completed_submission_serial: u64,
) -> i32 {
    let Some(manager) = (unsafe { manager.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    manager
        .manager
        .commit_eviction(allocation_id, completed_submission_serial)
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_vram_manager_forget(
    manager: *mut VramManagerOpaque,
    allocation_id: u64,
) -> i32 {
    let Some(manager) = (unsafe { manager.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    manager.manager.forget(allocation_id)
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_vram_manager_plan_eviction(
    manager: *mut VramManagerOpaque,
    additional_bytes: u64,
    completed_submission_serial: u64,
    output_ids: *mut u64,
    output_capacity: usize,
    out_count: *mut usize,
    out_projected_after_bytes: *mut u64,
    out_flags: *mut u32,
) -> i32 {
    let Some(manager) = (unsafe { manager.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    write_plan(
        manager
            .manager
            .plan_eviction(additional_bytes, completed_submission_serial),
        output_ids,
        output_capacity,
        out_count,
        out_projected_after_bytes,
        out_flags,
    )
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_vram_manager_plan_trim(
    manager: *mut VramManagerOpaque,
    target_bytes: u64,
    completed_submission_serial: u64,
    output_ids: *mut u64,
    output_capacity: usize,
    out_count: *mut usize,
    out_projected_after_bytes: *mut u64,
    out_flags: *mut u32,
) -> i32 {
    let Some(manager) = (unsafe { manager.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    write_plan(
        manager
            .manager
            .plan_trim(target_bytes, completed_submission_serial),
        output_ids,
        output_capacity,
        out_count,
        out_projected_after_bytes,
        out_flags,
    )
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_vram_manager_get_stats(
    manager: *mut VramManagerOpaque,
    output: *mut VramManagerStatsFfi,
) -> i32 {
    let Some(manager) = (unsafe { manager.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    if output.is_null() {
        return STATUS_INVALID_ARGUMENT;
    }
    let stats = manager.manager.stats();
    unsafe {
        *output = VramManagerStatsFfi {
            budget_bytes: stats.budget_bytes,
            soft_limit_bytes: stats.soft_limit_bytes,
            used_bytes: stats.used_bytes,
            allocation_count: stats.allocation_count,
        };
    }
    STATUS_OK
}

pub fn abi_self_check() -> bool {
    let manager = VramManager::new_default();
    let stats = manager.stats();
    stats.budget_bytes == DEFAULT_VRAM_BUDGET_BYTES
        && stats.soft_limit_bytes
            == DEFAULT_VRAM_BUDGET_BYTES * u64::from(DEFAULT_SOFT_LIMIT_PERCENT) / 100
        && stats.used_bytes == 0
        && stats.allocation_count == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_configuration_uses_a_hard_1_3_gib_cap_and_80_percent_soft_limit() {
        let manager = VramManager::new_default();
        let stats = manager.stats();
        assert_eq!(stats.budget_bytes, DEFAULT_VRAM_BUDGET_BYTES);
        assert_eq!(
            stats.soft_limit_bytes,
            DEFAULT_VRAM_BUDGET_BYTES * 80 / 100
        );
    }

    #[test]
    fn allocation_ids_are_monotonic_skip_live_ids_and_stop_before_wraparound() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(1, 1, 0, false), STATUS_OK);
        assert_eq!(manager.allocate_id(), 2);

        {
            let mut state = manager.lock();
            state.next_allocation_id = u64::MAX;
        }
        assert_eq!(manager.allocate_id(), u64::MAX);
        assert_eq!(manager.allocate_id(), 0);
        assert_eq!(manager.allocate_id(), 0);
    }

    #[test]
    fn explicitly_tracked_ids_are_never_reissued_after_forget() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(100, 1, 0, false), STATUS_OK);
        assert_eq!(manager.forget(100), STATUS_OK);
        assert_eq!(manager.allocate_id(), 101);

        let exhausted = VramManager::new(100, 80).unwrap();
        assert_eq!(exhausted.track(u64::MAX, 1, 0, false), STATUS_OK);
        assert_eq!(exhausted.forget(u64::MAX), STATUS_OK);
        assert_eq!(exhausted.allocate_id(), 0);
        assert_eq!(exhausted.allocate_id(), 0);
    }

    #[test]
    fn concurrent_allocation_ids_are_unique_and_nonzero() {
        use std::collections::BTreeSet;
        use std::sync::Arc;
        use std::thread;

        let manager = Arc::new(VramManager::new(100, 80).unwrap());
        let mut workers = Vec::new();
        for _ in 0..8 {
            let manager = Arc::clone(&manager);
            workers.push(thread::spawn(move || {
                (0..512).map(|_| manager.allocate_id()).collect::<Vec<_>>()
            }));
        }

        let ids = workers.into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        let unique = ids.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(ids.len(), 4096);
        assert_eq!(unique.len(), ids.len());
        assert!(!unique.contains(&0));
        assert_eq!(unique.first(), Some(&1));
        assert_eq!(unique.last(), Some(&4096));
    }

    #[test]
    fn dynamic_budget_shrink_never_revokes_live_allocations() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(1, 60, 0, false), STATUS_OK);
        assert_eq!(manager.set_budget_bytes(20), 60);
        let stats = manager.stats();
        assert_eq!(stats.budget_bytes, 60);
        assert_eq!(stats.used_bytes, 60);
        assert_eq!(stats.soft_limit_bytes, 48);
        assert_eq!(manager.track(2, 1, 0, false), STATUS_HARD_CAP_EXCEEDED);
        assert_eq!(manager.forget(1), STATUS_OK);
        assert_eq!(manager.set_budget_bytes(20), 20);
        assert_eq!(manager.track(2, 20, 0, false), STATUS_OK);
    }

    #[test]
    fn hard_cap_rejects_overflow_without_changing_accounting() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(1, 75, 0, false), STATUS_OK);
        assert_eq!(manager.track(2, 26, 0, false), STATUS_HARD_CAP_EXCEEDED);
        assert_eq!(manager.stats().used_bytes, 75);
    }

    #[test]
    fn lru_plan_excludes_pinned_and_in_flight_allocations() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(10, 30, 0, false), STATUS_OK);
        assert_eq!(manager.track(20, 30, 0, true), STATUS_OK);
        assert_eq!(manager.track(30, 20, 3, false), STATUS_OK);
        manager.touch(30, 3);
        let plan = manager.plan_eviction(10, 1);
        assert_eq!(plan.allocation_ids, vec![10]);
        assert_eq!(plan.projected_after_bytes, 60);
        assert!(plan.reaches_soft_limit);
        assert!(!plan.hard_limit_blocked);
    }

    #[test]
    fn eviction_plan_is_transactional_until_resource_destruction_is_confirmed() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(1, 40, 0, false), STATUS_OK);
        assert_eq!(manager.track(2, 35, 0, false), STATUS_OK);
        let plan = manager.plan_eviction(10, 0);
        assert_eq!(plan.allocation_ids, vec![1]);
        assert_eq!(manager.stats().used_bytes, 75);
        assert_eq!(manager.commit_eviction(1, 0), STATUS_OK);
        assert_eq!(manager.stats().used_bytes, 35);
    }

    #[test]
    fn stale_eviction_plan_cannot_remove_a_newly_pinned_or_in_flight_resource() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(1, 40, 0, false), STATUS_OK);
        let plan = manager.plan_eviction(50, 0);
        assert_eq!(plan.allocation_ids, vec![1]);
        assert_eq!(manager.set_pinned(1, true), STATUS_OK);
        assert_eq!(manager.commit_eviction(1, 100), STATUS_UNSAFE_EVICTION);
        assert_eq!(manager.set_pinned(1, false), STATUS_OK);
        assert_eq!(manager.touch(1, 101), STATUS_OK);
        assert_eq!(manager.commit_eviction(1, 100), STATUS_UNSAFE_EVICTION);
        assert_eq!(manager.stats().used_bytes, 40);
    }

    #[test]
    fn hard_pressure_plan_reclaims_to_soft_watermark_when_safe_evictions_allow() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(1, 10, 0, false), STATUS_OK);
        assert_eq!(manager.track(2, 10, 0, false), STATUS_OK);
        assert_eq!(manager.track(3, 10, 0, false), STATUS_OK);
        assert_eq!(manager.track(4, 10, 0, false), STATUS_OK);

        // A 70-byte admission would take usage to 110. The planner should
        // reclaim three oldest 10-byte blocks and return to the 80-byte soft
        // watermark, rather than stopping at the 100-byte hard cap.
        let plan = manager.plan_eviction(70, 0);
        assert_eq!(plan.allocation_ids, vec![1, 2, 3]);
        assert_eq!(plan.projected_after_bytes, 80);
        assert!(plan.reaches_soft_limit);
        assert!(!plan.hard_limit_blocked);
    }

    #[test]
    fn hard_pressure_plan_reports_when_safe_evictions_are_insufficient() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(1, 20, 0, false), STATUS_OK);
        assert_eq!(manager.track(2, 60, 0, true), STATUS_OK);
        let plan = manager.plan_eviction(50, 0);
        assert_eq!(plan.allocation_ids, vec![1]);
        assert_eq!(plan.projected_after_bytes, 110);
        assert!(plan.hard_limit_blocked);
    }

    #[test]
    fn trim_uses_lru_order_and_respects_active_leases() {
        let manager = VramManager::new(100, 80).unwrap();
        assert_eq!(manager.track(1, 20, 0, false), STATUS_OK);
        assert_eq!(manager.track(2, 20, 0, false), STATUS_OK);
        assert_eq!(manager.track(3, 20, 0, true), STATUS_OK);
        let plan = manager.plan_trim(30, 0);
        assert_eq!(plan.allocation_ids, vec![1, 2]);
        assert_eq!(plan.projected_after_bytes, 20);
    }

    #[test]
    fn ffi_api_creates_tracks_plans_and_destroys_manager() {
        unsafe {
            let manager = peanuts_vram_manager_create(100, 80);
            assert!(!manager.is_null());
            let first_id = peanuts_vram_manager_allocate_id(manager);
            assert_eq!(first_id, 1);
            assert_eq!(peanuts_vram_manager_track(manager, first_id, 60, 0, 0), STATUS_OK);
            assert_eq!(peanuts_vram_manager_allocate_id(manager), 2);
            let mut ids = [0u64; 2];
            let mut count = 0usize;
            let mut projected = 0u64;
            let mut flags = 0u32;
            let result = peanuts_vram_manager_plan_eviction(
                manager, 30, 0, ids.as_mut_ptr(), ids.len(),
                &mut count, &mut projected, &mut flags,
            );
            assert_eq!(result, STATUS_EVICTION_REQUIRED);
            assert_eq!(count, 1);
            assert_eq!(ids[0], first_id);
            assert_eq!(projected, 30);
            assert_eq!(flags & 1, 1);
            peanuts_vram_manager_destroy(manager);
        }
    }
}
