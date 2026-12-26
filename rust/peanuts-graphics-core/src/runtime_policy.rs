//! Deterministic, allocation-free runtime policy engine.
//!
//! Android supplies platform observations; this module owns policy decisions.
//! All outputs are advisory. It never changes guest frame cadence or clocks.

pub const MAX_GUEST_RESIDENT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const MINIMUM_HOST_HEADROOM_BYTES: u64 = 512 * 1024 * 1024;

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GovernorAction {
    Hold = 0,
    ReduceRenderScale = 1,
    ReduceCpuSideWork = 2,
    ReduceNonessentialWork = 3,
    InsufficientGuestTiming = 4,
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GovernorReason {
    InvalidThermalSample = 1,
    SevereThermal = 2,
    LowMemory = 3,
    InvalidMemorySample = 4,
    CriticalMemory = 5,
    MissingGuestCadence = 6,
    WithinFrameBudget = 7,
    GpuBound = 8,
    CpuBound = 9,
    BottleneckUnresolved = 10,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GovernorDecision {
    pub action: GovernorAction,
    pub reason: GovernorReason,
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_governor(
    budget_ms: f64,
    frame_p95_ms: f64,
    cpu_submit_p95_ms: f64,
    gpu_execution_p95_ms: f64,
    thermal_status: i32,
    available_memory_fraction: f64,
    dynamic_resolution_supported: bool,
    low_memory: bool,
) -> GovernorDecision {
    use GovernorAction as A;
    use GovernorReason as R;

    let decide = |action, reason| GovernorDecision { action, reason };
    if !(0..=6).contains(&thermal_status) {
        return decide(A::InsufficientGuestTiming, R::InvalidThermalSample);
    }
    if thermal_status >= 3 {
        return decide(A::ReduceNonessentialWork, R::SevereThermal);
    }
    if low_memory {
        return decide(A::ReduceNonessentialWork, R::LowMemory);
    }
    if !available_memory_fraction.is_finite()
        || !(0.0..=1.0).contains(&available_memory_fraction)
    {
        return decide(A::InsufficientGuestTiming, R::InvalidMemorySample);
    }
    if available_memory_fraction < 0.10 {
        return decide(A::ReduceNonessentialWork, R::CriticalMemory);
    }
    if !budget_ms.is_finite() || budget_ms <= 0.0
        || !frame_p95_ms.is_finite() || frame_p95_ms <= 0.0
    {
        return decide(A::InsufficientGuestTiming, R::MissingGuestCadence);
    }
    if frame_p95_ms <= budget_ms * 1.05 {
        return decide(A::Hold, R::WithinFrameBudget);
    }
    if cpu_submit_p95_ms.is_finite() && gpu_execution_p95_ms.is_finite()
        && cpu_submit_p95_ms > 0.0 && gpu_execution_p95_ms > 0.0
    {
        if gpu_execution_p95_ms > cpu_submit_p95_ms * 1.15
            && dynamic_resolution_supported
        {
            return decide(A::ReduceRenderScale, R::GpuBound);
        }
        if cpu_submit_p95_ms > gpu_execution_p95_ms * 1.15 {
            return decide(A::ReduceCpuSideWork, R::CpuBound);
        }
    }
    decide(A::ReduceNonessentialWork, R::BottleneckUnresolved)
}

/// Packs action in low 32 bits and reason in high 32 bits for a stable scalar ABI.
pub fn pack_decision(decision: GovernorDecision) -> u64 {
    (u64::from(decision.reason as u32) << 32) | u64::from(decision.action as u32)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GuestMemoryBudgetFfi {
    pub sample_valid: u32,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub host_reserve_bytes: u64,
    pub recommended_maximum_guest_resident_bytes: u64,
    pub low_memory: u32,
}

pub fn calculate_guest_memory_budget(
    total_bytes: u64,
    available_bytes: u64,
    threshold_bytes: u64,
    low_memory: bool,
) -> GuestMemoryBudgetFfi {
    if total_bytes == 0 {
        return GuestMemoryBudgetFfi {
            total_bytes,
            available_bytes,
            host_reserve_bytes: MINIMUM_HOST_HEADROOM_BYTES,
            low_memory: u32::from(low_memory),
            ..GuestMemoryBudgetFfi::default()
        };
    }
    let available = available_bytes.min(total_bytes);
    let reserve = MINIMUM_HOST_HEADROOM_BYTES.max(threshold_bytes);
    let pressure = low_memory || available <= reserve;
    let recommended = if pressure {
        0
    } else {
        (available - reserve).min(MAX_GUEST_RESIDENT_BYTES)
    };
    GuestMemoryBudgetFfi {
        sample_valid: 1,
        total_bytes,
        available_bytes: available,
        host_reserve_bytes: reserve,
        recommended_maximum_guest_resident_bytes: recommended,
        low_memory: u32::from(pressure),
    }
}

#[no_mangle]
pub extern "C" fn peanuts_runtime_policy_evaluate_governor(
    budget_ms: f64,
    frame_p95_ms: f64,
    cpu_submit_p95_ms: f64,
    gpu_execution_p95_ms: f64,
    thermal_status: i32,
    available_memory_fraction: f64,
    dynamic_resolution_supported: u32,
    low_memory: u32,
) -> u64 {
    pack_decision(evaluate_governor(
        budget_ms,
        frame_p95_ms,
        cpu_submit_p95_ms,
        gpu_execution_p95_ms,
        thermal_status,
        available_memory_fraction,
        dynamic_resolution_supported != 0,
        low_memory != 0,
    ))
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_runtime_policy_guest_memory_budget(
    total_bytes: u64,
    available_bytes: u64,
    threshold_bytes: u64,
    low_memory: u32,
    output: *mut GuestMemoryBudgetFfi,
) -> i32 {
    if output.is_null() {
        return -1;
    }
    unsafe {
        *output = calculate_guest_memory_budget(
            total_bytes,
            available_bytes,
            threshold_bytes,
            low_memory != 0,
        );
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn governor(frame: f64, cpu: f64, gpu: f64, thermal: i32, memory: f64, drs: bool, low: bool) -> GovernorDecision {
        evaluate_governor(16.67, frame, cpu, gpu, thermal, memory, drs, low)
    }

    #[test]
    fn governor_rejects_invalid_thermal_and_memory_samples() {
        assert_eq!(governor(20.0, 5.0, 5.0, 7, 0.5, true, false).reason, GovernorReason::InvalidThermalSample);
        assert_eq!(governor(20.0, 5.0, 5.0, 0, f64::NAN, true, false).reason, GovernorReason::InvalidMemorySample);
        assert_eq!(governor(20.0, 5.0, 5.0, 0, 1.01, true, false).reason, GovernorReason::InvalidMemorySample);
    }

    #[test]
    fn governor_prioritizes_thermal_and_low_memory_safety() {
        assert_eq!(governor(20.0, 5.0, 5.0, 3, 0.5, true, true).action, GovernorAction::ReduceNonessentialWork);
        assert_eq!(governor(20.0, 5.0, 5.0, 0, 0.5, true, true).reason, GovernorReason::LowMemory);
        assert_eq!(governor(20.0, 5.0, 5.0, 0, 0.099, true, false).reason, GovernorReason::CriticalMemory);
    }

    #[test]
    fn governor_holds_native_cadence_when_within_five_percent_budget() {
        assert_eq!(governor(17.5, 8.0, 9.0, 0, 0.5, true, false).action, GovernorAction::Hold);
    }

    #[test]
    fn governor_identifies_gpu_and_cpu_bottlenecks_only_with_valid_samples() {
        assert_eq!(governor(20.0, 5.0, 8.0, 0, 0.5, true, false).action, GovernorAction::ReduceRenderScale);
        assert_eq!(governor(20.0, 8.0, 5.0, 0, 0.5, true, false).action, GovernorAction::ReduceCpuSideWork);
        assert_eq!(governor(20.0, 5.0, 8.0, 0, 0.5, false, false).action, GovernorAction::ReduceNonessentialWork);
        assert_eq!(governor(20.0, f64::NAN, 8.0, 0, 0.5, true, false).action, GovernorAction::ReduceNonessentialWork);
    }

    #[test]
    fn guest_budget_caps_available_memory_and_preserves_host_reserve() {
        let p = calculate_guest_memory_budget(8 * 1024 * 1024 * 1024, u64::MAX, 256 * 1024 * 1024, false);
        assert_eq!(p.sample_valid, 1);
        assert_eq!(p.available_bytes, 8 * 1024 * 1024 * 1024);
        assert_eq!(p.host_reserve_bytes, MINIMUM_HOST_HEADROOM_BYTES);
        assert_eq!(p.recommended_maximum_guest_resident_bytes, MAX_GUEST_RESIDENT_BYTES);
    }

    #[test]
    fn guest_budget_fails_closed_under_pressure_and_invalid_samples() {
        let invalid = calculate_guest_memory_budget(0, 10, 0, false);
        assert_eq!(invalid.sample_valid, 0);
        assert_eq!(invalid.recommended_maximum_guest_resident_bytes, 0);
        let pressure = calculate_guest_memory_budget(1024, 512, 512, false);
        assert_eq!(pressure.recommended_maximum_guest_resident_bytes, 0);
        let low = calculate_guest_memory_budget(4096, 4095, 0, true);
        assert_eq!(low.recommended_maximum_guest_resident_bytes, 0);
    }

    #[test]
    fn ffi_returns_stable_packed_decision_and_budget_layout() {
        let packed = peanuts_runtime_policy_evaluate_governor(16.0, 16.0, 8.0, 8.0, 0, 0.5, 1, 0);
        assert_eq!(packed as u32, GovernorAction::Hold as u32);
        assert_eq!((packed >> 32) as u32, GovernorReason::WithinFrameBudget as u32);
        let mut output = GuestMemoryBudgetFfi::default();
        let status = unsafe { peanuts_runtime_policy_guest_memory_budget(4096, 2048, 512, 0, &mut output) };
        assert_eq!(status, 0);
        assert_eq!(output.sample_valid, 1);
        assert_eq!(core::mem::size_of::<GuestMemoryBudgetFfi>(), 48);
    }
}
