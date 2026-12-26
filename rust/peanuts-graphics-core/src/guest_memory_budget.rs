//! Device-aware guest-memory budgeting delegated to the three-pool policy.
//!
//! The Switch guest keeps its 4 GiB physical DRAM model. This module calculates
//! how much of that guest memory may be backed by host pages at the current
//! Android memory pressure. Applet and System reserves are subtracted before
//! the Application budget is computed; the low-RAM flag increases host
//! headroom instead of imposing an unrelated 512 MiB guest cap.

use crate::memory_pools::{
    calculate_memory_pool_plan, MemoryPoolPlanStatus, MemoryPoolSample,
    MEMORY_POOL_PAGE_SIZE, MINIMUM_ANDROID_HOST_RESERVE_BYTES,
    MINIMUM_APPLICATION_POOL_BYTES, POOL_PLAN_FLAG_LOW_MEMORY,
    POOL_PLAN_FLAG_LOW_RAM_DEVICE, SWITCH_GUEST_DRAM_LIMIT_BYTES,
};

pub const GUEST_MEMORY_PAGE_SIZE: u64 = MEMORY_POOL_PAGE_SIZE;
pub const MINIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = MINIMUM_APPLICATION_POOL_BYTES;
pub const MINIMUM_HOST_HEADROOM_BYTES: u64 = MINIMUM_ANDROID_HOST_RESERVE_BYTES;
pub const MAXIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = SWITCH_GUEST_DRAM_LIMIT_BYTES;

pub const MEMORY_PLAN_FLAG_LOW_MEMORY: u32 = POOL_PLAN_FLAG_LOW_MEMORY;
pub const MEMORY_PLAN_FLAG_LOW_RAM_DEVICE: u32 = POOL_PLAN_FLAG_LOW_RAM_DEVICE;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuestMemoryBudgetSample {
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub memory_threshold_bytes: u64,
    pub low_memory: bool,
    pub low_ram_device: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestMemoryBudgetStatus {
    Ready,
    InvalidSample,
    AndroidLowMemory,
    InsufficientAvailableMemory,
}

impl GuestMemoryBudgetStatus {
    pub const fn code(self) -> i32 {
        match self {
            Self::Ready => 0,
            Self::InvalidSample => -1,
            Self::AndroidLowMemory | Self::InsufficientAvailableMemory => -13,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuestMemoryBudgetPlan {
    pub status: i32,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub host_reserve_bytes: u64,
    /// Application-pool host backing ceiling, not a change to Switch guest DRAM.
    pub guest_memory_budget_bytes: u64,
    pub effective_cap_bytes: u64,
    pub absolute_cap_bytes: u64,
    pub flags: u32,
}

pub fn calculate_guest_memory_budget(sample: GuestMemoryBudgetSample) -> GuestMemoryBudgetPlan {
    let pool_plan = calculate_memory_pool_plan(
        MemoryPoolSample {
            total_memory_bytes: sample.total_memory_bytes,
            available_memory_bytes: sample.available_memory_bytes,
            memory_threshold_bytes: sample.memory_threshold_bytes,
            low_memory: sample.low_memory,
            low_ram_device: sample.low_ram_device,
        },
        true,
    );

    let status = match pool_plan.status {
        0 => GuestMemoryBudgetStatus::Ready,
        -1 => GuestMemoryBudgetStatus::InvalidSample,
        _ if sample.low_memory => GuestMemoryBudgetStatus::AndroidLowMemory,
        _ => GuestMemoryBudgetStatus::InsufficientAvailableMemory,
    };

    GuestMemoryBudgetPlan {
        status: status.code(),
        total_memory_bytes: pool_plan.total_memory_bytes,
        available_memory_bytes: pool_plan.available_memory_bytes,
        host_reserve_bytes: pool_plan.host_reserve_bytes,
        guest_memory_budget_bytes: pool_plan.application_pool_limit_bytes,
        effective_cap_bytes: pool_plan.guest_dram_limit_bytes,
        absolute_cap_bytes: SWITCH_GUEST_DRAM_LIMIT_BYTES,
        flags: pool_plan.flags,
    }
}

pub fn abi_self_check() -> bool {
    GUEST_MEMORY_PAGE_SIZE == 0x1000
        && MINIMUM_GUEST_MEMORY_BUDGET_BYTES == 64 * 1024 * 1024
        && MINIMUM_HOST_HEADROOM_BYTES == 768 * 1024 * 1024
        && MAXIMUM_GUEST_MEMORY_BUDGET_BYTES == 4 * 1024 * 1024 * 1024
        && MAXIMUM_GUEST_MEMORY_BUDGET_BYTES % GUEST_MEMORY_PAGE_SIZE == 0
        && crate::memory_pools::abi_self_check()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(total: u64, available: u64, threshold: u64) -> GuestMemoryBudgetSample {
        GuestMemoryBudgetSample {
            total_memory_bytes: total,
            available_memory_bytes: available,
            memory_threshold_bytes: threshold,
            low_memory: false,
            low_ram_device: false,
        }
    }

    #[test]
    fn normal_device_budget_reserves_host_applet_and_system_pools() {
        let plan = calculate_guest_memory_budget(sample(
            8 * 1024 * 1024 * 1024,
            5 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, 2 * 1024 * 1024 * 1024);
        assert_eq!(
            plan.guest_memory_budget_bytes,
            5 * 1024 * 1024 * 1024
                - 2 * 1024 * 1024 * 1024
                - 64 * 1024 * 1024
        );
    }

    #[test]
    fn guest_memory_model_stays_four_gib_while_host_backing_scales_dynamically() {
        let plan = calculate_guest_memory_budget(sample(
            16 * 1024 * 1024 * 1024,
            15 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.guest_memory_budget_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(plan.effective_cap_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(plan.absolute_cap_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(plan.guest_memory_budget_bytes % GUEST_MEMORY_PAGE_SIZE, 0);
    }

    #[test]
    fn low_ram_signal_increases_host_reserve_without_a_fixed_512_mib_guest_cap() {
        let mut input = sample(
            4 * 1024 * 1024 * 1024,
            3 * 1024 * 1024 * 1024,
            256 * 1024 * 1024,
        );
        input.low_ram_device = true;
        let plan = calculate_guest_memory_budget(input);
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, 4 * 1024 * 1024 * 1024 / 3);
        assert!(plan.guest_memory_budget_bytes > 512 * 1024 * 1024);
        assert_eq!(plan.effective_cap_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(plan.flags & MEMORY_PLAN_FLAG_LOW_RAM_DEVICE, MEMORY_PLAN_FLAG_LOW_RAM_DEVICE);
    }

    #[test]
    fn android_low_memory_signal_refuses_new_title_allocation() {
        let mut input = sample(
            8 * 1024 * 1024 * 1024,
            6 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
        );
        input.low_memory = true;
        let plan = calculate_guest_memory_budget(input);
        assert_eq!(plan.status, GuestMemoryBudgetStatus::AndroidLowMemory.code());
        assert_eq!(plan.guest_memory_budget_bytes, 0);
        assert_eq!(plan.flags & MEMORY_PLAN_FLAG_LOW_MEMORY, MEMORY_PLAN_FLAG_LOW_MEMORY);
    }

    #[test]
    fn insufficient_available_memory_never_underflows_or_returns_a_tiny_budget() {
        let plan = calculate_guest_memory_budget(sample(
            8 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
            256 * 1024 * 1024,
        ));
        assert_eq!(plan.status, GuestMemoryBudgetStatus::InsufficientAvailableMemory.code());
        assert_eq!(plan.guest_memory_budget_bytes, 0);
    }

    #[test]
    fn invalid_and_inconsistent_os_samples_fail_closed() {
        for input in [
            sample(0, 0, 0),
            sample(8 * 1024 * 1024 * 1024, 9 * 1024 * 1024 * 1024, 0),
            sample(8 * 1024 * 1024 * 1024, 4 * 1024 * 1024 * 1024, 9 * 1024 * 1024 * 1024),
        ] {
            let plan = calculate_guest_memory_budget(input);
            assert_eq!(plan.status, GuestMemoryBudgetStatus::InvalidSample.code());
            assert_eq!(plan.guest_memory_budget_bytes, 0);
        }
    }

    #[test]
    fn u64_limit_samples_do_not_overflow_reserve_or_budget_arithmetic() {
        let plan = calculate_guest_memory_budget(sample(u64::MAX, u64::MAX, 0));
        assert_eq!(plan.status, GuestMemoryBudgetStatus::Ready.code());
        assert_eq!(plan.guest_memory_budget_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(plan.guest_memory_budget_bytes % GUEST_MEMORY_PAGE_SIZE, 0);
    }

    #[test]
    fn abi_constants_are_stable() {
        assert!(abi_self_check());
    }
}
