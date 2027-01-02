//! Device-aware guest-memory budgeting owned by the Rust runtime.
//!
//! Android supplies raw ActivityManager memory observations. This module owns
//! the policy: host reserve, low-memory refusal, low-RAM cap, page alignment,
//! minimum launch budget and the absolute 4 GiB limit. The budget bounds sparse
//! guest backing commitment; it is not an eager allocation or RAM reservation.

pub const GUEST_MEMORY_PAGE_SIZE: u64 = 4096;
/// Minimum aggregate budget: 64 MiB for native GPU backing plus enough CPU-side
/// capacity for the Application, Applet and System pools in 4 GiB mode.
pub const MINIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = 256 * 1024 * 1024;
pub const MINIMUM_HOST_HEADROOM_BYTES: u64 = 768 * 1024 * 1024;
pub const MAXIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES: u64 = 512 * 1024 * 1024;

/// Share the live host-backed guest budget between guest CPU pages and native
/// Adreno buffers. Both shares are page-aligned and sum to the original cap.
pub const GUEST_BACKING_BUDGET_SHARE_DENOMINATOR: u64 = 4;
pub const GUEST_CPU_BACKING_BUDGET_SHARE_NUMERATOR: u64 = 3;
pub const GUEST_GPU_BACKING_BUDGET_SHARE_NUMERATOR: u64 = 1;

/// Split a page-aligned aggregate guest backing budget into CPU-side guest
/// memory and native GPU backing. The GPU receives the exact remainder so
/// rounding can never make the combined cap exceed the aggregate plan.
pub fn split_guest_memory_backing_budget(aggregate_bytes: u64) -> (u64, u64) {
    let aligned = aggregate_bytes - (aggregate_bytes % GUEST_MEMORY_PAGE_SIZE);
    let gpu_share = aligned / GUEST_BACKING_BUDGET_SHARE_DENOMINATOR;
    let gpu_share = gpu_share - (gpu_share % GUEST_MEMORY_PAGE_SIZE);
    (aligned - gpu_share, gpu_share)
}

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
    let effective_cap = if sample.low_ram_device {
        MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES
    } else {
        MAXIMUM_GUEST_MEMORY_BUDGET_BYTES
    };
    // MemAvailable is already Linux's estimate of memory available without
    // swapping. Do not subtract another fraction of MemTotal: doing so double
    // counts host reserve and can disable launches while usable headroom exists.
    // Preserve the explicit runtime reserve and Android's memory threshold.
    let host_reserve = MINIMUM_HOST_HEADROOM_BYTES.max(sample.memory_threshold_bytes);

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
        && MINIMUM_GUEST_MEMORY_BUDGET_BYTES == 256 * 1024 * 1024
        && MINIMUM_HOST_HEADROOM_BYTES == 768 * 1024 * 1024
        && MAXIMUM_GUEST_MEMORY_BUDGET_BYTES == 4 * 1024 * 1024 * 1024
        && MAXIMUM_LOW_RAM_GUEST_MEMORY_BUDGET_BYTES == 512 * 1024 * 1024
        && GUEST_BACKING_BUDGET_SHARE_DENOMINATOR == 4
        && GUEST_CPU_BACKING_BUDGET_SHARE_NUMERATOR == 3
        && GUEST_GPU_BACKING_BUDGET_SHARE_NUMERATOR == 1
        && GUEST_CPU_BACKING_BUDGET_SHARE_NUMERATOR + GUEST_GPU_BACKING_BUDGET_SHARE_NUMERATOR
            == GUEST_BACKING_BUDGET_SHARE_DENOMINATOR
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
    fn backing_budget_split_is_page_aligned_and_never_exceeds_aggregate() {
        let (cpu, gpu) = split_guest_memory_backing_budget(4 * 1024 * 1024 * 1024);
        assert_eq!(cpu, 3 * 1024 * 1024 * 1024);
        assert_eq!(gpu, 1024 * 1024 * 1024);
        assert_eq!(cpu + gpu, 4 * 1024 * 1024 * 1024);

        let (cpu, gpu) = split_guest_memory_backing_budget(257 * GUEST_MEMORY_PAGE_SIZE + 7);
        assert_eq!(cpu % GUEST_MEMORY_PAGE_SIZE, 0);
        assert_eq!(gpu % GUEST_MEMORY_PAGE_SIZE, 0);
        assert_eq!(cpu + gpu, 257 * GUEST_MEMORY_PAGE_SIZE);
    }

    #[test]
    fn normal_device_budget_uses_runtime_availability_and_host_reserve() {
        let plan = calculate_guest_memory_budget(sample(
            8 * 1024 * 1024 * 1024,
            5 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, MINIMUM_HOST_HEADROOM_BYTES);
        assert_eq!(plan.guest_memory_budget_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
    }

    #[test]
    fn budget_is_capped_at_four_gibibytes_and_page_aligned() {
        let plan = calculate_guest_memory_budget(sample(
            16 * 1024 * 1024 * 1024,
            15 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.guest_memory_budget_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(plan.guest_memory_budget_bytes % GUEST_MEMORY_PAGE_SIZE, 0);
    }

    #[test]
    fn minimum_aggregate_budget_keeps_cpu_pools_and_gpu_share_viable() {
        let host_reserve = MINIMUM_HOST_HEADROOM_BYTES;
        let plan = calculate_guest_memory_budget(sample(
            8 * 1024 * 1024 * 1024,
            host_reserve + MINIMUM_GUEST_MEMORY_BUDGET_BYTES,
            0,
        ));
        assert_eq!(plan.status, GuestMemoryBudgetStatus::Ready.code());
        assert_eq!(plan.guest_memory_budget_bytes, MINIMUM_GUEST_MEMORY_BUDGET_BYTES);

        let (cpu, gpu) = split_guest_memory_backing_budget(plan.guest_memory_budget_bytes);
        assert_eq!(gpu, 64 * 1024 * 1024);
        let pools = crate::guest_memory_pools::GuestMemoryPoolPlan::calculate(
            cpu,
            crate::guest_memory_pools::APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        assert!(pools.application_gameplay_bytes
            >= crate::guest_memory_pools::MINIMUM_APPLICATION_GAMEPLAY_BYTES);

        let below_minimum = calculate_guest_memory_budget(sample(
            8 * 1024 * 1024 * 1024,
            host_reserve + MINIMUM_GUEST_MEMORY_BUDGET_BYTES - GUEST_MEMORY_PAGE_SIZE,
            0,
        ));
        assert_eq!(
            below_minimum.status,
            GuestMemoryBudgetStatus::InsufficientAvailableMemory.code(),
        );
    }

    #[test]
    fn phone_3a_headroom_is_not_reduced_by_a_second_total_memory_reserve() {
        let mib = 1024 * 1024;
        let plan = calculate_guest_memory_budget(sample(7428 * mib, 1924 * mib, 0));
        assert_eq!(plan.status, GuestMemoryBudgetStatus::Ready.code());
        assert_eq!(plan.host_reserve_bytes, MINIMUM_HOST_HEADROOM_BYTES);
        assert_eq!(plan.guest_memory_budget_bytes, 1156 * mib);
        let (cpu, gpu) = split_guest_memory_backing_budget(plan.guest_memory_budget_bytes);
        assert_eq!(cpu, 867 * mib);
        assert_eq!(gpu, 289 * mib);
    }

    #[test]
    fn android_memory_threshold_can_raise_the_default_host_reserve() {
        let threshold = 1024 * 1024 * 1024;
        let plan = calculate_guest_memory_budget(sample(
            8 * 1024 * 1024 * 1024,
            6 * 1024 * 1024 * 1024,
            threshold,
        ));
        assert_eq!(plan.status, GuestMemoryBudgetStatus::Ready.code());
        assert_eq!(plan.host_reserve_bytes, threshold);
        assert_eq!(plan.guest_memory_budget_bytes, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
    }

    #[test]
    fn low_ram_device_uses_lower_budget_cap() {
        let mut input = sample(
            4 * 1024 * 1024 * 1024,
            3 * 1024 * 1024 * 1024,
            256 * 1024 * 1024,
        );
        input.low_ram_device = true;
        let plan = calculate_guest_memory_budget(input);
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, MINIMUM_HOST_HEADROOM_BYTES);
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
