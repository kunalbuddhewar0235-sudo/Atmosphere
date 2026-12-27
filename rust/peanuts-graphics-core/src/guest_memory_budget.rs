//! Device-aware guest-memory budgeting owned by the Rust runtime.
//!
//! Android supplies raw ActivityManager memory observations. This module owns
//! the policy: host reserve, low-memory refusal, low-RAM cap, page alignment,
//! minimum launch budget and the absolute 4 GiB limit. The budget bounds sparse
//! guest backing commitment; it is not an eager allocation or RAM reservation.

pub const GUEST_MEMORY_PAGE_SIZE: u64 = 4096;
pub const MINIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = 160 * 1024 * 1024;
pub const MINIMUM_HOST_HEADROOM_BYTES: u64 = 768 * 1024 * 1024;
pub const MAXIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES: u64 = 512 * 1024 * 1024;

pub const MEMORY_PLAN_FLAG_LOW_MEMORY: u32 = 1 << 0;
pub const MEMORY_PLAN_FLAG_LOW_RAM_DEVICE: u32 = 1 << 1;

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
    pub guest_memory_budget_bytes: u64,
    pub effective_cap_bytes: u64,
    pub absolute_cap_bytes: u64,
    pub flags: u32,
}

pub fn calculate_guest_memory_budget(sample: GuestMemoryBudgetSample) -> GuestMemoryBudgetPlan {
    calculate_guest_memory_budget_for_mode(sample, crate::guest_memory_pools::GuestMemoryMode::Auto, None)
}

/// Calculate the Android-constrained resident budget for an explicit guest
/// memory mode. Guest physical-memory metadata is not inferred from Android RAM.
pub fn calculate_guest_memory_budget_for_mode(
    sample: GuestMemoryBudgetSample,
    requested_mode: crate::guest_memory_pools::GuestMemoryMode,
    guest_physical_memory_bytes: Option<u64>,
) -> GuestMemoryBudgetPlan {
    let resolved_mode = crate::guest_memory_pools::resolve_guest_memory_mode(
        requested_mode,
        guest_physical_memory_bytes,
    );
    let flags = (if sample.low_memory { MEMORY_PLAN_FLAG_LOW_MEMORY } else { 0 })
        | (if sample.low_ram_device { MEMORY_PLAN_FLAG_LOW_RAM_DEVICE } else { 0 });
    let reserve_divisor = if sample.low_ram_device { 3 } else { 4 };
    let guest_mode_cap = resolved_mode.physical_limit_bytes();
    let effective_cap = if sample.low_ram_device {
        guest_mode_cap.min(MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES)
    } else {
        guest_mode_cap
    };
    let host_reserve = MINIMUM_HOST_HEADROOM_BYTES
        .max(sample.memory_threshold_bytes)
        .max(sample.total_memory_bytes / reserve_divisor);

    let mut plan = GuestMemoryBudgetPlan {
        status: GuestMemoryBudgetStatus::InvalidSample.code(),
        total_memory_bytes: sample.total_memory_bytes,
        available_memory_bytes: sample.available_memory_bytes,
        host_reserve_bytes: host_reserve,
        guest_memory_budget_bytes: 0,
        effective_cap_bytes: effective_cap,
        absolute_cap_bytes: MAXIMUM_GUEST_MEMORY_BUDGET_BYTES,
        flags,
    };

    // Reject inconsistent readings instead of allowing an invalid OS sample to
    // create an unbounded or underflowed budget.
    if sample.total_memory_bytes == 0
        || sample.available_memory_bytes > sample.total_memory_bytes
        || sample.memory_threshold_bytes > sample.total_memory_bytes
    {
        return plan;
    }

    if sample.low_memory {
        plan.status = GuestMemoryBudgetStatus::AndroidLowMemory.code();
        return plan;
    }

    let remaining = sample.available_memory_bytes.saturating_sub(host_reserve);
    let bounded = remaining.min(effective_cap);
    let page_aligned = bounded - (bounded % GUEST_MEMORY_PAGE_SIZE);
    if page_aligned < MINIMUM_GUEST_MEMORY_BUDGET_BYTES {
        plan.status = GuestMemoryBudgetStatus::InsufficientAvailableMemory.code();
        return plan;
    }

    plan.status = GuestMemoryBudgetStatus::Ready.code();
    plan.guest_memory_budget_bytes = page_aligned;
    plan
}

pub fn abi_self_check() -> bool {
    GUEST_MEMORY_PAGE_SIZE == 0x1000
        && MINIMUM_GUEST_MEMORY_BUDGET_BYTES == 160 * 1024 * 1024
        && MINIMUM_HOST_HEADROOM_BYTES == 768 * 1024 * 1024
        && MAXIMUM_GUEST_MEMORY_BUDGET_BYTES == 8 * 1024 * 1024 * 1024
        && MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES == 512 * 1024 * 1024
        && crate::guest_memory_pools::resolve_guest_memory_mode(
            crate::guest_memory_pools::GuestMemoryMode::Auto, None,
        ).physical_limit_bytes() == 4 * 1024 * 1024 * 1024
        && MAXIMUM_GUEST_MEMORY_BUDGET_BYTES % GUEST_MEMORY_PAGE_SIZE == 0
        && MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES % GUEST_MEMORY_PAGE_SIZE == 0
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
    fn normal_device_budget_uses_runtime_availability_and_host_reserve() {
        let plan = calculate_guest_memory_budget(sample(
            8 * 1024 * 1024 * 1024,
            5 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, 2 * 1024 * 1024 * 1024);
        assert_eq!(plan.guest_memory_budget_bytes, 3 * 1024 * 1024 * 1024);
    }

    #[test]
    fn budget_is_capped_at_four_gibibytes_and_page_aligned() {
        let plan = calculate_guest_memory_budget(sample(
            16 * 1024 * 1024 * 1024,
            15 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.guest_memory_budget_bytes, 4 * 1024 * 1024 * 1024);
        assert_eq!(plan.guest_memory_budget_bytes % GUEST_MEMORY_PAGE_SIZE, 0);
    }

    #[test]
    fn explicit_eight_gib_guest_mode_removes_the_global_four_gib_cap() {
        let plan = calculate_guest_memory_budget_for_mode(
            sample(
                16 * 1024 * 1024 * 1024,
                15 * 1024 * 1024 * 1024,
                512 * 1024 * 1024,
            ),
            crate::guest_memory_pools::GuestMemoryMode::EightGb,
            Some(8 * 1024 * 1024 * 1024),
        );
        assert_eq!(plan.status, GuestMemoryBudgetStatus::Ready.code());
        assert_eq!(plan.effective_cap_bytes, 8 * 1024 * 1024 * 1024);
        assert_eq!(plan.guest_memory_budget_bytes, 8 * 1024 * 1024 * 1024);
    }

    #[test]
    fn low_ram_device_uses_larger_reserve_and_lower_budget_cap() {
        let mut input = sample(
            4 * 1024 * 1024 * 1024,
            3 * 1024 * 1024 * 1024,
            256 * 1024 * 1024,
        );
        input.low_ram_device = true;
        let plan = calculate_guest_memory_budget(input);
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, 4 * 1024 * 1024 * 1024 / 3);
        assert_eq!(plan.guest_memory_budget_bytes, MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES);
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
    fn guest_memory_budget_requires_enough_room_for_all_three_pool_minimums() {
        let total = 2 * 1024 * 1024 * 1024;
        let host_reserve = MINIMUM_HOST_HEADROOM_BYTES;
        let too_small = calculate_guest_memory_budget(sample(
            total,
            host_reserve + MINIMUM_GUEST_MEMORY_BUDGET_BYTES - GUEST_MEMORY_PAGE_SIZE,
            0,
        ));
        assert_eq!(too_small.status, GuestMemoryBudgetStatus::InsufficientAvailableMemory.code());
        assert_eq!(too_small.guest_memory_budget_bytes, 0);

        let viable = calculate_guest_memory_budget(sample(
            total,
            host_reserve + MINIMUM_GUEST_MEMORY_BUDGET_BYTES,
            0,
        ));
        assert_eq!(viable.status, GuestMemoryBudgetStatus::Ready.code());
        assert!(viable.guest_memory_budget_bytes >= MINIMUM_GUEST_MEMORY_BUDGET_BYTES);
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
        assert_eq!(plan.guest_memory_budget_bytes, 4 * 1024 * 1024 * 1024);
        assert_eq!(plan.guest_memory_budget_bytes % GUEST_MEMORY_PAGE_SIZE, 0);
    }

    #[test]
    fn abi_constants_are_stable() {
        assert!(abi_self_check());
    }
}
