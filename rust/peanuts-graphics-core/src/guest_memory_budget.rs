//! Device-aware guest-memory budgeting owned by the Rust runtime.
//!
//! Android supplies raw ActivityManager memory observations. This module owns
//! the policy: host reserve, low-memory refusal, low-RAM cap, page alignment,
//! minimum launch budget and the absolute 3.2 GiB page-aligned limit. The budget bounds sparse
//! guest backing commitment; it is not an eager allocation or RAM reservation.

pub const GUEST_MEMORY_PAGE_SIZE: u64 = 4096;
pub const MINIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = 64 * 1024 * 1024;
/// Default logical title budget and initial guest backing commitment ceiling (800 MiB).
pub const DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES: u64 = 800 * 1024 * 1024;
pub const MINIMUM_HOST_HEADROOM_BYTES: u64 = 768 * 1024 * 1024;
pub const MAXIMUM_HOST_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
/// 3.2 GiB in binary units, rounded down to a complete 4 KiB guest page.
pub const MAXIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 =
    (32 * 1024 * 1024 * 1024 / 10 / GUEST_MEMORY_PAGE_SIZE) * GUEST_MEMORY_PAGE_SIZE;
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
    let flags = (if sample.low_memory { MEMORY_PLAN_FLAG_LOW_MEMORY } else { 0 })
        | (if sample.low_ram_device { MEMORY_PLAN_FLAG_LOW_RAM_DEVICE } else { 0 });
    let reserve_divisor = if sample.low_ram_device { 3 } else { 4 };
    let effective_cap = if sample.low_ram_device {
        MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES
    } else {
        MAXIMUM_GUEST_MEMORY_BUDGET_BYTES
    };
    let proportional_reserve = if sample.low_ram_device {
        sample.total_memory_bytes / reserve_divisor
    } else {
        (sample.total_memory_bytes / reserve_divisor).min(MAXIMUM_HOST_RESERVE_BYTES)
    };
    let host_reserve = MINIMUM_HOST_HEADROOM_BYTES
        .max(sample.memory_threshold_bytes)
        .max(proportional_reserve);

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
        && MINIMUM_GUEST_MEMORY_BUDGET_BYTES == 64 * 1024 * 1024
        && DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES == 800 * 1024 * 1024
        && DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES <= MAXIMUM_GUEST_MEMORY_BUDGET_BYTES
        && DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES % GUEST_MEMORY_PAGE_SIZE == 0
        && MINIMUM_HOST_HEADROOM_BYTES == 768 * 1024 * 1024
        && MAXIMUM_HOST_RESERVE_BYTES == 1024 * 1024 * 1024
        && MAXIMUM_GUEST_MEMORY_BUDGET_BYTES == 3_435_970_560
        && MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES == 512 * 1024 * 1024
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
        assert_eq!(plan.host_reserve_bytes, MAXIMUM_HOST_RESERVE_BYTES);
        assert_eq!(plan.guest_memory_budget_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
    }

    #[test]
    fn nothing_phone_3a_8gb_sample_launches_with_one_gib_reserve() {
        // Real A059 export: 7,789,649,920 total, 1,916,796,928 (1828 MiB) available,
        // 226,492,416 (216 MiB) Android low-memory threshold.
        let plan = calculate_guest_memory_budget(sample(
            7_789_649_920,
            1_916_796_928,
            226_492_416,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, MAXIMUM_HOST_RESERVE_BYTES);
        assert_eq!(plan.guest_memory_budget_bytes, 804 * 1024 * 1024);
        assert_eq!(plan.guest_memory_budget_bytes % GUEST_MEMORY_PAGE_SIZE, 0);
    }

    #[test]
    fn budget_is_capped_at_three_point_two_gibibytes_and_page_aligned() {
        let plan = calculate_guest_memory_budget(sample(
            16 * 1024 * 1024 * 1024,
            15 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.guest_memory_budget_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(MAXIMUM_GUEST_MEMORY_BUDGET_BYTES, 3_435_970_560);
        assert_eq!(plan.guest_memory_budget_bytes % GUEST_MEMORY_PAGE_SIZE, 0);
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
