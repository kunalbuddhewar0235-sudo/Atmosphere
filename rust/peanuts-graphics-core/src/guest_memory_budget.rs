//! Switch 1 / Android guest-memory budgeting.
//!
//! Atmosphere-NX's standard Switch 1 memory arrangement is 4 GiB DRAM with a
//! 3,285 MiB application pool. The title's mapped-memory ceiling models that
//! application pool; actual host pages backing it are separately bounded by
//! fresh Android ActivityManager observations. No guest pages are eagerly
//! allocated from either logical budget.

pub const GUEST_MEMORY_PAGE_SIZE: u64 = 4096;

/// Switch 1 standard physical DRAM configuration (Atmosphere MainMemorySize).
pub const SWITCH_STANDARD_DRAM_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Standard 4 GiB Switch memory arrangement application pool (exact upstream value).
pub const SWITCH_STANDARD_APPLICATION_POOL_BYTES: u64 = 3285 * 1024 * 1024;
/// Standard 4 GiB Switch memory arrangement applet pool before Atmosphere adjustments.
pub const SWITCH_STANDARD_APPLET_POOL_BASE_BYTES: u64 = 507 * 1024 * 1024;
/// Atmosphere 23.0.0+ adjustment for the applet pool / extra system memory.
pub const ATMOSPHERE_23_EXTRA_SYSTEM_MEMORY_BYTES: u64 = 40 * 1024 * 1024;
/// Atmosphere trace-buffer size when built with MESOSPHERE_BUILD_FOR_TRACING.
pub const SWITCH_KTRACE_BUFFER_BYTES: u64 = 16 * 1024 * 1024;
/// 23.0.0+ standard applet pool when KTrace is not enabled.
pub const SWITCH_STANDARD_APPLET_POOL_BYTES_NO_TRACE: u64 =
    SWITCH_STANDARD_APPLET_POOL_BASE_BYTES - ATMOSPHERE_23_EXTRA_SYSTEM_MEMORY_BYTES;
/// 23.0.0+ standard applet pool when KTrace is enabled.
pub const SWITCH_STANDARD_APPLET_POOL_BYTES_WITH_TRACE: u64 =
    SWITCH_STANDARD_APPLET_POOL_BYTES_NO_TRACE - SWITCH_KTRACE_BUFFER_BYTES;

/// Residual DRAM envelope after the standard ApplicationPool and the
/// Atmosphere 23+ AppletPool. This is a conservative System+reserved budget
/// envelope for Peanut's three-pool accounting, NOT the exact kernel SystemPool:
/// firmware carveouts, management regions and early reservations are contained
/// within this remainder and must not be exposed as title memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwitchMemoryPoolLayout {
    pub application_pool_bytes: u64,
    pub applet_pool_bytes: u64,
    pub system_and_reserved_pool_bytes: u64,
}

pub const fn switch_standard_memory_pool_layout(ktrace_enabled: bool) -> SwitchMemoryPoolLayout {
    let applet_pool_bytes = switch_standard_applet_pool_bytes(ktrace_enabled);
    SwitchMemoryPoolLayout {
        application_pool_bytes: SWITCH_STANDARD_APPLICATION_POOL_BYTES,
        applet_pool_bytes,
        system_and_reserved_pool_bytes: SWITCH_STANDARD_DRAM_BYTES
            - SWITCH_STANDARD_APPLICATION_POOL_BYTES
            - applet_pool_bytes,
    }
}

/// Upstream defines MainMemorySizeMax as 8 GiB for memory-layout sizing, but the
/// standard Switch 1 runtime configuration exposed to titles is 4 GiB DRAM.
pub const MAXIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = SWITCH_STANDARD_DRAM_BYTES;
/// A Switch title's normal physical allocation pool in the standard 4 GiB arrangement.
pub const MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES: u64 =
    SWITCH_STANDARD_APPLICATION_POOL_BYTES;
/// Default logical title budget. This is a Peanut policy default, not a
/// Switch hardware pool size; titles may explicitly grow up to the 3,285 MiB
/// standard ApplicationPool ceiling when Android backing is available.
pub const DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES: u64 = 1024 * 1024 * 1024;

/// Atmosphere's early DRAM reservation and carveout layout parameters.
pub const SWITCH_EARLY_DRAM_RESERVED_BYTES: u64 = 0x60000;
pub const SWITCH_DRAM_CARVEOUT_ALIGNMENT_BYTES: u64 = 0x20000;
pub const SWITCH_DRAM_CARVEOUT_SIZE_MAX_BYTES: u64 =
    512 * 1024 * 1024 - SWITCH_DRAM_CARVEOUT_ALIGNMENT_BYTES;
/// Atmosphere asserts the >=16.0.0 non-secure system-pool minimum is at least
/// this value; it is a lower bound, not the exact calculated pool size.
pub const SWITCH_NONSECURE_SYSTEM_POOL_FW16_MINIMUM_BYTES: u64 = 0x2C04000;
/// Before 16.0.0 the source asserts a minimum of at least 0x2A00000.
pub const SWITCH_NONSECURE_SYSTEM_POOL_PRE16_MINIMUM_BYTES: u64 = 0x2A00000;

/// Atmosphere KPageHeap's allocator block sizes, from 4 KiB through 1 GiB.
pub const SWITCH_PAGE_HEAP_BLOCK_SIZES_BYTES: [u64; 7] = [
    1 << 12, 1 << 16, 1 << 21, 1 << 22, 1 << 25, 1 << 29, 1 << 30,
];

/// Exact standard applet-pool size for Atmosphere 23.0.0+ at the selected
/// tracing build setting. Applet/system pools are not extra title ApplicationPool RAM.
pub const fn switch_standard_applet_pool_bytes(ktrace_enabled: bool) -> u64 {
    if ktrace_enabled {
        SWITCH_STANDARD_APPLET_POOL_BYTES_WITH_TRACE
    } else {
        SWITCH_STANDARD_APPLET_POOL_BYTES_NO_TRACE
    }
}

/// Minimum accepted resident backing budget for starting a title.
pub const MINIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = 64 * 1024 * 1024;
/// Minimum Android host headroom; this is an Android safety policy, not a Switch constant.
pub const MINIMUM_HOST_HEADROOM_BYTES: u64 = 768 * 1024 * 1024;
/// Maximum normal-device proportional host reserve; Android policy, not a Switch constant.
pub const MAXIMUM_HOST_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;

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
    /// Maximum resident host backing to permit at this sample.
    pub guest_memory_budget_bytes: u64,
    /// Current title cap: the exact Switch ApplicationPool.
    pub effective_cap_bytes: u64,
    /// Exact standard Switch application-pool limit, not total DRAM.
    pub absolute_cap_bytes: u64,
    pub flags: u32,
}

pub fn calculate_guest_memory_budget(sample: GuestMemoryBudgetSample) -> GuestMemoryBudgetPlan {
    let flags = (if sample.low_memory { MEMORY_PLAN_FLAG_LOW_MEMORY } else { 0 })
        | (if sample.low_ram_device { MEMORY_PLAN_FLAG_LOW_RAM_DEVICE } else { 0 });

    // Low-RAM Android devices retain a larger fraction of RAM for the OS.
    // This changes only host headroom; the Switch application-pool ceiling stays exact.
    let reserve_divisor = if sample.low_ram_device { 3 } else { 4 };
    let proportional_reserve = if sample.low_ram_device {
        sample.total_memory_bytes / reserve_divisor
    } else {
        (sample.total_memory_bytes / reserve_divisor).min(MAXIMUM_HOST_RESERVE_BYTES)
    };
    let host_reserve = MINIMUM_HOST_HEADROOM_BYTES
        .max(sample.memory_threshold_bytes)
        .max(proportional_reserve);
    let title_cap = MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES;

    let mut plan = GuestMemoryBudgetPlan {
        status: GuestMemoryBudgetStatus::InvalidSample.code(),
        total_memory_bytes: sample.total_memory_bytes,
        available_memory_bytes: sample.available_memory_bytes,
        host_reserve_bytes: host_reserve,
        guest_memory_budget_bytes: 0,
        effective_cap_bytes: title_cap,
        absolute_cap_bytes: title_cap,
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
    let bounded = remaining.min(title_cap);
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
        && SWITCH_STANDARD_DRAM_BYTES == 4 * 1024 * 1024 * 1024
        && MAXIMUM_GUEST_MEMORY_BUDGET_BYTES == SWITCH_STANDARD_DRAM_BYTES
        && SWITCH_STANDARD_APPLICATION_POOL_BYTES == 3285 * 1024 * 1024
        && MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES == SWITCH_STANDARD_APPLICATION_POOL_BYTES
        && DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES == 1024 * 1024 * 1024
        && DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES <= MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES
        && SWITCH_STANDARD_APPLET_POOL_BASE_BYTES == 507 * 1024 * 1024
        && ATMOSPHERE_23_EXTRA_SYSTEM_MEMORY_BYTES == 40 * 1024 * 1024
        && SWITCH_KTRACE_BUFFER_BYTES == 16 * 1024 * 1024
        && SWITCH_STANDARD_APPLET_POOL_BYTES_NO_TRACE == 467 * 1024 * 1024
        && SWITCH_STANDARD_APPLET_POOL_BYTES_WITH_TRACE == 451 * 1024 * 1024
        && SWITCH_EARLY_DRAM_RESERVED_BYTES == 0x60000
        && SWITCH_DRAM_CARVEOUT_ALIGNMENT_BYTES == 0x20000
        && SWITCH_DRAM_CARVEOUT_SIZE_MAX_BYTES == 512 * 1024 * 1024 - 0x20000
        && SWITCH_NONSECURE_SYSTEM_POOL_FW16_MINIMUM_BYTES == 0x2C04000
        && SWITCH_NONSECURE_SYSTEM_POOL_PRE16_MINIMUM_BYTES == 0x2A00000
        && SWITCH_PAGE_HEAP_BLOCK_SIZES_BYTES
            == [4096, 64 * 1024, 2 * 1024 * 1024, 4 * 1024 * 1024,
                32 * 1024 * 1024, 512 * 1024 * 1024, 1024 * 1024 * 1024]
        && MINIMUM_GUEST_MEMORY_BUDGET_BYTES == 64 * 1024 * 1024
        && MINIMUM_HOST_HEADROOM_BYTES == 768 * 1024 * 1024
        && MAXIMUM_HOST_RESERVE_BYTES == 1024 * 1024 * 1024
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
    fn atmosphere_switch_one_standard_memory_profile_matches_upstream() {
        assert_eq!(SWITCH_STANDARD_DRAM_BYTES, 4 * 1024 * 1024 * 1024);
        assert_eq!(SWITCH_STANDARD_APPLICATION_POOL_BYTES, 3285 * 1024 * 1024);
        assert_eq!(SWITCH_STANDARD_APPLET_POOL_BASE_BYTES, 507 * 1024 * 1024);
        assert_eq!(switch_standard_applet_pool_bytes(false), 467 * 1024 * 1024);
        assert_eq!(switch_standard_applet_pool_bytes(true), 451 * 1024 * 1024);
        assert_eq!(SWITCH_EARLY_DRAM_RESERVED_BYTES, 0x60000);
        assert_eq!(SWITCH_DRAM_CARVEOUT_ALIGNMENT_BYTES, 0x20000);
        assert_eq!(SWITCH_NONSECURE_SYSTEM_POOL_FW16_MINIMUM_BYTES, 0x2C04000);
        assert_eq!(SWITCH_PAGE_HEAP_BLOCK_SIZES_BYTES[0], 4 * 1024);
        assert_eq!(SWITCH_PAGE_HEAP_BLOCK_SIZES_BYTES[6], 1024 * 1024 * 1024);
    }

    #[test]
    fn three_pool_envelope_partitions_standard_four_gib_without_exposing_reserved_ram() {
        let normal = switch_standard_memory_pool_layout(false);
        assert_eq!(normal.application_pool_bytes, 3285 * 1024 * 1024);
        assert_eq!(normal.applet_pool_bytes, 467 * 1024 * 1024);
        assert_eq!(normal.system_and_reserved_pool_bytes, 344 * 1024 * 1024);
        assert_eq!(normal.application_pool_bytes + normal.applet_pool_bytes + normal.system_and_reserved_pool_bytes, SWITCH_STANDARD_DRAM_BYTES);

        let tracing = switch_standard_memory_pool_layout(true);
        assert_eq!(tracing.applet_pool_bytes, 451 * 1024 * 1024);
        assert_eq!(tracing.system_and_reserved_pool_bytes, 360 * 1024 * 1024);
        assert_eq!(tracing.application_pool_bytes + tracing.applet_pool_bytes + tracing.system_and_reserved_pool_bytes, SWITCH_STANDARD_DRAM_BYTES);
    }

    #[test]
    fn application_pool_is_the_exact_title_cap_and_default_title_budget_is_one_gib() {
        assert_eq!(DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES, 1024 * 1024 * 1024);
        assert!(DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES < MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(MAXIMUM_GUEST_MEMORY_BUDGET_BYTES, 4 * 1024 * 1024 * 1024);
        assert_eq!(MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES, 3285 * 1024 * 1024);
        assert!(MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES < MAXIMUM_GUEST_MEMORY_BUDGET_BYTES);
    }

    #[test]
    fn normal_device_budget_uses_runtime_availability_and_switch_application_pool() {
        let plan = calculate_guest_memory_budget(sample(
            8 * 1024 * 1024 * 1024,
            5 * 1024 * 1024 * 1024,
            512 * 1024 * 1024,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, MAXIMUM_HOST_RESERVE_BYTES);
        assert_eq!(plan.absolute_cap_bytes, SWITCH_STANDARD_APPLICATION_POOL_BYTES);
        assert_eq!(plan.guest_memory_budget_bytes, SWITCH_STANDARD_APPLICATION_POOL_BYTES);
    }

    #[test]
    fn nothing_phone_3a_sample_uses_android_headroom_inside_switch_pool() {
        // Recorded A059 export: 7,789,649,920 total, 1,916,796,928 available
        // (1,828 MiB), and a 226,492,416-byte Android low-memory threshold.
        let plan = calculate_guest_memory_budget(sample(
            7_789_649_920,
            1_916_796_928,
            226_492_416,
        ));
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, MAXIMUM_HOST_RESERVE_BYTES);
        assert_eq!(plan.absolute_cap_bytes, 3285 * 1024 * 1024);
        assert_eq!(plan.guest_memory_budget_bytes, 804 * 1024 * 1024);
        assert_eq!(plan.guest_memory_budget_bytes % GUEST_MEMORY_PAGE_SIZE, 0);
    }

    #[test]
    fn low_ram_device_uses_larger_android_headroom_without_a_fake_512_mib_title_cap() {
        let mut input = sample(
            4 * 1024 * 1024 * 1024,
            3 * 1024 * 1024 * 1024,
            256 * 1024 * 1024,
        );
        input.low_ram_device = true;
        let plan = calculate_guest_memory_budget(input);
        let expected_reserve = input.total_memory_bytes / 3;
        let remaining = input.available_memory_bytes - expected_reserve;
        let expected = remaining - (remaining % GUEST_MEMORY_PAGE_SIZE);
        assert_eq!(plan.status, 0);
        assert_eq!(plan.host_reserve_bytes, expected_reserve);
        assert_eq!(plan.guest_memory_budget_bytes, expected);
        assert!(plan.guest_memory_budget_bytes > 512 * 1024 * 1024);
        assert_eq!(plan.absolute_cap_bytes, SWITCH_STANDARD_APPLICATION_POOL_BYTES);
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
        assert_eq!(plan.guest_memory_budget_bytes, SWITCH_STANDARD_APPLICATION_POOL_BYTES);
        assert_eq!(plan.guest_memory_budget_bytes % GUEST_MEMORY_PAGE_SIZE, 0);
    }

    #[test]
    fn abi_constants_are_stable() {
        assert!(abi_self_check());
    }
}