//! Rust-only Android NativeActivity entry point.
//!
//! This shell owns Activity lifecycle, touch-operated diagnostics, native input,
//! authenticated NSP title selection/launch, live pool reporting and Vulkan
//! presentation. Authenticated titles advance on a bounded dedicated CPU worker;
//! full game compatibility still depends on the remaining CPU/GPU/Horizon work.

#[cfg(target_os = "android")]
use android_activity::{
    input::{Axis, InputEvent, KeyAction, MotionAction},
    AndroidApp, InputStatus, MainEvent, PollEvent,
};
#[cfg(target_os = "android")]
use android_activity::ndk::native_window::NativeWindow;
#[cfg(target_os = "android")]
use peanuts_graphics_core::android_title_session::{
    active_title_session_handle, apply_title_memory_pressure_sample,
    peanuts_title_session_create_from_base_and_update_pfs0_owned_fds_with_memory_sample,
    peanuts_title_session_stop_and_release, take_last_title_session_load_error,
    title_memory_pool_snapshot, TITLE_SESSION_NOT_FOUND,
    PeanutsGuestMemoryBudgetReport, PeanutsTitleSessionCreateReport,
    PeanutsTitleSessionStepReport, peanuts_title_session_run_slice,
    TITLE_SESSION_UPDATE_SAME_AS_BASE_FD,
    TITLE_SESSION_CREATE_FLAG_TICKET_KEY_CANDIDATE_USED,
    reset_title_hid_input, clear_title_hid_touches, update_title_hid_axes,
    update_title_hid_key, update_title_hid_touch, AndroidTitleSessionDrawBackend,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_device::{SwapchainPresentStatus, VulkanAndroidDevice};
#[cfg(target_os = "android")]
use peanuts_graphics_core::diagnostic_ui::{
    DiagnosticEnvironment, DiagnosticLogLevel, DiagnosticPoolUsage,
    DiagnosticUiAction, DiagnosticUiModel,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_memory::AshVulkanBufferMemoryBackend;
#[cfg(target_os = "android")]
use peanuts_graphics_core::nca_prod_keys::MAXIMUM_PROD_KEYS_BYTES;
#[cfg(target_os = "android")]
use peanuts_graphics_core::nca_title_keys::MAXIMUM_TITLE_KEYS_BYTES;
#[cfg(target_os = "android")]
use peanuts_graphics_core::guest_gpu_memory_map::{
    GuestGpuBufferIdentity, GuestGpuUploadCacheKey, GuestGpuUploadRevisionCache,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::live_gpu_frame_coordinator::{
    FrameRetireOutcome, LiveTitleFrameCoordinator,
};
#[cfg(all(target_os = "android", feature = "bringup-diagnostics"))]
use peanuts_graphics_core::maxwell_shader_spirv::emit_sm53_fadd_spirv_batched;
#[cfg(all(target_os = "android", feature = "bringup-diagnostics"))]
use peanuts_graphics_core::maxwell_sm53_fadd::{
    lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions,
};
#[cfg(all(target_os = "android", feature = "bringup-diagnostics"))]
use peanuts_graphics_core::maxwell_vulkan_compute_executor::PersistentSm53FaddExecutor;
#[cfg(all(target_os = "android", feature = "bringup-diagnostics"))]
use peanuts_graphics_core::maxwell_vulkan_graphics_pipeline::MaxwellBringupTriangleFixture;
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_vulkan_graphics_pipeline::{
    GuestBufferUploadSpec, NativeGpuBufferBinding, StagedGraphicsDrawBatch,
    StagedGraphicsDraw, VulkanGraphicsDrawExecutor, MAX_GRAPHICS_DRAW_UPLOAD_BYTES,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::parallel_runtime_contracts::{
    GpuAllocationIdentity, GpuWorkKind, PreparedGpuSubmission, ResourceAccess,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::tegra_gpu_memory::{
    GpuMemoryBackend, GpuMemoryError, TegraGpuMemoryManager,
};
use std::path::{Path, PathBuf};
#[cfg(target_os = "android")]
use std::{
    fs::File,
    io::Read,
    os::fd::IntoRawFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
        Arc,
    },
    thread,
};
#[cfg(target_os = "android")]
use zeroize::Zeroizing;
use std::time::{Duration, Instant};
use peanuts_graphics_core::guest_memory_budget::{
    calculate_guest_memory_budget, split_guest_memory_backing_budget,
    GuestMemoryBudgetSample, GuestMemoryBudgetStatus,
    MINIMUM_GUEST_MEMORY_BUDGET_BYTES, MINIMUM_HOST_HEADROOM_BYTES,
};
use peanuts_graphics_core::guest_process::GuestProcessState;
/// Present at the requested native 30/60 FPS cadence instead of rendering
/// on every short Android event-poll wakeup (which could drive ~120 FPS).
#[derive(Clone, Copy, Debug)]
pub struct FramePacer {
    target_fps: u32,
    interval: Duration,
    next_frame_at: Instant,
}

impl FramePacer {
    pub fn new(target_fps: u32) -> Option<Self> {
        if target_fps != 30 && target_fps != 60 {
            return None;
        }
        Some(Self {
            target_fps,
            interval: Duration::from_nanos(1_000_000_000 / u64::from(target_fps)),
            next_frame_at: Instant::now(),
        })
    }

    pub fn target_fps(&self) -> u32 {
        self.target_fps
    }

    /// Switch only between native 30 and 60 FPS modes.
    pub fn set_target_fps(&mut self, target_fps: u32) -> bool {
        let Some(next) = Self::new(target_fps) else {
            return false;
        };
        self.target_fps = next.target_fps;
        self.interval = next.interval;
        self.next_frame_at = Instant::now();
        true
    }

    pub fn should_render(&self, now: Instant) -> bool {
        now >= self.next_frame_at
    }

    /// Keep event/input polling responsive without allowing early render wakes.
    pub fn wait_duration(&self, now: Instant, maximum_wait: Duration) -> Duration {
        self.next_frame_at.saturating_duration_since(now).min(maximum_wait)
    }

    /// Advance one frame deadline. If rendering missed a deadline, skip the
    /// missed slots rather than issuing a burst of catch-up frames.
    pub fn frame_rendered(&mut self, now: Instant) {
        let next = self.next_frame_at.checked_add(self.interval);
        self.next_frame_at = match next {
            Some(deadline) if deadline > now => deadline,
            _ => now.checked_add(self.interval).unwrap_or(now),
        };
    }
}

impl Default for FramePacer {
    fn default() -> Self {
        // 60 is a fixed supported mode, so construction cannot fail.
        Self {
            target_fps: 60,
            interval: Duration::from_nanos(16_666_666),
            next_frame_at: Instant::now(),
        }
    }
}

const GUEST_GPU_MEMORY_HARD_CAP_BYTES: u64 = 1024 * 1024 * 1024;
const MINIMUM_GUEST_GPU_MEMORY_BUDGET_BYTES: u64 = 64 * 1024 * 1024;
const DEVICE_GUEST_PAGE_BYTES: u64 = 4096;

#[derive(Clone, Debug, Default)]
struct GuestGpuMemoryInitDiagnostic {
    total_memory_bytes: u64,
    available_memory_bytes: u64,
    host_reserve_bytes: u64,
    requested_budget_bytes: u64,
    manager_ready: bool,
    detail: String,
}

/// Report the live Vulkan manager state, not only the result of the earlier
/// initialization attempt. A manager can become available after a retry, or
/// disappear after an earlier successful initialization.
fn current_gpu_manager_diagnostic(
    live_manager_available: bool,
    initialization: &GuestGpuMemoryInitDiagnostic,
) -> (bool, String) {
    match (live_manager_available, initialization.manager_ready) {
        (true, true) => (
            true,
            if initialization.detail.is_empty() {
                "NATIVE VULKAN-BACKED GPU MEMORY MANAGER IS CURRENTLY AVAILABLE".to_owned()
            } else {
                format!(
                    "NATIVE VULKAN-BACKED GPU MEMORY MANAGER IS CURRENTLY AVAILABLE; INITIALIZATION DETAIL: {}",
                    initialization.detail,
                )
            },
        ),
        (true, false) => (
            true,
            if initialization.detail.is_empty() {
                "NATIVE VULKAN-BACKED GPU MEMORY MANAGER IS CURRENTLY AVAILABLE; INITIALIZATION SNAPSHOT WAS STALE".to_owned()
            } else {
                format!(
                    "NATIVE VULKAN-BACKED GPU MEMORY MANAGER IS CURRENTLY AVAILABLE; PRIOR INITIALIZATION SNAPSHOT WAS STALE: {}",
                    initialization.detail,
                )
            },
        ),
        (false, true) => (
            false,
            format!(
                "NO LIVE VULKAN-BACKED GPU MEMORY MANAGER IS CURRENTLY AVAILABLE; PREVIOUS INITIALIZATION REPORTED READY: {}",
                initialization.detail,
            ),
        ),
        (false, false) => (
            false,
            if initialization.detail.is_empty() {
                "NATIVE VULKAN-BACKED GPU MEMORY MANAGER IS NOT AVAILABLE".to_owned()
            } else {
                initialization.detail.clone()
            },
        ),
    }
}

fn guest_gpu_budget_diagnostic_from_sample(
    sample: GuestMemoryBudgetSample,
) -> GuestGpuMemoryInitDiagnostic {
    let plan = calculate_guest_memory_budget(sample);
    let mut diagnostic = GuestGpuMemoryInitDiagnostic {
        total_memory_bytes: sample.total_memory_bytes,
        available_memory_bytes: sample.available_memory_bytes,
        host_reserve_bytes: plan.host_reserve_bytes,
        ..GuestGpuMemoryInitDiagnostic::default()
    };
    if plan.status != GuestMemoryBudgetStatus::Ready.code() {
        let remaining_after_reserve = sample
            .available_memory_bytes
            .saturating_sub(plan.host_reserve_bytes);
        let reason = if sample.low_memory {
            "Android reported low memory"
        } else if sample.total_memory_bytes == 0
            || sample.available_memory_bytes > sample.total_memory_bytes
            || sample.memory_threshold_bytes > sample.total_memory_bytes
        {
            "meminfo sample is invalid or inconsistent"
        } else if sample.available_memory_bytes < plan.host_reserve_bytes {
            "available host memory is below the guest-runtime reserve"
        } else {
            "remaining host headroom cannot satisfy the minimum aggregate guest budget"
        };
        let shortfall = MINIMUM_GUEST_MEMORY_BUDGET_BYTES
            .saturating_sub(remaining_after_reserve);
        diagnostic.detail = format!(
            "GPU BACKING DISABLED: {reason}; status={}; available={} MiB; reserve={} MiB; remaining_after_reserve={} MiB; minimum_guest={} MiB; shortfall={} MiB; total={} MiB",
            plan.status,
            sample.available_memory_bytes / (1024 * 1024),
            plan.host_reserve_bytes / (1024 * 1024),
            remaining_after_reserve / (1024 * 1024),
            MINIMUM_GUEST_MEMORY_BUDGET_BYTES / (1024 * 1024),
            shortfall / (1024 * 1024),
            sample.total_memory_bytes / (1024 * 1024),
        );
        return diagnostic;
    }
    let (_, gpu_share) = split_guest_memory_backing_budget(plan.guest_memory_budget_bytes);
    let candidate = gpu_share.min(GUEST_GPU_MEMORY_HARD_CAP_BYTES);
    let aligned = candidate - (candidate % DEVICE_GUEST_PAGE_BYTES);
    diagnostic.requested_budget_bytes = aligned;
    if aligned < MINIMUM_GUEST_GPU_MEMORY_BUDGET_BYTES {
        diagnostic.detail = format!(
            "GPU BACKING DISABLED: calculated GPU share is below the minimum; guest={} MiB; GPU share={} MiB; minimum={} MiB",
            plan.guest_memory_budget_bytes / (1024 * 1024),
            aligned / (1024 * 1024),
            MINIMUM_GUEST_GPU_MEMORY_BUDGET_BYTES / (1024 * 1024),
        );
    } else {
        diagnostic.detail = format!(
            "GPU MEMORY BUDGET READY: host available={} MiB; host reserve={} MiB; aggregate guest={} MiB; requested GPU={} MiB",
            sample.available_memory_bytes / (1024 * 1024),
            plan.host_reserve_bytes / (1024 * 1024),
            plan.guest_memory_budget_bytes / (1024 * 1024),
            aligned / (1024 * 1024),
        );
    }
    diagnostic
}

fn refresh_gpu_memory_budget_diagnostic(
    previous: &GuestGpuMemoryInitDiagnostic,
    sample: GuestMemoryBudgetSample,
) -> GuestGpuMemoryInitDiagnostic {
    let mut next = guest_gpu_budget_diagnostic_from_sample(sample);
    next.manager_ready = previous.manager_ready;
    if previous.manager_ready {
        if next.requested_budget_bytes == 0 {
            next.detail = format!(
                "{}; existing Vulkan manager retained; new GPU allocations are suspended until headroom recovers",
                next.detail,
            );
        } else {
            next.detail = format!(
                "{}; existing Vulkan manager budget refreshed from the latest Android memory sample",
                next.detail,
            );
        }
    } else if previous.detail.contains("GPU MEMORY MANAGER INITIALIZATION FAILED")
        || previous.detail.contains("GPU MEMORY MANAGER RETRY FAILED")
    {
        next.detail = format!(
            "{}; native Vulkan manager remains unavailable; last initialization state: {}",
            next.detail,
            previous.detail,
        );
    }
    next
}

#[cfg(target_os = "android")]
fn initialize_native_gpu_memory_manager(
    gpu: &mut VulkanAndroidDevice,
) -> GuestGpuMemoryInitDiagnostic {
    let meminfo = match std::fs::read_to_string("/proc/meminfo") {
        Ok(meminfo) => meminfo,
        Err(error) => return GuestGpuMemoryInitDiagnostic {
            detail: format!("GPU BACKING DISABLED: cannot read /proc/meminfo: {error}"),
            ..GuestGpuMemoryInitDiagnostic::default()
        },
    };
    let sample = match guest_memory_sample_from_meminfo(&meminfo) {
        Some(sample) => sample,
        None => return GuestGpuMemoryInitDiagnostic {
            detail: "GPU BACKING DISABLED: MemTotal/MemAvailable are missing or malformed in /proc/meminfo".to_owned(),
            ..GuestGpuMemoryInitDiagnostic::default()
        },
    };
    let mut diagnostic = guest_gpu_budget_diagnostic_from_sample(sample);
    if diagnostic.requested_budget_bytes == 0 {
        return diagnostic;
    }
    let page_count = diagnostic.requested_budget_bytes / DEVICE_GUEST_PAGE_BYTES;
    match gpu.create_owned_tegra_gpu_memory_manager(
        0x4000_0000,
        DEVICE_GUEST_PAGE_BYTES as u32,
        page_count,
        diagnostic.requested_budget_bytes,
    ) {
        Ok(()) => {
            diagnostic.manager_ready = true;
            diagnostic.detail.push_str("; native Vulkan-backed manager initialized");
        }
        Err(error) => {
            diagnostic.detail = format!(
                "GPU MEMORY MANAGER INITIALIZATION FAILED: {error:?}; requested={} MiB; host available={} MiB; host reserve={} MiB",
                diagnostic.requested_budget_bytes / (1024 * 1024),
                diagnostic.available_memory_bytes / (1024 * 1024),
                diagnostic.host_reserve_bytes / (1024 * 1024),
            );
        }
    }
    diagnostic
}

/// Read MemTotal/MemAvailable from Linux procfs without JNI or platform FFI.
fn meminfo_field_bytes(meminfo: &str, field_name: &str) -> Option<u64> {
    let value = meminfo.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name.trim() == field_name).then_some(value)
    })?;
    let mut fields = value.split_whitespace();
    let kibibytes = fields.next()?.parse::<u64>().ok()?;
    if fields.next()? != "kB" {
        return None;
    }
    kibibytes.checked_mul(1024)
}

/// Parse the Linux memory sample used by both the live CPU backing limit
/// and the native Adreno allocation budget. The Phone (3a)'s 8/12 GiB variants
/// are not misclassified as Android low-RAM devices.
pub fn guest_memory_sample_from_meminfo(meminfo: &str) -> Option<GuestMemoryBudgetSample> {
    let total_memory_bytes = meminfo_field_bytes(meminfo, "MemTotal")?;
    let available_memory_bytes = meminfo_field_bytes(meminfo, "MemAvailable")?;
    Some(GuestMemoryBudgetSample {
        total_memory_bytes,
        available_memory_bytes,
        memory_threshold_bytes: 0,
        low_memory: false,
        low_ram_device: total_memory_bytes < 4 * 1024 * 1024 * 1024,
    })
}

/// Choose at most 1 GiB of native GPU backing from the GPU quarter of the
/// aggregate guest-memory plan. CPU-side guest pages receive the other 3/4.
pub fn guest_gpu_budget_from_sample(sample: GuestMemoryBudgetSample) -> Option<u64> {
    let plan = calculate_guest_memory_budget(sample);
    if plan.status != GuestMemoryBudgetStatus::Ready.code() {
        return None;
    }
    let (_, gpu_share) = split_guest_memory_backing_budget(plan.guest_memory_budget_bytes);
    let candidate = gpu_share.min(GUEST_GPU_MEMORY_HARD_CAP_BYTES);
    let aligned = candidate - (candidate % DEVICE_GUEST_PAGE_BYTES);
    (aligned >= MINIMUM_GUEST_GPU_MEMORY_BUDGET_BYTES).then_some(aligned)
}

pub fn guest_gpu_budget_from_meminfo(meminfo: &str) -> Option<u64> {
    guest_gpu_budget_from_sample(guest_memory_sample_from_meminfo(meminfo)?)
}

pub fn write_diagnostic_report(
    directory: &Path,
    report: &str,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("CREATE DOWNLOAD DIRECTORY: {error}"))?;
    let path = directory.join("peanuts-diagnostics.txt");
    std::fs::write(&path, report.as_bytes())
        .map_err(|error| format!("WRITE DIAGNOSTIC REPORT: {error}"))?;
    Ok(path)
}

#[cfg(target_os = "android")]
fn current_guest_memory_sample() -> Option<GuestMemoryBudgetSample> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    guest_memory_sample_from_meminfo(&meminfo)
}


#[cfg(test)]
mod device_memory_policy_tests {
    use super::*;

    const PHONE_3A_8_GIB_MEMINFO: &str = "MemTotal: 8388608 kB\nMemAvailable: 7000000 kB\n";
    const PHONE_3A_PRESSURE_MEMINFO: &str = "MemTotal: 8388608 kB\nMemAvailable: 3000000 kB\n";

    #[test]
    fn gpu_budget_refresh_uses_latest_sample_and_preserves_manager_state() {
        let initial = guest_memory_sample_from_meminfo(
            "MemTotal: 8388608 kB\nMemAvailable: 7000000 kB\n",
        ).unwrap();
        let initial_diagnostic = guest_gpu_budget_diagnostic_from_sample(initial);
        // Drop below the 4 GiB aggregate guest cap so the refreshed GPU
        // share falls below its independent 1 GiB ceiling.
        let later = guest_memory_sample_from_meminfo(
            "MemTotal: 8388608 kB\nMemAvailable: 4000000 kB\n",
        ).unwrap();
        let mut initialized = initial_diagnostic.clone();
        initialized.manager_ready = true;
        let refreshed = refresh_gpu_memory_budget_diagnostic(&initialized, later);
        assert!(refreshed.manager_ready);
        assert_eq!(refreshed.total_memory_bytes, 8 * 1024 * 1024 * 1024);
        assert_eq!(refreshed.available_memory_bytes, 4_000_000 * 1024);
        assert_ne!(refreshed.requested_budget_bytes, initial_diagnostic.requested_budget_bytes);
        assert!(refreshed.detail.contains("latest Android memory sample"));
    }

    #[test]
    fn invalid_latest_gpu_sample_closes_budget_without_claiming_manager_was_destroyed() {
        let initial = guest_memory_sample_from_meminfo(
            "MemTotal: 8388608 kB\nMemAvailable: 7000000 kB\n",
        ).unwrap();
        let mut initialized = guest_gpu_budget_diagnostic_from_sample(initial);
        initialized.manager_ready = true;
        let invalid = GuestMemoryBudgetSample::default();
        let refreshed = refresh_gpu_memory_budget_diagnostic(&initialized, invalid);
        assert_eq!(refreshed.requested_budget_bytes, 0);
        assert!(refreshed.manager_ready);
        assert!(refreshed.detail.contains("new GPU allocations are suspended"));
    }

    #[test]
    fn gpu_budget_diagnostic_records_host_headroom_and_requested_gpu_share() {
        let sample = guest_memory_sample_from_meminfo(
            "MemTotal: 8388608 kB\nMemAvailable: 7000000 kB\n",
        ).unwrap();
        let diagnostic = guest_gpu_budget_diagnostic_from_sample(sample);
        assert_eq!(diagnostic.total_memory_bytes, 8 * 1024 * 1024 * 1024);
        assert_eq!(diagnostic.available_memory_bytes, 7_000_000 * 1024);
        assert_eq!(diagnostic.host_reserve_bytes, MINIMUM_HOST_HEADROOM_BYTES);
        assert_eq!(diagnostic.requested_budget_bytes, 1024 * 1024 * 1024);
        assert!(diagnostic.detail.contains("requested GPU=1024 MiB"));
        assert!(!diagnostic.manager_ready, "budget calculation does not itself initialize Vulkan");
    }

    #[test]
    fn insufficient_headroom_diagnostic_reports_the_actual_minimum_shortfall() {
        let sample = guest_memory_sample_from_meminfo(
            "MemTotal: 8388608 kB\nMemAvailable: 900000 kB\n",
        ).unwrap();
        let diagnostic = guest_gpu_budget_diagnostic_from_sample(sample);
        assert_eq!(diagnostic.requested_budget_bytes, 0);
        assert!(diagnostic.detail.contains("remaining host headroom cannot satisfy"));
        assert!(diagnostic.detail.contains("available=878 MiB"));
        assert!(diagnostic.detail.contains("reserve=768 MiB"));
        assert!(diagnostic.detail.contains("remaining_after_reserve=110 MiB"));
        assert!(diagnostic.detail.contains("minimum_guest=256 MiB"));
    }

    #[test]
    fn reports_minimum_guest_budget_shortfall_when_available_memory_exceeds_reserve() {
        let mib = 1024 * 1024;
        let sample = GuestMemoryBudgetSample {
            total_memory_bytes: 7428 * mib,
            available_memory_bytes: 900 * mib,
            memory_threshold_bytes: 0,
            low_memory: false,
            low_ram_device: false,
        };
        let diagnostic = guest_gpu_budget_diagnostic_from_sample(sample);
        assert_eq!(diagnostic.requested_budget_bytes, 0);
        assert!(diagnostic.detail.contains(
            "remaining host headroom cannot satisfy the minimum aggregate guest budget"
        ));
        assert!(diagnostic.detail.contains("available=900 MiB"));
        assert!(diagnostic.detail.contains("reserve=768 MiB"));
        assert!(diagnostic.detail.contains("remaining_after_reserve=132 MiB"));
        assert!(diagnostic.detail.contains("minimum_guest=256 MiB"));
        assert!(diagnostic.detail.contains("shortfall=124 MiB"));
        assert!(!diagnostic.detail.contains("below the guest-runtime reserve"));
    }

    #[test]
    fn phone_3a_report_headroom_initializes_a_bounded_native_gpu_budget() {
        let mib = 1024 * 1024;
        let sample = GuestMemoryBudgetSample {
            total_memory_bytes: 7428 * mib,
            available_memory_bytes: 1924 * mib,
            memory_threshold_bytes: 0,
            low_memory: false,
            low_ram_device: false,
        };
        let diagnostic = guest_gpu_budget_diagnostic_from_sample(sample);
        assert_eq!(diagnostic.host_reserve_bytes, 768 * mib);
        assert_eq!(diagnostic.requested_budget_bytes, 289 * mib);
        assert!(diagnostic.detail.contains("GPU MEMORY BUDGET READY"));
    }

    #[test]
    fn eight_gibibyte_phone_splits_four_gibibytes_between_cpu_and_gpu() {
        let sample = guest_memory_sample_from_meminfo(PHONE_3A_8_GIB_MEMINFO).unwrap();
        let plan = calculate_guest_memory_budget(sample);
        let (cpu_share, gpu_share) = split_guest_memory_backing_budget(
            plan.guest_memory_budget_bytes,
        );
        assert_eq!(cpu_share, 3 * 1024 * 1024 * 1024);
        assert_eq!(gpu_share, 1024 * 1024 * 1024);
        assert_eq!(guest_gpu_budget_from_meminfo(PHONE_3A_8_GIB_MEMINFO), Some(gpu_share));
    }

    #[test]
    fn meminfo_parser_produces_the_same_sample_used_by_live_title_pressure_updates() {
        let sample = guest_memory_sample_from_meminfo(PHONE_3A_8_GIB_MEMINFO).unwrap();
        assert_eq!(sample.total_memory_bytes, 8 * 1024 * 1024 * 1024);
        assert_eq!(sample.available_memory_bytes, 7_000_000 * 1024);
        assert!(!sample.low_memory);
        assert!(!sample.low_ram_device);
    }

    #[test]
    fn gpu_budget_shrinks_with_available_host_memory() {
        let budget = guest_gpu_budget_from_meminfo(PHONE_3A_PRESSURE_MEMINFO)
            .expect("moderate host headroom");
        assert!(budget < GUEST_GPU_MEMORY_HARD_CAP_BYTES);
        assert!(budget >= MINIMUM_GUEST_GPU_MEMORY_BUDGET_BYTES);
        assert_eq!(budget % DEVICE_GUEST_PAGE_BYTES, 0);
    }

    #[test]
    fn malformed_or_critical_meminfo_disables_new_gpu_backing() {
        assert!(guest_gpu_budget_from_meminfo("MemTotal: invalid kB\n").is_none());
        assert!(guest_gpu_budget_from_meminfo(
            "MemTotal: 8388608 kB\nMemAvailable: 900000 kB\n",
        ).is_none());
    }
}

#[cfg(test)]
mod diagnostic_download_tests {
    use super::*;

    #[test]
    fn diagnostic_report_is_written_to_a_user_visible_download_folder() {
        let directory = std::env::temp_dir()
            .join(format!("peanuts-diagnostics-export-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let report = "PEANUTS TEST REPORT\nRESULTS: 5 PASS / 0 FAIL\n";

        let path = write_diagnostic_report(&directory, report).unwrap();

        assert_eq!(path.file_name().and_then(|name| name.to_str()),
            Some("peanuts-diagnostics.txt"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), report);
        std::fs::remove_dir_all(&directory).unwrap();
    }

}

#[cfg(test)]
mod frame_pacer_tests {
    use super::*;

    #[test]
    fn default_pacer_is_locked_to_sixty_fps() {
        let pacer = FramePacer::default();
        assert_eq!(pacer.target_fps(), 60);
        assert!(pacer.should_render(Instant::now()));
    }

    #[test]
    fn thirty_and_sixty_fps_are_supported_but_unlisted_rates_are_rejected() {
        let mut pacer = FramePacer::default();
        assert!(pacer.set_target_fps(30));
        assert_eq!(pacer.target_fps(), 30);
        assert!(!pacer.set_target_fps(90));
        assert!(!pacer.set_target_fps(120));
        assert_eq!(pacer.target_fps(), 30);
        assert!(pacer.set_target_fps(60));
        assert_eq!(pacer.target_fps(), 60);
    }

    #[test]
    fn poll_waits_for_the_deadline_without_blocking_input_indefinitely() {
        let pacer = FramePacer::default();
        let now = Instant::now();
        let maximum = Duration::from_millis(8);
        let wait = pacer.wait_duration(now, maximum);
        assert!(wait <= maximum);
        assert!(pacer.wait_duration(now, Duration::ZERO).is_zero());
    }

    #[test]
    fn missed_deadlines_are_skipped_instead_of_catching_up_in_a_burst() {
        let mut pacer = FramePacer::default();
        let start = Instant::now();
        pacer.frame_rendered(start + Duration::from_millis(100));
        assert!(!pacer.should_render(start + Duration::from_millis(100)));
        assert!(pacer.should_render(start + Duration::from_millis(117)));
    }
}

#[cfg(test)]
mod title_execution_state_tests {
    use super::*;

    #[test]
    fn only_stopped_and_faulted_processes_are_terminal_for_the_cpu_worker() {
        assert!(!is_terminal_guest_process_state(u32::from(GuestProcessState::Empty as u8)));
        assert!(!is_terminal_guest_process_state(u32::from(GuestProcessState::Created as u8)));
        assert!(!is_terminal_guest_process_state(u32::from(GuestProcessState::Loading as u8)));
        assert!(!is_terminal_guest_process_state(u32::from(GuestProcessState::Ready as u8)));
        assert!(!is_terminal_guest_process_state(u32::from(GuestProcessState::Running as u8)));
        assert!(is_terminal_guest_process_state(u32::from(GuestProcessState::Stopped as u8)));
        assert!(is_terminal_guest_process_state(u32::from(GuestProcessState::Faulted as u8)));
    }

    #[test]
    fn title_cpu_execution_requires_resumed_focused_activity_and_live_swapchain() {
        assert!(title_execution_should_pause(false, false, false));
        assert!(title_execution_should_pause(true, false, true));
        assert!(title_execution_should_pause(false, true, true));
        assert!(title_execution_should_pause(true, true, false));
        assert!(!title_execution_should_pause(true, true, true));
    }
}

#[cfg(all(target_os = "android", feature = "bringup-diagnostics"))]
static GPU_MEMORY_DIAGNOSTIC_RAN: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_os = "android", feature = "bringup-diagnostics"))]
static SM53_BATCH_DIAGNOSTIC_RAN: AtomicBool = AtomicBool::new(false);

#[cfg(all(target_os = "android", feature = "bringup-diagnostics"))]
fn smoke_test_tegra_gpu_memory_ownership(gpu: &VulkanAndroidDevice) -> Result<(), String> {
    let manager = gpu
        .create_tegra_gpu_memory_manager(
            0x4000_0000,
            4096,
            1024,
            4 * 1024 * 1024,
        )
        .map_err(|error| format!("manager creation: {error:?}"))?;
    let allocation = manager
        .allocate(4096, 4096, ResourceAccess::ReadWrite)
        .map_err(|error| format!("Vulkan backing allocation: {error:?}"))?;
    let payload = [0x50u8, 0x45, 0x41, 0x4E, 0x55, 0x54, 0x53, 0x21];

    let operation = (|| {
        manager.write_cpu(allocation, 0, &payload)
            .map_err(|error| format!("mapped Vulkan buffer write: {error:?}"))?;
        manager.flush_cpu_writes(allocation, 0, payload.len() as u64)
            .map_err(|error| format!("Vulkan flush: {error:?}"))?;
        let readback = manager.read_cpu(allocation, 0, payload.len())
            .map_err(|error| format!("Vulkan invalidate/readback: {error:?}"))?;
        if readback.as_slice() != payload {
            return Err("Vulkan buffer readback did not match the written bytes".to_owned());
        }
        let resolved = manager.resolve_native_gpu_address(
            allocation.gpu_virtual_address,
            allocation.byte_len,
            ResourceAccess::ReadWrite,
        ).map_err(|error| format!("generation-qualified native GPU VA resolve: {error:?}"))?;
        if resolved.allocation != allocation
            || resolved.allocation_offset != 0
            || resolved.requested_bytes != allocation.byte_len
            || resolved.contiguous_bytes < allocation.byte_len
            || resolved.native_handle == 0
            || resolved.native_byte_len < allocation.byte_len
        {
            return Err("native GPU VA resolve returned a different allocation generation/range/backing".to_owned());
        }
        manager.release(allocation)
            .map_err(|error| format!("Vulkan allocation release: {error:?}"))?;
        if manager.resolve_gpu_address(
            allocation.gpu_virtual_address,
            1,
            ResourceAccess::ReadWrite,
        ).is_ok() {
            return Err("released GPU VA still resolved to a live allocation".to_owned());
        }
        let stats = manager.stats();
        if stats.allocation_count != 0 || stats.used_bytes != 0 {
            return Err("GPU memory accounting did not return to zero after release".to_owned());
        }
        Ok(())
    })();
    operation
}

#[cfg(all(target_os = "android", feature = "bringup-diagnostics"))]
fn smoke_test_sm53_fadd_batched_compute(
    gpu: &VulkanAndroidDevice,
) -> Result<peanuts_graphics_core::maxwell_vulkan_compute_executor::PersistentSm53DispatchSummary, String> {
    use peanuts_graphics_core::maxwell_vulkan_compute_batch::{
        SM53_BATCH_FADD_INSTRUCTION_COUNT, SM53_BATCH_LANE_COUNT, SM53_BATCH_LOCAL_SIZE_X,
    };

    // 255 FADDs: first R3=R1+R2, then 254 dependent R3+=R4..R254.
    // The executor records two command buffers once and resubmits eight batches
    // through a two-slot fence ring using persistent mapped guest state.
    let mut program_words = Vec::with_capacity((SM53_BATCH_FADD_INSTRUCTION_COUNT / 3) * 4);
    for scheduler_group in 0..(SM53_BATCH_FADD_INSTRUCTION_COUNT / 3) {
        program_words.push(0xaaaa_0000_0000_0000u64);
        for slot in 0..3 {
            let instruction_index = scheduler_group * 3 + slot;
            let raw = if instruction_index == 0 {
                0x5c58_0000_0027_0103u64
            } else {
                let source2 = 4 + ((instruction_index - 1) % 251) as u64;
                0x5c58_0000_0000_0000u64
                    | (source2 << 20)
                    | (7u64 << 16)
                    | (3u64 << 8)
                    | 3u64
            };
            program_words.push(raw);
        }
    }
    let program_image: Vec<u8> = program_words
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let semantic_ir = lower_sm53_fadd_compute_program(
        &program_image,
        MaxwellSm53FAddOptions::default(),
    ).map_err(|error| format!("batched SM53 FADD lowering: {error:?}"))?;
    let spirv = emit_sm53_fadd_spirv_batched(
        &semantic_ir,
        SM53_BATCH_LOCAL_SIZE_X,
        SM53_BATCH_LANE_COUNT,
    ).map_err(|error| format!("batched SM53 FADD SPIR-V emission: {error:?}"))?;
    let mut executor = PersistentSm53FaddExecutor::create(
        gpu,
        &spirv,
        SM53_BATCH_LANE_COUNT,
        SM53_BATCH_LOCAL_SIZE_X,
    )?;
    executor.run_batches(8)
}

#[cfg(target_os = "android")]
const MAX_GUEST_GPU_UPLOAD_CACHE_ENTRIES: usize = 256;

/// Native VkBuffer cache keyed by the shared, host-tested session/mapping/revision
/// policy. A changed revision publishes a fresh backing only after full upload
/// and native-range validation; previous backings retire after their fence.
#[cfg(target_os = "android")]
#[derive(Default)]
struct GuestGpuUploadCache {
    revisions: GuestGpuUploadRevisionCache<GpuAllocationIdentity>,
    retired: Vec<GpuAllocationIdentity>,
}

#[cfg(target_os = "android")]
impl GuestGpuUploadCache {
    fn release_unpublished_allocation(
        &mut self,
        manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
        allocation: GpuAllocationIdentity,
    ) -> Option<String> {
        match manager.release(allocation) {
            Ok(()) | Err(GpuMemoryError::StaleAllocation) => None,
            Err(error) => {
                // upload_or_reuse reserves retirement capacity before allocation,
                // so failed rollback remains tracked without another allocation.
                self.retired.push(allocation);
                Some(format!("deferred native GPU allocation release failed: {error:?}"))
            }
        }
    }

    fn upload_or_reuse(
        &mut self,
        manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
        session_handle: u64,
        identity: GuestGpuBufferIdentity,
        content_revision: u64,
        bytes: &[u8],
    ) -> Result<GpuAllocationIdentity, String> {
        if bytes.is_empty() || bytes.len() as u64 > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
            return Err("guest GPU upload range is empty or exceeds the bounded upload budget".to_owned());
        }
        let byte_len = u64::try_from(bytes.len())
            .map_err(|_| "guest GPU upload length does not fit u64".to_owned())?;
        if session_handle == 0 {
            return Err("guest GPU upload is missing an authenticated title session".to_owned());
        }
        let key = GuestGpuUploadCacheKey::new(session_handle, identity, byte_len)
            .ok_or_else(|| "guest GPU upload cache key is invalid".to_owned())?;
        if let Some(existing) = self.revisions.get_if_revision(key, content_revision).copied() {
            let resolved = manager.resolve_native_gpu_address(
                existing.gpu_virtual_address,
                byte_len,
                ResourceAccess::ReadOnly,
            ).map_err(|error| format!("cached native guest buffer validation failed: {error:?}"))?;
            if resolved.allocation != existing
                || resolved.allocation_offset != 0
                || resolved.requested_bytes != byte_len
                || resolved.contiguous_bytes < byte_len
            {
                return Err("cached native guest buffer no longer covers the exact uploaded range".to_owned());
            }
            return Ok(existing);
        }

        // Reserve replacement/eviction retirement metadata before creating
        // any new Vulkan backing. No allocator failure may strand an unpublished
        // native buffer after the backend has allocated it.
        self.retired.try_reserve(2)
            .map_err(|_| "guest GPU buffer retirement metadata allocation failed".to_owned())?;

        // Build a replacement off to the side. It is not published in the
        // revision cache until the entire upload and native-range validation pass.
        let allocation = manager.allocate(byte_len, 16, ResourceAccess::ReadOnly)
            .map_err(|error| format!("native guest buffer allocation failed: {error:?}"))?;
        if let Err(error) = manager.write_cpu(allocation, 0, bytes) {
            let cleanup = self.release_unpublished_allocation(manager, allocation);
            return Err(match cleanup {
                Some(cleanup) => format!("native guest buffer upload failed: {error:?}; {cleanup}"),
                None => format!("native guest buffer upload failed: {error:?}"),
            });
        }
        let resolved = match manager.resolve_native_gpu_address(
            allocation.gpu_virtual_address,
            byte_len,
            ResourceAccess::ReadOnly,
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                let cleanup = self.release_unpublished_allocation(manager, allocation);
                return Err(match cleanup {
                    Some(cleanup) => format!("new native guest buffer validation failed: {error:?}; {cleanup}"),
                    None => format!("new native guest buffer validation failed: {error:?}"),
                });
            }
        };
        if resolved.allocation != allocation
            || resolved.allocation_offset != 0
            || resolved.requested_bytes != byte_len
            || resolved.contiguous_bytes < byte_len
            || resolved.native_handle == 0
            || resolved.native_byte_len < byte_len
        {
            let cleanup = self.release_unpublished_allocation(manager, allocation);
            return Err(match cleanup {
                Some(cleanup) => format!("new native guest buffer does not cover the exact guest upload; {cleanup}"),
                None => "new native guest buffer does not cover the exact guest upload".to_owned(),
            });
        }

        let previous = match self.revisions.try_insert(key, content_revision, allocation) {
            Ok(previous) => previous,
            Err((error, rejected)) => {
                let cleanup = self.release_unpublished_allocation(manager, rejected);
                return Err(match cleanup {
                    Some(cleanup) => format!("guest GPU cache metadata allocation failed: {error:?}; {cleanup}"),
                    None => format!("guest GPU cache metadata allocation failed: {error:?}"),
                });
            }
        };
        if let Some(previous) = previous {
            self.retired.push(previous);
        }
        if self.revisions.len() > MAX_GUEST_GPU_UPLOAD_CACHE_ENTRIES {
            if let Some(oldest) = self.revisions.remove_oldest_except(key) {
                self.retired.push(oldest);
            }
        }
        Ok(allocation)
    }

    fn retire_other_sessions(&mut self, session_handle: u64) -> Result<(), String> {
        self.retired.try_reserve(self.revisions.len())
            .map_err(|_| "guest GPU retirement metadata allocation failed".to_owned())?;
        let stale = self.revisions.try_remove_other_sessions(session_handle)
            .map_err(|error| format!("guest GPU session-cache retirement failed: {error:?}"))?;
        self.retired.extend(stale);
        Ok(())
    }

    fn collect_retired(
        &mut self,
        manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
    ) {
        let retired = core::mem::take(&mut self.retired);
        let mut retained = Vec::new();
        if retained.try_reserve_exact(retired.len()).is_err() {
            self.retired = retired;
            eprintln!("Peanuts deferred native GPU retirement kept queued: metadata allocation failed");
            return;
        }
        for allocation in retired {
            match manager.release(allocation) {
                Ok(()) | Err(GpuMemoryError::StaleAllocation) => {}
                Err(GpuMemoryError::AllocationInUse) => retained.push(allocation),
                Err(error) => {
                    eprintln!("Peanuts deferred native GPU buffer release failed: {error:?}");
                    retained.push(allocation);
                }
            }
        }
        self.retired = retained;
    }
}

#[cfg(target_os = "android")]
fn append_native_binding(
    manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
    cache: &mut GuestGpuUploadCache,
    session_handle: u64,
    batch: &StagedGraphicsDrawBatch,
    draw: &StagedGraphicsDraw,
    spec: &GuestBufferUploadSpec,
    output: &mut Vec<NativeGpuBufferBinding>,
) -> Result<(), String> {
    let staging_offset = draw.upload_offset.checked_add(spec.staging_offset)
        .ok_or_else(|| "guest buffer staging offset overflow".to_owned())?;
    let start = usize::try_from(staging_offset)
        .map_err(|_| "guest buffer staging offset exceeds host address width".to_owned())?;
    let length = usize::try_from(spec.byte_len)
        .map_err(|_| "guest buffer length exceeds host address width".to_owned())?;
    let end = start.checked_add(length)
        .ok_or_else(|| "guest buffer staging range overflow".to_owned())?;
    let bytes = batch.staging_bytes.get(start..end)
        .ok_or_else(|| "guest buffer staging range exceeds the verified snapshot".to_owned())?;

    let allocation = cache.upload_or_reuse(
        manager, session_handle, spec.identity, spec.content_revision, bytes,
    )?;
    let resolved = manager.resolve_native_gpu_address(
        allocation.gpu_virtual_address,
        spec.byte_len,
        ResourceAccess::ReadOnly,
    ).map_err(|error| format!("production native guest range resolution failed: {error:?}"))?;
    if resolved.allocation != allocation
        || resolved.allocation_offset != 0
        || resolved.requested_bytes != spec.byte_len
        || resolved.contiguous_bytes < spec.byte_len
    {
        return Err("production native guest range did not validate against the exact allocation".to_owned());
    }
    let binding = NativeGpuBufferBinding::from_native_parts(
        allocation,
        spec.identity,
        spec.byte_len,
        spec.content_revision,
        resolved.native_handle,
        resolved.allocation_offset,
        allocation.byte_len,
    ).ok_or_else(|| "production native VkBuffer binding rejected an invalid range/handle".to_owned())?;
    if !output.iter().any(|existing| {
        existing.guest_identity == binding.guest_identity
            && existing.byte_len == binding.byte_len
            && existing.content_revision == binding.content_revision
            && existing.allocation == binding.allocation
    }) {
        output.push(binding);
    }
    Ok(())
}

#[cfg(target_os = "android")]
fn native_bindings_for_batch(
    manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
    cache: &mut GuestGpuUploadCache,
    session_handle: u64,
    batch: &StagedGraphicsDrawBatch,
) -> Result<Vec<NativeGpuBufferBinding>, String> {
    let required_bindings = batch.draws.iter().try_fold(0usize, |count, draw| {
        count
            .checked_add(draw.plan.vertex_uploads.len())?
            .checked_add(usize::from(draw.plan.index_upload.is_some()))?
            .checked_add(draw.plan.constant_buffer_uploads.len())
    }).ok_or_else(|| "native GPU binding count overflow".to_owned())?;
    let mut bindings = Vec::new();
    bindings.try_reserve_exact(required_bindings)
        .map_err(|_| "native GPU binding list allocation failed".to_owned())?;
    for draw in &batch.draws {
        for spec in &draw.plan.vertex_uploads {
            append_native_binding(manager, cache, session_handle, batch, draw, spec, &mut bindings)?;
        }
        if let Some(spec) = draw.plan.index_upload.as_ref() {
            append_native_binding(manager, cache, session_handle, batch, draw, spec, &mut bindings)?;
        }
        for spec in &draw.plan.constant_buffer_uploads {
            append_native_binding(manager, cache, session_handle, batch, draw, spec, &mut bindings)?;
        }
    }
    Ok(bindings)
}

#[cfg(target_os = "android")]
fn prepare_native_gpu_submission(
    active: &mut ActiveVulkanWindow,
    batch: &StagedGraphicsDrawBatch,
) -> Result<Vec<NativeGpuBufferBinding>, String> {
    let session_handle = active.frame_coordinator.queued_session_handle()
        .filter(|handle| *handle != 0)
        .ok_or_else(|| "production guest draw rejected: queued batch has no authenticated title session".to_owned())?;
    let manager = active._gpu.tegra_gpu_memory_manager()
        .ok_or_else(|| "production guest draw rejected: device-owned native GPU memory manager is unavailable".to_owned())?;

    // A pre-submit OutOfDate retry may outlive its title session. The frame
    // coordinator replaces stale queued batches when the active session changes;
    // cancel the corresponding prepared Vulkan-memory submission before pinning
    // the replacement batch, otherwise the new buffers would not be fenced.
    if let Some(serial) = active.pending_gpu_memory_submission_serial {
        if active.pending_gpu_memory_session_handle != Some(session_handle) {
            manager.cancel_submission(serial)
                .map_err(|error| format!("stale queued native GPU submission cancellation failed: {error:?}"))?;
            active.pending_gpu_memory_submission_serial = None;
            active.pending_gpu_memory_session_handle = None;
        }
    }

    active.guest_buffer_upload_cache.retire_other_sessions(session_handle)?;
    if batch.draws.is_empty() {
        active.guest_buffer_upload_cache.collect_retired(manager);
        return Ok(Vec::new());
    }
    let bindings = native_bindings_for_batch(
        manager, &mut active.guest_buffer_upload_cache, session_handle, batch,
    )?;
    if bindings.is_empty() {
        return Err("production guest draw rejected: no native vertex/index buffers were resolved".to_owned());
    }
    if active.pending_gpu_memory_submission_serial.is_none() {
        let mut resource_ids = Vec::new();
        resource_ids.try_reserve_exact(bindings.len())
            .map_err(|_| "GPU resource-ID list allocation failed".to_owned())?;
        resource_ids.extend(bindings.iter().map(|binding| binding.allocation.resource_id));
        resource_ids.sort_unstable();
        resource_ids.dedup();
        let serial = active.next_gpu_memory_submission_serial;
        if serial == 0 {
            return Err("native GPU submission serial space exhausted".to_owned());
        }
        let command_count = u32::try_from(batch.draws.len())
            .map_err(|_| "guest draw count exceeds GPU submission ABI".to_owned())?;
        let submission = PreparedGpuSubmission {
            serial,
            frame_sequence: serial,
            kind: GpuWorkKind::Draw,
            command_count,
            resource_ids,
        };
        manager.prepare_submission(&submission, &[])
            .map_err(|error| format!("native GPU resource pin/flush preparation failed: {error:?}"))?;
        active.pending_gpu_memory_submission_serial = Some(serial);
        active.pending_gpu_memory_session_handle = Some(session_handle);
    }
    Ok(bindings)
}

#[cfg(target_os = "android")]
fn settle_native_gpu_submission(
    active: &mut ActiveVulkanWindow,
    submitted: bool,
    retry_unsubmitted: bool,
) {
    if !submitted && retry_unsubmitted {
        return;
    }
    let pending_session_handle = active.pending_gpu_memory_session_handle;
    let Some(serial) = active.pending_gpu_memory_submission_serial.take() else {
        active.pending_gpu_memory_session_handle = None;
        return;
    };
    let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
        eprintln!("Native GPU manager disappeared with a prepared submission {serial}");
        if submitted {
            active.pending_gpu_memory_session_handle = None;
            active.in_flight_gpu_memory_submission_serial = Some(serial);
        } else {
            // This serial was prepared but never submitted. Keep it in the
            // pending slot so reconciliation/teardown retries cancellation;
            // it must never be mistaken for committed in-flight GPU work.
            active.pending_gpu_memory_submission_serial = Some(serial);
            active.pending_gpu_memory_session_handle = pending_session_handle;
        }
        return;
    };
    if submitted {
        active.pending_gpu_memory_session_handle = None;
        match manager.commit_submission(serial) {
            Ok(()) => {
                active.in_flight_gpu_memory_submission_serial = Some(serial);
                active.next_gpu_memory_submission_serial = serial.checked_add(1).unwrap_or(0);
            }
            Err(error) => {
                eprintln!("Native GPU submission {serial} commit failed after queue acceptance: {error:?}");
                active.in_flight_gpu_memory_submission_serial = Some(serial);
            }
        }
    } else {
        match manager.cancel_submission(serial) {
            Ok(_) => {
                active.pending_gpu_memory_session_handle = None;
            }
            Err(error) => {
                eprintln!("Unsubmitted native GPU submission {serial} cancellation failed: {error:?}");
                active.pending_gpu_memory_submission_serial = Some(serial);
                active.pending_gpu_memory_session_handle = pending_session_handle;
            }
        }
    }
}

#[cfg(target_os = "android")]
fn reconcile_guest_gpu_cache_session(
    active: &mut ActiveVulkanWindow,
    current_session: Option<u64>,
) {
    if let Some(serial) = active.pending_gpu_memory_submission_serial {
        if active.pending_gpu_memory_session_handle != current_session {
            if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
                match manager.cancel_submission(serial) {
                    Ok(_) => {
                        active.pending_gpu_memory_submission_serial = None;
                        active.pending_gpu_memory_session_handle = None;
                    }
                    Err(error) => {
                        // Preserve the prepared pin if the manager cannot prove
                        // cancellation; never let a replacement title reuse it.
                        eprintln!("Stale queued native GPU submission {serial} remains pinned: {error:?}");
                    }
                }
            } else {
                eprintln!("Native GPU manager disappeared with stale prepared submission {serial}");
            }
        }
    }
    if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
        if let Err(error) = active.guest_buffer_upload_cache.retire_other_sessions(current_session.unwrap_or(0)) {
            eprintln!("Peanuts could not retire stale guest GPU session buffers: {error}");
        }
        active.guest_buffer_upload_cache.collect_retired(manager);
    }
}

#[cfg(target_os = "android")]
fn retire_native_gpu_memory_submission<B: GpuMemoryBackend>(
    manager: &TegraGpuMemoryManager<B>,
    serial: u64,
) -> Result<(), GpuMemoryError<B::Error>> {
    // Queue acceptance can precede a transient host-side commit failure. The
    // resources stayed pinned from prepare_submission, so after the Vulkan
    // fence signals it is safe to retry commit immediately before completion.
    match manager.commit_submission(serial) {
        Ok(()) | Err(GpuMemoryError::SubmissionAlreadyCommitted) => {}
        Err(error) => return Err(error),
    }
    manager.complete_submission(serial).map(|_| ())
}

#[cfg(target_os = "android")]
fn try_retire_native_gpu_memory_submission(active: &mut ActiveVulkanWindow, phase: &str) {
    let Some(serial) = active.in_flight_gpu_memory_submission_serial else {
        return;
    };
    // Re-confirm the actual Vulkan fence here. This remains safe when the
    // frame coordinator already retired its guest-side record but the memory
    // manager previously failed to release its independent resource pins.
    if let Err(error) = active._gpu.wait_for_in_flight_frame() {
        eprintln!(
            "Native GPU submission {serial} {phase} fence is not yet confirmed: {error:?}"
        );
        return;
    }
    active.in_flight_gpu_memory_submission_serial = None;
    let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
        eprintln!("Native GPU manager disappeared while retiring submission {serial}");
        active.in_flight_gpu_memory_submission_serial = Some(serial);
        return;
    };
    if let Err(error) = retire_native_gpu_memory_submission(manager, serial) {
        eprintln!("Native GPU submission {serial} {phase} retirement failed: {error:?}");
        active.in_flight_gpu_memory_submission_serial = Some(serial);
    }
}

#[cfg(target_os = "android")]
fn retire_active_frame(
    active: &mut ActiveVulkanWindow,
    backend: &mut AndroidTitleSessionDrawBackend,
) -> FrameRetireOutcome {
    let outcome = active.frame_coordinator.retire_in_flight(
        || active._gpu.wait_for_in_flight_frame(),
        backend,
    );
    try_retire_native_gpu_memory_submission(active, "frame");
    if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
        active.guest_buffer_upload_cache.collect_retired(manager);
    }
    outcome
}

#[cfg(target_os = "android")]
fn finish_active_frame(
    active: &mut ActiveVulkanWindow,
    backend: &mut AndroidTitleSessionDrawBackend,
) -> FrameRetireOutcome {
    let outcome = active.frame_coordinator.finish_and_cancel_all(
        || active._gpu.wait_for_in_flight_frame(),
        backend,
    );
    try_retire_native_gpu_memory_submission(active, "shutdown");
    if let Some(serial) = active.pending_gpu_memory_submission_serial {
        if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
            match manager.cancel_submission(serial) {
                Ok(_) => {
                    active.pending_gpu_memory_submission_serial = None;
                    active.pending_gpu_memory_session_handle = None;
                }
                Err(error) => {
                    // Keep the prepared serial visible to the session
                    // reconciler; never drop the only cancellation retry handle.
                    eprintln!("Queued native GPU submission {serial} shutdown cancellation failed: {error:?}");
                }
            }
        } else {
            eprintln!("Native GPU manager disappeared before queued submission {serial} was cancelled");
        }
    }
    if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
        active.guest_buffer_upload_cache.collect_retired(manager);
    }
    outcome
}

#[cfg(target_os = "android")]
struct ActiveVulkanWindow {
    // Field drop order matters: destroy pipelines/shaders/upload buffer
    // before VulkanAndroidDevice destroys VkDevice and releases NativeWindow.
    frame_coordinator: LiveTitleFrameCoordinator,
    graphics_executor: Option<VulkanGraphicsDrawExecutor>,
    bringup_batch: Option<StagedGraphicsDrawBatch>,
    diagnostic_ui_batch: Option<StagedGraphicsDrawBatch>,
    diagnostic_ui_revision: u64,
    gpu_memory_diagnostic: GuestGpuMemoryInitDiagnostic,
    guest_buffer_upload_cache: GuestGpuUploadCache,
    next_gpu_memory_submission_serial: u64,
    pending_gpu_memory_submission_serial: Option<u64>,
    pending_gpu_memory_session_handle: Option<u64>,
    in_flight_gpu_memory_submission_serial: Option<u64>,
    _gpu: VulkanAndroidDevice,
    _window: NativeWindow,
}

#[cfg(target_os = "android")]
fn log_retire_outcome(outcome: FrameRetireOutcome) {
    match outcome {
        FrameRetireOutcome::Idle | FrameRetireOutcome::Completed { .. } => {}
        FrameRetireOutcome::FenceFailed {
            session_handle,
            submission_count,
            error,
        } => {
            eprintln!(
                "Peanuts Vulkan fence wait failed for session {session_handle} ({submission_count} submissions retained and still pinned; guest syncpoints remain unadvanced): {error}"
            );
        }
        FrameRetireOutcome::BackendError {
            session_handle,
            error,
        } => {
            eprintln!(
                "Peanuts live draw retirement backend error for session {session_handle}: {error}"
            );
        }
        FrameRetireOutcome::CancellationError {
            session_handle,
            submission_count,
            error,
        } => {
            eprintln!(
                "Peanuts live draw cancellation failed for session {session_handle} ({submission_count} submissions retained for retry): {error}"
            );
        }
    }
}

#[cfg(target_os = "android")]
fn handle_android_input_event(
    input: &InputEvent<'_>,
    session_handle: Option<u64>,
    surface_width: u32,
    surface_height: u32,
) -> InputStatus {
    let Some(session_handle) = session_handle else {
        return InputStatus::Unhandled;
    };

    match input {
        InputEvent::KeyEvent(key) => {
            let pressed = match key.action() {
                KeyAction::Down => true,
                KeyAction::Up => false,
                _ => return InputStatus::Unhandled,
            };
            match update_title_hid_key(
                session_handle,
                key.device_id(),
                u32::from(key.key_code()) as i32,
                pressed,
            ) {
                Ok(true) => InputStatus::Handled,
                Ok(false) | Err(_) => InputStatus::Unhandled,
            }
        }
        InputEvent::MotionEvent(motion) if motion.source().is_joystick_class() => {
            let Some(pointer) = motion.pointers().next() else {
                return InputStatus::Unhandled;
            };
            match update_title_hid_axes(
                session_handle,
                motion.device_id(),
                pointer.axis_value(Axis::X),
                pointer.axis_value(Axis::Y),
                pointer.axis_value(Axis::Z),
                pointer.axis_value(Axis::Rz),
                pointer.axis_value(Axis::Ltrigger),
                pointer.axis_value(Axis::Rtrigger),
            ) {
                Ok(()) => InputStatus::Handled,
                Err(_) => InputStatus::Unhandled,
            }
        }
        InputEvent::MotionEvent(motion) if motion.source().is_pointer_class() => {
            match motion.action() {
                MotionAction::Cancel => {
                    if clear_title_hid_touches(session_handle).is_ok() {
                        InputStatus::Handled
                    } else {
                        InputStatus::Unhandled
                    }
                }
                MotionAction::Down
                | MotionAction::PointerDown
                | MotionAction::Move
                | MotionAction::Up
                | MotionAction::PointerUp => {
                    let pointer_count = motion.pointer_count();
                    if pointer_count == 0 || surface_width == 0 || surface_height == 0 {
                        return InputStatus::Unhandled;
                    }
                    let lifted_pointer = match motion.action() {
                        MotionAction::Up | MotionAction::PointerUp => {
                            let index = motion.pointer_index();
                            if index >= pointer_count {
                                return InputStatus::Unhandled;
                            }
                            Some(index)
                        }
                        _ => None,
                    };

                    for pointer in motion.pointers() {
                        let Ok(pointer_id) = u32::try_from(pointer.pointer_id()) else {
                            return InputStatus::Unhandled;
                        };
                        let active = lifted_pointer != Some(pointer.pointer_index());
                        if update_title_hid_touch(
                            session_handle,
                            pointer_id,
                            pointer.x(),
                            pointer.y(),
                            surface_width,
                            surface_height,
                            active,
                        ).is_err() {
                            return InputStatus::Unhandled;
                        }
                    }
                    InputStatus::Handled
                }
                _ => InputStatus::Unhandled,
            }
        }
        _ => InputStatus::Unhandled,
    }
}

#[cfg(target_os = "android")]
fn collect_active_title_pool_usage() -> (bool, Option<DiagnosticPoolUsage>) {
    let Some(handle) = active_title_session_handle() else {
        return (false, None);
    };
    let pools = title_memory_pool_snapshot(handle)
        .ok()
        .map(|(snapshot, plan)| DiagnosticPoolUsage {
            application_used_bytes: snapshot.application_gameplay_used_bytes
                .saturating_add(snapshot.application_emergency_borrowed_bytes),
            application_limit_bytes: plan.application_pool_bytes,
            applet_used_bytes: snapshot.applet_used_bytes,
            applet_limit_bytes: snapshot.applet_limit_bytes,
            system_core_used_bytes: snapshot.system_core_used_bytes
                .saturating_add(snapshot.fatal_crash_buffer_bytes),
            system_core_limit_bytes: snapshot.system_core_limit_bytes,
            system_mod_asset_used_bytes: snapshot.system_mod_asset_used_bytes,
            system_mod_asset_limit_bytes: snapshot.system_mod_asset_limit_bytes,
            emergency_borrowed_bytes: snapshot.application_emergency_borrowed_bytes,
            emergency_borrow_limit_bytes: snapshot.application_emergency_borrow_limit_bytes,
            aggregate_used_bytes: snapshot.total_used_bytes,
            aggregate_limit_bytes: snapshot.backing_budget_limit_bytes,
        });
    (true, pools)
}

#[cfg(target_os = "android")]
fn refresh_diagnostic_title_pool_snapshot(ui: &mut DiagnosticUiModel) {
    let (active, pools) = collect_active_title_pool_usage();
    let mut environment = ui.environment().clone();
    environment.guest_title_active = active;
    environment.guest_memory_pools = pools;
    ui.update_environment(environment);
}

#[cfg(target_os = "android")]
fn collect_diagnostic_environment(
    gpu: &VulkanAndroidDevice,
    memory_diagnostic: &GuestGpuMemoryInitDiagnostic,
) -> DiagnosticEnvironment {
    let swapchain = gpu.swapchain_info();
    let stats = gpu.tegra_gpu_memory_manager().map(|manager| manager.stats());
    let (gpu_manager_ready, gpu_manager_detail) =
        current_gpu_manager_diagnostic(stats.is_some(), memory_diagnostic);
    let (title_active, guest_memory_pools) = collect_active_title_pool_usage();
    DiagnosticEnvironment {
        vulkan_ready: true,
        swapchain_ready: swapchain.is_some(),
        swapchain_width: swapchain.map_or(0, |info| info.extent.width),
        swapchain_height: swapchain.map_or(0, |info| info.extent.height),
        swapchain_images: swapchain.map_or(0, |info| info.image_count),
        device_name: gpu.physical_device_name().to_owned(),
        gpu_manager_ready,
        gpu_budget_bytes: stats.map_or(0, |value| value.total_budget_bytes),
        gpu_used_bytes: stats.map_or(0, |value| value.used_bytes),
        gpu_memory_total_bytes: memory_diagnostic.total_memory_bytes,
        gpu_memory_available_bytes: memory_diagnostic.available_memory_bytes,
        gpu_memory_host_reserve_bytes: memory_diagnostic.host_reserve_bytes,
        gpu_requested_budget_bytes: memory_diagnostic.requested_budget_bytes,
        gpu_manager_detail,
        gpu_probe_complete: false,
        gpu_probe_passed: false,
        gpu_probe_detail: String::new(),
        guest_title_active: title_active,
        guest_memory_pools,
    }
}

#[cfg(target_os = "android")]
fn export_diagnostic_logs(ui: &mut DiagnosticUiModel) {
    let report = ui.export_text();
    let directory = ui.selected_export_directory().to_path_buf();
    match write_diagnostic_report(&directory, &report) {
        Ok(path) => {
            let path_text = path.to_string_lossy().into_owned();
            ui.export_succeeded(&path_text);
            eprintln!("Peanuts diagnostics exported to {path_text}");
        }
        Err(error) => ui.export_failed(&format!(
            "{error}. Grant All files access in Settings > Apps > Special app access > All files access, then choose an accessible folder.",
        )),
    }
}

#[cfg(target_os = "android")]
fn run_native_gpu_memory_probe(
    gpu: Option<&VulkanAndroidDevice>,
    initialization_detail: &str,
) -> Result<String, String> {
    let gpu = gpu.ok_or_else(|| "NO ACTIVE VULKAN DEVICE; INITIALIZATION DETAIL: ".to_owned()
        + initialization_detail)?;
    let manager = gpu.tegra_gpu_memory_manager().ok_or_else(|| {
        format!("NATIVE GPU MEMORY MANAGER IS UNAVAILABLE; INITIALIZATION DETAIL: {initialization_detail}")
    })?;
    let before = manager.stats();
    let payload = [0x50u8, 0x45, 0x41, 0x4E, 0x55, 0x54, 0x53, 0x21];
    let allocation = manager.allocate(
        DEVICE_GUEST_PAGE_BYTES,
        DEVICE_GUEST_PAGE_BYTES,
        ResourceAccess::ReadWrite,
    ).map_err(|error| format!("4 KIB VULKAN BACKING ALLOCATION FAILED: {error:?}"))?;

    let operation = (|| -> Result<(), String> {
        manager.write_cpu(allocation, 0, &payload)
            .map_err(|error| format!("MAPPED CPU WRITE FAILED: {error:?}"))?;
        manager.flush_cpu_writes(allocation, 0, payload.len() as u64)
            .map_err(|error| format!("VULKAN HOST WRITE FLUSH FAILED: {error:?}"))?;
        let readback = manager.read_cpu(allocation, 0, payload.len())
            .map_err(|error| format!("VULKAN MAPPED READBACK FAILED: {error:?}"))?;
        if readback.as_slice() != payload {
            return Err(format!("VULKAN READBACK MISMATCH: expected={payload:02x?}; actual={readback:02x?}"));
        }
        Ok(())
    })();

    let release = manager.release(allocation);
    let after = manager.stats();
    if let Err(error) = release {
        return Err(format!("GPU BUFFER PROBE CLEANUP FAILED; allocation remains registered: {error:?}; operation={operation:?}"));
    }
    if let Err(error) = operation {
        return Err(format!("{error}; probe allocation was released"));
    }
    if after.allocation_count != before.allocation_count
        || after.used_bytes != before.used_bytes
    {
        return Err(format!(
            "GPU BUFFER PROBE DID NOT RESTORE LIVE ACCOUNTING: allocations {} -> {}; used {} -> {} bytes",
            before.allocation_count,
            after.allocation_count,
            before.used_bytes,
            after.used_bytes,
        ));
    }
    let backing_pool = manager.backing_pool_stats();
    Ok(format!(
        "4 KIB VULKAN BUFFER ALLOCATED, CPU-WRITTEN, FLUSHED, READ BACK AND VERIFIED; RELEASE RESTORED LIVE ACCOUNTING; live={} bytes; budget={} bytes; cached_pool_bytes={}",
        after.used_bytes,
        after.total_budget_bytes,
        backing_pool.map_or(0, |stats| stats.allocated_bytes),
    ))
}

#[cfg(target_os = "android")]
fn run_and_record_gpu_memory_probe(
    ui: &mut DiagnosticUiModel,
    gpu: Option<&VulkanAndroidDevice>,
    initialization_detail: &str,
) {
    let started = Instant::now();
    let result = run_native_gpu_memory_probe(gpu, initialization_detail);
    let elapsed = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    ui.record_gpu_memory_probe(result, elapsed);
}

#[cfg(target_os = "android")]
#[derive(Clone, Debug)]
struct TitleLaunchSelection {
    package_path: PathBuf,
    update_package_path: Option<PathBuf>,
    prod_keys_path: PathBuf,
    title_keys_path: Option<PathBuf>,
}

#[cfg(target_os = "android")]
#[derive(Debug)]
struct TitleLaunchResult {
    success: bool,
    // Until the main loop accepts a successful result, this owns the newly
    // published session. Dropping an undelivered result must release the
    // session so Activity destruction cannot strand pool leases in the registry.
    session_handle: Option<u64>,
    detail: String,
}

#[cfg(target_os = "android")]
impl Drop for TitleLaunchResult {
    fn drop(&mut self) {
        let Some(handle) = self.session_handle.take() else {
            return;
        };
        let status = unsafe { peanuts_title_session_stop_and_release(handle) };
        if status != 0 && status != TITLE_SESSION_NOT_FOUND {
            eprintln!(
                "Unclaimed title session {handle} cleanup returned status {status}"
            );
        }
    }
}

#[cfg(target_os = "android")]
const TITLE_EXECUTION_INSTRUCTION_BUDGET: u64 = 1_000_000;
#[cfg(target_os = "android")]
const TITLE_EXECUTION_SLICE_INTERVAL: Duration = Duration::from_millis(16);

#[cfg(target_os = "android")]
#[derive(Debug)]
enum TitleExecutionEvent {
    Progress {
        slices_completed: u64,
        thread_id: u64,
        disposition: u32,
    },
    Failed {
        status: i32,
    },
    ProcessTerminated {
        process_state: u32,
        slices_completed: u64,
    },
}

#[cfg(target_os = "android")]
struct TitleExecutionWorker {
    stop_requested: Arc<AtomicBool>,
    pause_requested: Arc<AtomicBool>,
    join_handle: Option<thread::JoinHandle<()>>,
}

#[cfg(target_os = "android")]
impl TitleExecutionWorker {
    fn set_paused(&self, paused: bool) {
        self.pause_requested.store(paused, Ordering::Release);
    }

    fn stop_and_join(&mut self) {
        self.stop_requested.store(true, Ordering::Release);
        if let Some(join_handle) = self.join_handle.take() {
            if join_handle.join().is_err() {
                eprintln!("Peanuts guest CPU worker panicked while shutting down");
            }
        }
    }
}

#[cfg(target_os = "android")]
impl Drop for TitleExecutionWorker {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn is_terminal_guest_process_state(process_state: u32) -> bool {
    process_state == u32::from(GuestProcessState::Stopped as u8)
        || process_state == u32::from(GuestProcessState::Faulted as u8)
}

fn title_execution_should_pause(
    activity_resumed: bool,
    activity_focused: bool,
    swapchain_ready: bool,
) -> bool {
    !(activity_resumed && activity_focused && swapchain_ready)
}

#[cfg(target_os = "android")]
fn update_title_execution_pause(
    worker: &Option<TitleExecutionWorker>,
    activity_resumed: bool,
    activity_focused: bool,
    swapchain_ready: bool,
) {
    if let Some(worker) = worker.as_ref() {
        worker.set_paused(title_execution_should_pause(
            activity_resumed,
            activity_focused,
            swapchain_ready,
        ));
    }
}

#[cfg(target_os = "android")]
fn start_title_execution_worker(
    session_handle: u64,
    sender: &Sender<TitleExecutionEvent>,
    initially_paused: bool,
) -> Result<TitleExecutionWorker, String> {
    if session_handle == 0 {
        return Err("cannot start guest CPU execution without a title session".to_owned());
    }

    let stop_requested = Arc::new(AtomicBool::new(false));
    let pause_requested = Arc::new(AtomicBool::new(initially_paused));
    let worker_stop_requested = Arc::clone(&stop_requested);
    let worker_pause_requested = Arc::clone(&pause_requested);
    let worker_sender = sender.clone();
    let join_handle = thread::Builder::new()
        .name("peanuts-title-cpu".to_owned())
        .spawn(move || {
            let mut last_progress_report = Instant::now();
            while !worker_stop_requested.load(Ordering::Acquire) {
                if worker_pause_requested.load(Ordering::Acquire) {
                    thread::sleep(TITLE_EXECUTION_SLICE_INTERVAL);
                    continue;
                }

                let mut report = PeanutsTitleSessionStepReport::default();
                let status = unsafe {
                    peanuts_title_session_run_slice(
                        session_handle,
                        TITLE_EXECUTION_INSTRUCTION_BUDGET,
                        &mut report,
                    )
                };

                if status != 0 {
                    if !worker_stop_requested.load(Ordering::Acquire) {
                        let _ = worker_sender.send(TitleExecutionEvent::Failed { status });
                    }
                    break;
                }

                if is_terminal_guest_process_state(report.process_state) {
                    let _ = worker_sender.send(TitleExecutionEvent::ProcessTerminated {
                        process_state: report.process_state,
                        slices_completed: report.slices_completed,
                    });
                    break;
                }

                let now = Instant::now();
                if now.saturating_duration_since(last_progress_report) >= Duration::from_secs(1) {
                    let _ = worker_sender.send(TitleExecutionEvent::Progress {
                        slices_completed: report.slices_completed,
                        thread_id: report.thread_id,
                        disposition: report.disposition,
                    });
                    last_progress_report = now;
                }

                // A one-million-instruction maximum keeps every scheduler call
                // bounded. Yield between slices so input, draw draining, and
                // Vulkan fence retirement can compete for the session registry.
                thread::sleep(TITLE_EXECUTION_SLICE_INTERVAL);
            }
        })
        .map_err(|error| format!("could not start guest CPU worker: {error}"))?;

    Ok(TitleExecutionWorker {
        stop_requested,
        pause_requested,
        join_handle: Some(join_handle),
    })
}

#[cfg(target_os = "android")]
fn read_title_key_file(path: &Path, maximum_bytes: usize) -> Result<Zeroizing<Vec<u8>>, String> {
    let file = File::open(path)
        .map_err(|error| format!("OPEN KEY FILE {}: {error}", path.display()))?;
    let metadata = file.metadata()
        .map_err(|error| format!("READ KEY FILE METADATA {}: {error}", path.display()))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > maximum_bytes as u64 {
        return Err(format!(
            "KEY FILE SIZE/TYPE INVALID: {} ({} bytes; maximum {} bytes)",
            path.display(), metadata.len(), maximum_bytes,
        ));
    }
    let expected = usize::try_from(metadata.len())
        .map_err(|_| format!("KEY FILE TOO LARGE FOR HOST: {}", path.display()))?;
    let mut bytes = Zeroizing::new(Vec::new());
    bytes.try_reserve_exact(expected)
        .map_err(|_| format!("KEY FILE BUFFER ALLOCATION FAILED: {}", path.display()))?;
    file.take(maximum_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("READ KEY FILE {}: {error}", path.display()))?;
    if bytes.is_empty() || bytes.len() > maximum_bytes || bytes.len() != expected {
        return Err(format!("KEY FILE CHANGED OR EXCEEDED ITS LIMIT: {}", path.display()));
    }
    Ok(bytes)
}

#[cfg(target_os = "android")]
fn execute_authenticated_title_launch(
    selection: TitleLaunchSelection,
) -> TitleLaunchResult {
    let prod_keys = match read_title_key_file(
        &selection.prod_keys_path, MAXIMUM_PROD_KEYS_BYTES,
    ) {
        Ok(bytes) => bytes,
        Err(error) => return TitleLaunchResult {
            success: false, session_handle: None, detail: error,
        },
    };
    let title_keys = match selection.title_keys_path.as_deref() {
        Some(path) => match read_title_key_file(path, MAXIMUM_TITLE_KEYS_BYTES) {
            Ok(bytes) => Some(bytes),
            Err(error) => return TitleLaunchResult {
                success: false, session_handle: None, detail: error,
            },
        },
        None => None,
    };

    let package = match File::open(&selection.package_path) {
        Ok(file) => file,
        Err(error) => return TitleLaunchResult {
            success: false,
            session_handle: None,
            detail: format!("OPEN NSP PACKAGE {}: {error}", selection.package_path.display()),
        },
    };
    let metadata = match package.metadata() {
        Ok(metadata) if metadata.is_file() && metadata.len() >= 0x10 => metadata,
        Ok(_) => return TitleLaunchResult {
            success: false,
            session_handle: None,
            detail: "SELECTED NSP IS NOT A VALID REGULAR PACKAGE FILE".to_owned(),
        },
        Err(error) => return TitleLaunchResult {
            success: false,
            session_handle: None,
            detail: format!("READ NSP METADATA: {error}"),
        },
    };
    let package_size = metadata.len();

    let update_is_base_package = selection.update_package_path.as_deref()
        .is_some_and(|path| path == selection.package_path.as_path());
    let update_package = match selection.update_package_path.as_deref() {
        Some(_) if update_is_base_package => None,
        Some(path) => {
            let file = match File::open(path) {
                Ok(file) => file,
                Err(error) => return TitleLaunchResult {
                    success: false,
                    session_handle: None,
                    detail: format!("OPEN UPDATE NSP {}: {error}", path.display()),
                },
            };
            match file.metadata() {
                Ok(metadata) if metadata.is_file() && metadata.len() >= 0x10 => Some(file),
                Ok(metadata) => return TitleLaunchResult {
                    success: false,
                    session_handle: None,
                    detail: format!(
                        "SELECTED UPDATE NSP IS NOT A VALID REGULAR PACKAGE FILE ({} bytes)",
                        metadata.len(),
                    ),
                },
                Err(error) => return TitleLaunchResult {
                    success: false,
                    session_handle: None,
                    detail: format!("READ UPDATE NSP METADATA: {error}"),
                },
            }
        }
        None => None,
    };
    let update_package_size = if update_is_base_package {
        package_size
    } else {
        update_package.as_ref()
            .and_then(|file| file.metadata().ok())
            .map_or(0, |metadata| metadata.len())
    };

    // Refresh host headroom after key/package I/O, immediately before guest
    // memory admission. A UI-thread sample could be stale by the time this
    // worker finishes reading files and begins allocating.
    let Some(sample) = current_guest_memory_sample() else {
        return TitleLaunchResult {
            success: false,
            session_handle: None,
            detail: "CANNOT READ /PROC/MEMINFO; TITLE START DENIED".to_owned(),
        };
    };
    let plan = calculate_guest_memory_budget(sample);
    if plan.status != GuestMemoryBudgetStatus::Ready.code() {
        return TitleLaunchResult {
            success: false,
            session_handle: None,
            detail: format!(
                "TITLE START BLOCKED BY HOST MEMORY ADMISSION: status={}; available={} MiB; required reserve={} MiB",
                plan.status,
                sample.available_memory_bytes / (1024 * 1024),
                plan.host_reserve_bytes / (1024 * 1024),
            ),
        };
    }

    let owned_fd = package.into_raw_fd();
    let update_owned_fd = if update_is_base_package {
        TITLE_SESSION_UPDATE_SAME_AS_BASE_FD
    } else {
        update_package.map_or(-1, |file| file.into_raw_fd())
    };

    let mut report = PeanutsTitleSessionCreateReport::default();
    let mut memory_plan = PeanutsGuestMemoryBudgetReport::default();
    // The core takes ownership of both descriptors and closes them on every return path.
    let status = unsafe {
        peanuts_title_session_create_from_base_and_update_pfs0_owned_fds_with_memory_sample(
            owned_fd,
            update_owned_fd,
            prod_keys.as_ptr(),
            prod_keys.len(),
            title_keys.as_ref().map_or(core::ptr::null(), |bytes| bytes.as_ptr()),
            title_keys.as_ref().map_or(0, |bytes| bytes.len()),
            sample.total_memory_bytes,
            sample.available_memory_bytes,
            sample.memory_threshold_bytes,
            sample.low_memory as u32,
            sample.low_ram_device as u32,
            &mut report,
            &mut memory_plan,
        )
    };
    if status != 0 || report.session_handle == 0 {
        let loader_detail = take_last_title_session_load_error()
            .unwrap_or_else(|| "DETAILED LOADER DIAGNOSTIC UNAVAILABLE".to_owned());
        return TitleLaunchResult {
            success: false,
            session_handle: None,
            detail: format!(
                "AUTHENTICATED NSP LOAD FAILED: status={status}; memory_status={}; base_package={} MiB; update_package={} MiB; admitted_guest={} MiB; loader_detail={loader_detail}",
                memory_plan.status,
                package_size / (1024 * 1024),
                update_package_size / (1024 * 1024),
                memory_plan.guest_memory_budget_bytes / (1024 * 1024),
            ),
        };
    }

    let key_candidate_detail = if report.flags & TITLE_SESSION_CREATE_FLAG_TICKET_KEY_CANDIDATE_USED != 0 {
        "; ticket=signature-invalid/key-candidate-used-after-NCA-integrity-verification"
    } else {
        "; ticket=authenticated-or-explicit-title-key"
    };
    TitleLaunchResult {
        success: true,
        session_handle: Some(report.session_handle),
        detail: format!(
            "AUTHENTICATED TITLE SESSION LOADED: program_id=0x{:016X}; entry=0x{:016X}; guest_budget={} MiB{}",
            report.program_id,
            report.entry_point,
            report.guest_memory_budget_bytes / (1024 * 1024),
            key_candidate_detail,
        ),
    }
}

#[cfg(target_os = "android")]
fn start_authenticated_title_worker(
    ui: &mut DiagnosticUiModel,
    sender: &Sender<TitleLaunchResult>,
) {
    if ui.title_launch_pending() {
        ui.title_launch_notice("TITLE AUTHENTICATION IS ALREADY IN PROGRESS");
        return;
    }
    if active_title_session_handle().is_some() {
        ui.title_launch_notice("STOP THE ACTIVE TITLE BEFORE STARTING ANOTHER");
        return;
    }
    if !ui.title_can_start() {
        ui.title_launch_finished(false, "SELECT AN NSP AND PROD.KEYS BEFORE STARTING");
        return;
    }
    let Some(package_path) = ui.selected_title_package().map(Path::to_path_buf) else {
        ui.title_launch_finished(false, "NO NSP PACKAGE SELECTED");
        return;
    };
    let update_package_path = ui.selected_update_package().map(Path::to_path_buf);
    let Some(prod_keys_path) = ui.selected_prod_keys().map(Path::to_path_buf) else {
        ui.title_launch_finished(false, "NO PROD.KEYS FILE SELECTED");
        return;
    };
    let title_keys_path = ui.selected_title_keys().map(Path::to_path_buf);
    let selection = TitleLaunchSelection {
        package_path,
        update_package_path,
        prod_keys_path,
        title_keys_path,
    };
    let sender = sender.clone();
    ui.title_launch_started();
    let spawn = thread::Builder::new()
        .name("peanuts-title-loader".to_owned())
        .spawn(move || {
            let result = execute_authenticated_title_launch(selection);
            if let Err(error) = sender.send(result) {
                // SendError owns the undelivered result. Its Drop implementation
                // releases any session handle that was not accepted by android_main.
                drop(error.0);
            }
        });
    if let Err(error) = spawn {
        ui.title_launch_finished(false, &format!("TITLE WORKER START FAILED: {error}"));
    }
}

#[cfg(target_os = "android")]
fn stop_authenticated_title(
    ui: &mut DiagnosticUiModel,
    active_window: &mut Option<ActiveVulkanWindow>,
    execution_worker: &mut Option<TitleExecutionWorker>,
) {
    // Stop guest instruction submission before checking GPU fences. Once this
    // joins, no later guest slice can enqueue work behind the retirement check.
    if let Some(mut worker) = execution_worker.take() {
        worker.stop_and_join();
    }
    let Some(session_handle) = active_title_session_handle() else {
        ui.title_launch_finished(false, "NO ACTIVE TITLE SESSION TO STOP");
        return;
    };
    if let Some(active) = active_window.as_mut() {
        let mut backend = AndroidTitleSessionDrawBackend;
        let outcome = finish_active_frame(active, &mut backend);
        let fence_safe = matches!(
            &outcome,
            FrameRetireOutcome::Idle | FrameRetireOutcome::Completed { .. },
        ) && !active.frame_coordinator.has_in_flight()
            && active.pending_gpu_memory_submission_serial.is_none()
            && active.in_flight_gpu_memory_submission_serial.is_none();
        if !fence_safe {
            log_retire_outcome(outcome);
            ui.title_launch_finished(
                false,
                "STOP REFUSED: VULKAN FENCE OR RESOURCE RETIREMENT IS NOT CONFIRMED",
            );
            return;
        }
        reconcile_guest_gpu_cache_session(active, None);
    }

    let status = unsafe { peanuts_title_session_stop_and_release(session_handle) };
    if status == 0 {
        ui.title_session_stopped("TITLE SESSION STOPPED; GUEST POOL LEASES RELEASED");
        if let Some(active) = active_window.as_ref() {
            ui.update_environment(collect_diagnostic_environment(
                &active._gpu, &active.gpu_memory_diagnostic,
            ));
        } else {
            let mut environment = ui.environment().clone();
            environment.guest_title_active = false;
            environment.guest_memory_pools = None;
            ui.update_environment(environment);
        }
    } else {
        ui.title_launch_finished(
            false,
            &format!("TITLE STOP/RELEASE FAILED: status={status}; SESSION RETAINED"),
        );
    }
}

#[cfg(target_os = "android")]
fn dispatch_diagnostic_ui_action(
    action: DiagnosticUiAction,
    ui: &mut DiagnosticUiModel,
    active_window: &mut Option<ActiveVulkanWindow>,
    title_launch_sender: &Sender<TitleLaunchResult>,
    execution_worker: &mut Option<TitleExecutionWorker>,
) -> InputStatus {
    match action {
        DiagnosticUiAction::None => InputStatus::Unhandled,
        DiagnosticUiAction::RunAllTests => {
            ui.push_log(DiagnosticLogLevel::Info, "USER STARTED ALL ON-DEVICE DIAGNOSTICS");
            if let Some(active) = active_window.as_ref() {
                ui.update_environment(collect_diagnostic_environment(
                    &active._gpu,
                    &active.gpu_memory_diagnostic,
                ));
            } else {
                refresh_diagnostic_title_pool_snapshot(ui);
            }
            ui.run_all_tests();
            let gpu = active_window.as_ref().map(|active| &active._gpu);
            let detail = active_window.as_ref()
                .map_or("VULKAN DEVICE HAS NOT BEEN INITIALIZED", |active| {
                    active.gpu_memory_diagnostic.detail.as_str()
                });
            run_and_record_gpu_memory_probe(ui, gpu, detail);
            InputStatus::Handled
        }
        DiagnosticUiAction::RunTest(id) => {
            ui.push_log(DiagnosticLogLevel::Info, "USER STARTED ONE ON-DEVICE DIAGNOSTIC");
            if id == "guest-gpu-memory" {
                if let Some(active) = active_window.as_ref() {
                    ui.update_environment(collect_diagnostic_environment(
                        &active._gpu,
                        &active.gpu_memory_diagnostic,
                    ));
                } else {
                    refresh_diagnostic_title_pool_snapshot(ui);
                }
                let gpu = active_window.as_ref().map(|active| &active._gpu);
                let detail = active_window.as_ref()
                    .map_or("VULKAN DEVICE HAS NOT BEEN INITIALIZED", |active| {
                        active.gpu_memory_diagnostic.detail.as_str()
                    });
                run_and_record_gpu_memory_probe(ui, gpu, detail);
            } else if id == "active-title-pools" {
                if let Some(active) = active_window.as_ref() {
                    ui.update_environment(collect_diagnostic_environment(
                        &active._gpu,
                        &active.gpu_memory_diagnostic,
                    ));
                }
                ui.run_test(id);
            } else {
                ui.run_test(id);
            }
            InputStatus::Handled
        }
        DiagnosticUiAction::OpenFolderPicker => {
            ui.open_folder_picker();
            InputStatus::Handled
        }
        DiagnosticUiAction::SaveLogsToFolder => {
            export_diagnostic_logs(ui);
            InputStatus::Handled
        }
        DiagnosticUiAction::CancelFolderPicker | DiagnosticUiAction::CancelTitlePicker => {
            InputStatus::Handled
        }
        DiagnosticUiAction::OpenTitlePicker => {
            if active_title_session_handle().is_some() || ui.title_launch_pending() {
                ui.title_launch_notice("STOP OR WAIT FOR THE CURRENT TITLE BEFORE SELECTING ANOTHER");
            } else {
                ui.open_title_picker();
            }
            InputStatus::Handled
        }
        DiagnosticUiAction::SkipTitleKeys => InputStatus::Handled,
        DiagnosticUiAction::StartTitle => {
            start_authenticated_title_worker(ui, title_launch_sender);
            InputStatus::Handled
        }
        DiagnosticUiAction::StopTitle => {
            stop_authenticated_title(ui, active_window, execution_worker);
            InputStatus::Handled
        }
        DiagnosticUiAction::ClearLogs => {
            ui.clear_logs();
            InputStatus::Handled
        }
    }
}

#[cfg(target_os = "android")]
fn handle_diagnostic_ui_input(
    input: &InputEvent<'_>,
    ui: &mut DiagnosticUiModel,
    active_window: &mut Option<ActiveVulkanWindow>,
    title_launch_sender: &Sender<TitleLaunchResult>,
    execution_worker: &mut Option<TitleExecutionWorker>,
    surface_width: u32,
    surface_height: u32,
) -> InputStatus {
    let InputEvent::MotionEvent(motion) = input else {
        return InputStatus::Unhandled;
    };
    if !motion.source().is_pointer_class()
        || !matches!(motion.action(), MotionAction::Up | MotionAction::PointerUp)
        || surface_width == 0 || surface_height == 0
    {
        return InputStatus::Unhandled;
    }
    let pointer_index = motion.pointer_index();
    let Some(pointer) = motion.pointers().nth(pointer_index) else {
        return InputStatus::Unhandled;
    };
    let previous_revision = ui.revision();
    let action = ui.handle_touch(pointer.x(), pointer.y(), surface_width, surface_height);
    let action_status = dispatch_diagnostic_ui_action(
        action, ui, active_window, title_launch_sender, execution_worker,
    );
    if ui.revision() != previous_revision && action_status == InputStatus::Unhandled {
        InputStatus::Handled
    } else {
        action_status
    }
}

#[cfg(target_os = "android")]
fn shutdown_active_window(active_vulkan_window: &mut Option<ActiveVulkanWindow>) {
    if let Some(active) = active_vulkan_window.as_mut() {
        let mut backend = AndroidTitleSessionDrawBackend;
        let outcome = finish_active_frame(active, &mut backend);
        log_retire_outcome(outcome);
    }
    drop(active_vulkan_window.take());
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    // Android only buffers X/Y axes by default. Opt into the conventional
    // right-stick and trigger axes used by game controllers.
    app.enable_motion_axis(Axis::Z);
    app.enable_motion_axis(Axis::Rz);
    app.enable_motion_axis(Axis::Ltrigger);
    app.enable_motion_axis(Axis::Rtrigger);

    let mut diagnostic_ui = DiagnosticUiModel::default();
    let (title_launch_sender, title_launch_receiver) = mpsc::channel::<TitleLaunchResult>();
    let (title_execution_sender, title_execution_receiver) = mpsc::channel::<TitleExecutionEvent>();
    let mut active_title_execution_worker: Option<TitleExecutionWorker> = None;
    let mut activity_resumed = false;
    let mut activity_focused = false;
    diagnostic_ui.push_log(DiagnosticLogLevel::Info, "RUST NATIVE DIAGNOSTIC UI STARTED");
    let mut destroy_requested = false;
    let mut native_window_available = app.native_window().is_some();
    let mut input_events_seen = 0_u64;
    let mut active_vulkan_window: Option<ActiveVulkanWindow> = None;
    let mut frame_pacer = FramePacer::default();
    let mut last_memory_policy_update: Option<Instant> = None;
    let memory_policy_interval = Duration::from_secs(5);
    let mut last_diagnostic_environment_update: Option<Instant> = None;
    let diagnostic_environment_interval = Duration::from_secs(1);
    // The GPU manager watermark advances only after the associated Vulkan
    // fence is confirmed and the guest submission is retired.
    let mut last_reported_completed_gpu_submission_serial: Option<u64> = None;

    while !destroy_requested {
        let event_wait = frame_pacer.wait_duration(
            Instant::now(),
            Duration::from_millis(8),
        );
        app.poll_events(Some(event_wait), |event| {
            match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    shutdown_active_window(&mut active_vulkan_window);
                    last_reported_completed_gpu_submission_serial = None;
                    diagnostic_ui.reset_gpu_memory_probe();
                    native_window_available = app.native_window().is_some();
                    if let Some(window) = app.native_window() {
                        // SAFETY: window is an acquired NativeWindow retained in ActiveVulkanWindow.
                        match unsafe { VulkanAndroidDevice::create(window.ptr().cast()) } {
                            Ok(mut gpu) => {
                                // Record the memory-policy decision and exact Vulkan
                                // backend error instead of reporting only "unavailable".
                                let gpu_memory_diagnostic =
                                    initialize_native_gpu_memory_manager(&mut gpu);
                                let gpu_log_level = if gpu_memory_diagnostic.manager_ready {
                                    DiagnosticLogLevel::Info
                                } else {
                                    DiagnosticLogLevel::Error
                                };
                                diagnostic_ui.push_log(
                                    gpu_log_level,
                                    &gpu_memory_diagnostic.detail,
                                );
                                eprintln!("{}", gpu_memory_diagnostic.detail);
                                // These expensive Vulkan ownership/compute checks
                                // are opt-in diagnostics, never part of a normal
                                // game startup or Activity resume.
                                #[cfg(feature = "bringup-diagnostics")]
                                if !GPU_MEMORY_DIAGNOSTIC_RAN.swap(true, Ordering::AcqRel) {
                                    if let Err(error) = smoke_test_tegra_gpu_memory_ownership(&gpu) {
                                        eprintln!(
                                            "Peanuts Rust Tegra GPU backing/VA lifecycle smoke failed: {error}"
                                        );
                                        GPU_MEMORY_DIAGNOSTIC_RAN.store(false, Ordering::Release);
                                    }
                                }
                                #[cfg(feature = "bringup-diagnostics")]
                                if !SM53_BATCH_DIAGNOSTIC_RAN.swap(true, Ordering::AcqRel) {
                                    if let Err(error) = smoke_test_sm53_fadd_batched_compute(&gpu)
                                        .map(|summary| {
                                            eprintln!(
                                                "Peanuts Rust persistent SM53 executor passed: {} batches, {} lanes, {} workgroups, peak in-flight {}, R3 first=0x{:08x}, last=0x{:08x}",
                                                summary.batches_submitted,
                                                summary.lane_count,
                                                summary.workgroup_count_x,
                                                summary.peak_in_flight,
                                                summary.first_lane_r3_bits,
                                                summary.last_lane_r3_bits
                                            );
                                        })
                                    {
                                        eprintln!(
                                            "Peanuts Rust SM53 batched Vulkan dispatch failed: {error}"
                                        );
                                        SM53_BATCH_DIAGNOSTIC_RAN.store(false, Ordering::Release);
                                    }
                                }
                                let width = window.width().max(0) as u32;
                                let height = window.height().max(0) as u32;
                                match gpu.create_or_resize_swapchain(width, height) {
                                    Ok(swapchain) => {
                                        eprintln!(
                                            "Peanuts Vulkan initialized: {}; swapchain {}x{} with {} images",
                                            gpu.physical_device_name(),
                                            swapchain.extent.width,
                                            swapchain.extent.height,
                                            swapchain.image_count
                                        );
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan swapchain initialization failed: {error:?}");
                                    }
                                }
                                #[cfg(feature = "bringup-diagnostics")]
                                let graphics_limits = gpu.graphics_device_limits();
                                diagnostic_ui.update_environment(collect_diagnostic_environment(
                                    &gpu,
                                    &gpu_memory_diagnostic,
                                ));
                                diagnostic_ui.push_log(
                                    DiagnosticLogLevel::Info,
                                    &format!(
                                        "VULKAN READY: {} / SWAPCHAIN {}X{}",
                                        gpu.physical_device_name(),
                                        gpu.swapchain_info().map_or(0, |info| info.extent.width),
                                        gpu.swapchain_info().map_or(0, |info| info.extent.height),
                                    ),
                                );
                                let diagnostic_ui_batch = match diagnostic_ui.build_draw_batch() {
                                    Ok(batch) => Some(batch),
                                    Err(error) => {
                                        diagnostic_ui.push_log(
                                            DiagnosticLogLevel::Error,
                                            &format!("DIAGNOSTICS UI BUILD FAILED: {error:?}"),
                                        );
                                        None
                                    }
                                };
                                #[cfg(feature = "bringup-diagnostics")]
                                let bringup_batch = {
                                    let result = MaxwellBringupTriangleFixture::try_new()
                                        .map_err(|error| format!("{error:?}"))
                                        .and_then(|fixture| {
                                            fixture.decode_and_stage(&graphics_limits)
                                                .map_err(|error| error.to_string())
                                        });
                                    match result {
                                        Ok(batch) => Some(batch),
                                        Err(error) => {
                                            eprintln!("Peanuts optional Maxwell diagnostic fixture unavailable: {error}");
                                            None
                                        }
                                    }
                                };
                                #[cfg(not(feature = "bringup-diagnostics"))]
                                let bringup_batch: Option<StagedGraphicsDrawBatch> = None;
                                let initial_upload = diagnostic_ui_batch
                                    .as_ref()
                                    .map_or(4096, |batch| batch.staging_bytes.len() as u64)
                                    .max(bringup_batch.as_ref()
                                        .map_or(4096, |batch| batch.staging_bytes.len() as u64));
                                let graphics_executor = match gpu.create_graphics_draw_executor(initial_upload) {
                                    Ok(executor) => Some(executor),
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan graphics executor init failed: {error:?}");
                                        None
                                    }
                                };
                                // Keep the device/window pair alive even when initial
                                // swapchain negotiation fails; a later resize may retry.
                                active_vulkan_window = Some(ActiveVulkanWindow {
                                    frame_coordinator: LiveTitleFrameCoordinator::new(),
                                    graphics_executor,
                                    bringup_batch,
                                    diagnostic_ui_batch,
                                    diagnostic_ui_revision: diagnostic_ui.revision(),
                                    gpu_memory_diagnostic,
                                    guest_buffer_upload_cache: GuestGpuUploadCache::default(),
                                    next_gpu_memory_submission_serial: 1,
                                    pending_gpu_memory_submission_serial: None,
                                    pending_gpu_memory_session_handle: None,
                                    in_flight_gpu_memory_submission_serial: None,
                                    _gpu: gpu,
                                    _window: window,
                                });
                            }
                            Err(error) => {
                                eprintln!("Peanuts Vulkan initialization failed: {error:?}");
                            }
                        }
                    }
                }
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                    // Stop guest execution before destroying its presentation
                    // target; otherwise an off-screen title could accumulate
                    // an unbounded queue of guest GPU submissions.
                    update_title_execution_pause(
                        &active_title_execution_worker,
                        activity_resumed,
                        activity_focused,
                        false,
                    );
                    // Release held controller/touch state so a suspended
                    // activity cannot leave buttons stuck in the guest.
                    if let Some(session) = active_title_session_handle() {
                        let _ = reset_title_hid_input(session);
                    }
                    // Retire/cancel pending live submissions and destroy
                    // swapchain/surface/device before the Activity releases the window.
                    shutdown_active_window(&mut active_vulkan_window);
                    native_window_available = false;
                }
                PollEvent::Main(MainEvent::WindowResized { .. }) => {
                    let resize_error = active_vulkan_window.as_mut().and_then(|active| {
                        let width = active._window.width().max(0) as u32;
                        let height = active._window.height().max(0) as u32;
                        // A zero-sized surface can occur while the Activity is
                        // minimized. Keep the previous swapchain and retry on
                        // the next nonzero resize instead of destroying the device.
                        if width == 0 || height == 0 {
                            return None;
                        }
                        let mut backend = AndroidTitleSessionDrawBackend;
                        log_retire_outcome(retire_active_frame(active, &mut backend));
                        let err = active
                            ._gpu
                            .create_or_resize_swapchain(width, height)
                            .err()
                            .map(|error| format!("{error:?}"));
                        // create_or_resize_swapchain calls device_wait_idle before replacing
                        // or dropping the old render pass; clear stale pipelines only once idle.
                        if err.is_none() || active._gpu.swapchain_info().is_none() {
                            if let Some(executor) = active.graphics_executor.as_mut() {
                                executor.clear_pipelines();
                            }
                        }
                        err
                    });
                    if let Some(error) = resize_error {
                        eprintln!("Peanuts Vulkan swapchain resize failed: {error}");
                    }
                }
                PollEvent::Main(MainEvent::InputAvailable) => {
                    let input_session = active_title_session_handle();
                    let (touch_width, touch_height) = app.native_window().map_or(
                        (0, 0),
                        |window| (
                            window.width().max(0) as u32,
                            window.height().max(0) as u32,
                        ),
                    );
                    if let Ok(mut input_events) = app.input_events_iter() {
                        while input_events.next(|input| {
                            input_events_seen = input_events_seen.saturating_add(1);
                            let ui_status = handle_diagnostic_ui_input(
                                input,
                                &mut diagnostic_ui,
                                &mut active_vulkan_window,
                                &title_launch_sender,
                                &mut active_title_execution_worker,
                                touch_width,
                                touch_height,
                            );
                            if ui_status == InputStatus::Handled {
                                return ui_status;
                            }
                            handle_android_input_event(
                                input,
                                input_session,
                                touch_width,
                                touch_height,
                            )
                        }) {}
                    }
                }
                PollEvent::Main(MainEvent::LostFocus) => {
                    activity_focused = false;
                    if let Some(session) = active_title_session_handle() {
                        let _ = reset_title_hid_input(session);
                    }
                    update_title_execution_pause(
                        &active_title_execution_worker,
                        activity_resumed,
                        activity_focused,
                        active_vulkan_window.as_ref().is_some_and(|active| {
                            active._gpu.swapchain_info().is_some()
                        }),
                    );
                }
                PollEvent::Main(MainEvent::GainedFocus) => {
                    activity_focused = true;
                    update_title_execution_pause(
                        &active_title_execution_worker,
                        activity_resumed,
                        activity_focused,
                        active_vulkan_window.as_ref().is_some_and(|active| {
                            active._gpu.swapchain_info().is_some()
                        }),
                    );
                }
                PollEvent::Main(MainEvent::Pause | MainEvent::Stop) => {
                    activity_resumed = false;
                    if let Some(session) = active_title_session_handle() {
                        let _ = reset_title_hid_input(session);
                    }
                    update_title_execution_pause(
                        &active_title_execution_worker,
                        activity_resumed,
                        activity_focused,
                        active_vulkan_window.as_ref().is_some_and(|active| {
                            active._gpu.swapchain_info().is_some()
                        }),
                    );
                }
                PollEvent::Main(MainEvent::Resume { .. }) => {
                    activity_resumed = true;
                    update_title_execution_pause(
                        &active_title_execution_worker,
                        activity_resumed,
                        activity_focused,
                        active_vulkan_window.as_ref().is_some_and(|active| {
                            active._gpu.swapchain_info().is_some()
                        }),
                    );
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    if let Some(session) = active_title_session_handle() {
                        let _ = reset_title_hid_input(session);
                        // Confirm fence retirement and release live pool leases
                        // before the NativeActivity process is torn down.
                        stop_authenticated_title(
                            &mut diagnostic_ui,
                            &mut active_vulkan_window,
                            &mut active_title_execution_worker,
                        );
                    }
                    shutdown_active_window(&mut active_vulkan_window);
                    destroy_requested = true;
                }
                PollEvent::Wake | PollEvent::Timeout => {}
                _ => {}
            }
        });

        if destroy_requested {
            break;
        }

        update_title_execution_pause(
            &active_title_execution_worker,
            activity_resumed,
            activity_focused,
            active_vulkan_window.as_ref().is_some_and(|active| {
                active._gpu.swapchain_info().is_some()
            }),
        );

        while let Ok(mut result) = title_launch_receiver.try_recv() {
            // Taking the handle transfers ownership from the queued result to
            // the live Activity. If this loop is skipped during destruction,
            // dropping the queued result instead releases the session.
            let accepted_handle = if result.success {
                result.session_handle.take()
            } else {
                None
            };
            let accepted_session = accepted_handle.is_some();
            let detail = if result.success && !accepted_session {
                "TITLE WORKER REPORTED SUCCESS WITHOUT A SESSION HANDLE"
            } else {
                result.detail.as_str()
            };
            diagnostic_ui.title_launch_finished(accepted_session, detail);
            if let Some(session_handle) = accepted_handle {
                let mut environment = diagnostic_ui.environment().clone();
                environment.guest_title_active = true;
                diagnostic_ui.update_environment(environment);

                // A previous worker may have exited after a guest fault. Join
                // it before installing the worker for this newly accepted title.
                if let Some(mut previous) = active_title_execution_worker.take() {
                    previous.stop_and_join();
                }
                let initially_paused = title_execution_should_pause(
                    activity_resumed,
                    activity_focused,
                    active_vulkan_window.as_ref().is_some_and(|active| {
                        active._gpu.swapchain_info().is_some()
                    }),
                );
                match start_title_execution_worker(
                    session_handle,
                    &title_execution_sender,
                    initially_paused,
                ) {
                    Ok(worker) => {
                        active_title_execution_worker = Some(worker);
                        diagnostic_ui.push_log(
                            DiagnosticLogLevel::Info,
                            "GUEST CPU SCHEDULER STARTED: bounded 1,000,000-instruction slices on a dedicated Rust worker",
                        );
                    }
                    Err(error) => {
                        diagnostic_ui.push_log(
                            DiagnosticLogLevel::Error,
                            &format!("AUTHENTICATED TITLE SESSION IS LOADED BUT CPU EXECUTION DID NOT START: {error}"),
                        );
                    }
                }
            }
        }

        while let Ok(event) = title_execution_receiver.try_recv() {
            match event {
                TitleExecutionEvent::Progress {
                    slices_completed,
                    thread_id,
                    disposition,
                } => {
                    diagnostic_ui.push_log(
                        DiagnosticLogLevel::Info,
                        &format!(
                            "GUEST CPU SCHEDULER RUNNING: slices={slices_completed}; last_thread={thread_id}; disposition={disposition}",
                        ),
                    );
                }
                TitleExecutionEvent::Failed { status } => {
                    diagnostic_ui.push_log(
                        DiagnosticLogLevel::Error,
                        &format!(
                            "GUEST CPU SCHEDULER STOPPED: title-session slice failed with status={status}; session retained for Stop Title",
                        ),
                    );
                }
                TitleExecutionEvent::ProcessTerminated {
                    process_state,
                    slices_completed,
                } => {
                    let level = if process_state == u32::from(GuestProcessState::Faulted as u8) {
                        DiagnosticLogLevel::Error
                    } else {
                        DiagnosticLogLevel::Info
                    };
                    diagnostic_ui.push_log(
                        level,
                        &format!(
                            "GUEST PROCESS TERMINATED: state={process_state}; slices={slices_completed}; title session retained for explicit cleanup",
                        ),
                    );
                }
            }
        }

        let environment_now = Instant::now();
        if last_diagnostic_environment_update.is_none_or(|last| {
            environment_now.saturating_duration_since(last) >= diagnostic_environment_interval
        }) {
            if let Some(active) = active_vulkan_window.as_ref() {
                let environment = collect_diagnostic_environment(
                    &active._gpu,
                    &active.gpu_memory_diagnostic,
                );
                if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
                    let stats = manager.stats();
                    let previous = last_reported_completed_gpu_submission_serial
                        .replace(stats.completed_submission_serial)
                        .unwrap_or(0);
                    if stats.completed_submission_serial > previous {
                        let message = format!(
                            "GUEST VULKAN DRAW FENCE COMPLETED: serial={}; prepared_submissions={}; tracked_resource_refs={}",
                            stats.completed_submission_serial,
                            stats.prepared_submission_count,
                            stats.submitted_resource_references,
                        );
                        diagnostic_ui.push_log(DiagnosticLogLevel::Info, &message);
                    }
                } else {
                    last_reported_completed_gpu_submission_serial = None;
                }
                diagnostic_ui.update_environment(environment);
            } else {
                last_reported_completed_gpu_submission_serial = None;
            }
            last_diagnostic_environment_update = Some(environment_now);
        }

        // Refresh the process-owned guest backing ceiling after memory pressure
        // samples. Trimming the small recycle cache is serialized with guest
        // execution; already committed or GPU-pinned pages are never evicted.
        let now = Instant::now();
        let memory_policy_due = last_memory_policy_update.is_none_or(|previous| {
            now.saturating_duration_since(previous) >= memory_policy_interval
        });
        if memory_policy_due {
            // Reuse one host observation for both CPU and native GPU backing so
            // the two admission limits always derive from the same aggregate plan.
            // An unreadable procfs sample is treated as invalid, not as
            // permission to keep allocating against stale headroom.
            let memory_sample = current_guest_memory_sample().unwrap_or_default();
            if let Some(session_handle) = active_title_session_handle() {
                match apply_title_memory_pressure_sample(session_handle, memory_sample) {
                    Ok((status, released, previous, requested, applied, committed)) => {
                        if status != GuestMemoryBudgetStatus::Ready.code()
                            || previous != applied
                            || released != 0
                        {
                            eprintln!(
                                "Peanuts guest memory pressure update: status={status}, released={} KiB, backing={} -> {} KiB, requested={} KiB, committed={} KiB",
                                released / 1024,
                                previous / 1024,
                                applied / 1024,
                                requested / 1024,
                                committed / 1024,
                            );
                        }
                    }
                    Err(error) => {
                        eprintln!("Peanuts guest memory pressure update failed: {error}");
                    }
                }
            }

            // Keep all displayed GPU memory values tied to this same fresh
            // Android sample. The old UI mixed a live manager limit with the
            // original startup request, which produced contradictory reports.
            let requested_gpu_budget = guest_gpu_budget_from_sample(memory_sample).unwrap_or(0);
            if let Some(active) = active_vulkan_window.as_mut() {
                let previous_gpu_budget = active._gpu.tegra_gpu_memory_manager()
                    .map(|manager| manager.total_budget_bytes());
                if previous_gpu_budget.is_none() && requested_gpu_budget > 0 {
                    let page_count = requested_gpu_budget / DEVICE_GUEST_PAGE_BYTES;
                    match active._gpu.create_owned_tegra_gpu_memory_manager(
                        0x4000_0000,
                        DEVICE_GUEST_PAGE_BYTES as u32,
                        page_count,
                        requested_gpu_budget,
                    ) {
                        Ok(()) => {
                            diagnostic_ui.push_log(
                                DiagnosticLogLevel::Info,
                                "NATIVE GPU MEMORY MANAGER RECOVERED AFTER HOST HEADROOM BECAME AVAILABLE",
                            );
                        }
                        Err(error) => {
                            let message = format!(
                                "NATIVE GPU MEMORY MANAGER RETRY FAILED: {error:?}; requested={} MiB",
                                requested_gpu_budget / (1024 * 1024),
                            );
                            diagnostic_ui.push_log(DiagnosticLogLevel::Error, &message);
                            active.gpu_memory_diagnostic.detail = message;
                        }
                    }
                }
                let previous_gpu_budget = active._gpu.tegra_gpu_memory_manager()
                    .map(|manager| manager.total_budget_bytes());
                if let Some(previous) = previous_gpu_budget {
                    if previous != requested_gpu_budget {
                        if let Some(updated) = active._gpu
                            .set_tegra_gpu_memory_budget_limit(requested_gpu_budget)
                        {
                            let message = format!(
                                "GPU MEMORY BUDGET REFRESHED: {} -> {} MiB; live={} MiB / {} MiB{}",
                                previous / (1024 * 1024),
                                updated.total_budget_bytes / (1024 * 1024),
                                updated.used_bytes / (1024 * 1024),
                                updated.budget_bytes / (1024 * 1024),
                                if updated.used_bytes > updated.budget_bytes { " (retained live allocations exceed new limit)" } else { "" },
                            );
                            diagnostic_ui.push_log(DiagnosticLogLevel::Info, &message);
                            eprintln!("Peanuts {message}");
                        }
                    }
                }

                let mut current = refresh_gpu_memory_budget_diagnostic(
                    &active.gpu_memory_diagnostic,
                    memory_sample,
                );
                let manager_stats = active._gpu.tegra_gpu_memory_manager()
                    .map(|manager| manager.stats());
                current.manager_ready = manager_stats.is_some();
                if let Some(stats) = manager_stats {
                    current.requested_budget_bytes = stats.total_budget_bytes;
                    let current_sample_detail =
                        guest_gpu_budget_diagnostic_from_sample(memory_sample).detail;
                    current.detail = format!(
                        "{}; native Vulkan-backed manager active; budget={} MiB; live={} MiB; allocatable={} MiB",
                        current_sample_detail,
                        stats.total_budget_bytes / (1024 * 1024),
                        stats.used_bytes / (1024 * 1024),
                        stats.budget_bytes / (1024 * 1024),
                    );
                }
                active.gpu_memory_diagnostic = current;
            }
            last_memory_policy_update = Some(now);
        }

        if !frame_pacer.should_render(Instant::now()) {
            continue;
        }

        // Android event polling remains responsive, but rendering is paced at
        // 60 FPS by default (or 30 FPS when the title policy selects it). On
        // the 120 Hz Phone (3a) display, 60 FPS uses every second refresh and
        // avoids the previous ~120 FPS render loop while preserving FIFO vsync.
        if let Some(active) = active_vulkan_window.as_mut() {
            if active._gpu.swapchain_info().is_some() {
                if active.diagnostic_ui_revision != diagnostic_ui.revision() {
                    match diagnostic_ui.build_draw_batch() {
                        Ok(batch) => {
                            active.diagnostic_ui_batch = Some(batch);
                            active.diagnostic_ui_revision = diagnostic_ui.revision();
                        }
                        Err(error) => {
                            diagnostic_ui.push_log(
                                DiagnosticLogLevel::Error,
                                &format!("DIAGNOSTICS UI FRAME BUILD FAILED: {error:?}"),
                            );
                            active.diagnostic_ui_batch = None;
                            active.diagnostic_ui_revision = diagnostic_ui.revision();
                        }
                    }
                }
                let clear = [0.012, 0.020, 0.035, 1.0];
                let mut backend = AndroidTitleSessionDrawBackend;
                        log_retire_outcome(retire_active_frame(active, &mut backend));
                reconcile_guest_gpu_cache_session(active, active_title_session_handle());
                let graphics_limits = active._gpu.graphics_device_limits();
                let mut need_recreate = false;
                let mut live_stage_failed = false;
                let live_present = match active
                    .frame_coordinator
                    .prepare_next_batch(&graphics_limits, &mut backend)
                {
                    Ok(Some(live_batch)) => {
                        // Detach the staged batch from the coordinator borrow so
                        // the shell can safely update native GPU pins/cache state.
                        let live_batch = live_batch.clone();
                        if active.in_flight_gpu_memory_submission_serial.is_some()
                            || active.frame_coordinator.has_in_flight()
                        {
                            eprintln!("Peanuts guest GPU submission remains pinned after an unretired fence; live draws are paused");
                            Some(None)
                        } else {
                            match prepare_native_gpu_submission(active, &live_batch) {
                                Ok(native_bindings) => {
                                    let result = match active.graphics_executor.as_mut() {
                                        Some(executor) => Some(
                                            active._gpu.present_graphics_draws_with_native_buffers_tracked(
                                                clear, executor, &live_batch, &native_bindings,
                                            )
                                        ),
                                        None if live_batch.draws.is_empty() => {
                                            Some(active._gpu.present_clear_frame_tracked(clear))
                                        }
                                        None => None,
                                    };
                                    Some(result)
                                }
                                Err(error) => {
                                    eprintln!("Peanuts native guest GPU preparation rejected the draw batch: {error}");
                                    Some(None)
                                }
                            }
                        }
                    }
                    Ok(None) => None,
                    Err(error) => {
                        eprintln!("Peanuts live Maxwell draw stage failed: {error:?}");
                        live_stage_failed = true;
                        None
                    }
                };
                if let Some(tracked_opt) = live_present {
                    match tracked_opt {
                        Some(Ok(outcome)) => {
                            let retry = !outcome.submitted
                                && matches!(
                                    outcome.status,
                                    SwapchainPresentStatus::OutOfDate
                                        | SwapchainPresentStatus::Suboptimal
                                );
                            settle_native_gpu_submission(active, outcome.submitted, retry);
                            if let Err(error) = active
                                .frame_coordinator
                                .record_present_result(outcome.submitted, retry, &mut backend)
                            {
                                eprintln!("Peanuts frame coordinator error: {error:?}");
                            }
                            if matches!(
                                outcome.status,
                                SwapchainPresentStatus::OutOfDate
                                    | SwapchainPresentStatus::Suboptimal
                            ) {
                                need_recreate = true;
                            }
                        }
                        Some(Err(error)) => {
                            eprintln!(
                                "Peanuts Vulkan live frame submission/presentation failed: {:?}",
                                error.error
                            );
                            settle_native_gpu_submission(active, error.submitted, false);
                            if let Err(coord_err) = active
                                .frame_coordinator
                                .record_present_result(error.submitted, false, &mut backend)
                            {
                                eprintln!("Peanuts frame coordinator error: {coord_err:?}");
                            }
                        }
                        None => {
                            eprintln!("Peanuts Vulkan graphics executor unavailable or native GPU resources could not be prepared");
                            settle_native_gpu_submission(active, false, false);
                            if let Err(coord_err) = active
                                .frame_coordinator
                                .record_present_result(false, false, &mut backend)
                            {
                                eprintln!("Peanuts frame coordinator error: {coord_err:?}");
                            }
                        }
                    }
                } else if !live_stage_failed {
                    // The bootstrap triangle is only an idle bring-up visual.
                    // Never draw it over a live guest batch that failed staging.
                    let present_result = match (
                        active.graphics_executor.as_mut(),
                        active.diagnostic_ui_batch.as_ref(),
                    ) {
                        (Some(executor), Some(batch)) => {
                            active._gpu.present_graphics_draws(clear, executor, batch)
                        }
                        _ => active._gpu.present_clear_frame(clear),
                    };
                    match present_result {
                        Ok(SwapchainPresentStatus::Presented) => {}
                        Ok(SwapchainPresentStatus::Suboptimal | SwapchainPresentStatus::OutOfDate) => {
                            need_recreate = true;
                        }
                        Err(error) => {
                            eprintln!("Peanuts Vulkan frame submission/presentation failed: {error:?}");
                        }
                    }
                }
                if need_recreate {
                    let width = active._window.width().max(0) as u32;
                    let height = active._window.height().max(0) as u32;
                    if width > 0 && height > 0 {
                        log_retire_outcome(retire_active_frame(active, &mut backend));
                        let result = active._gpu.create_or_resize_swapchain(width, height);
                        if result.is_ok() || active._gpu.swapchain_info().is_none() {
                            if let Some(executor) = active.graphics_executor.as_mut() {
                                executor.clear_pipelines();
                            }
                        }
                        if let Err(error) = result {
                            eprintln!("Peanuts Vulkan swapchain recreation failed: {error:?}");
                        }
                    }
                }
            }
        }
        frame_pacer.frame_rendered(Instant::now());
    }

    shutdown_active_window(&mut active_vulkan_window);
    let _final_state = (
        native_window_available,
        input_events_seen,
        active_vulkan_window.is_some(),
    );
}


#[cfg(test)]
mod gpu_manager_diagnostic_tests {
    use super::*;

    #[test]
    fn live_manager_overrides_stale_failed_initialization_snapshot() {
        let previous = GuestGpuMemoryInitDiagnostic {
            manager_ready: false,
            detail: "GPU MEMORY MANAGER INITIALIZATION FAILED IN EARLIER SNAPSHOT".to_owned(),
            ..GuestGpuMemoryInitDiagnostic::default()
        };
        let (ready, detail) = current_gpu_manager_diagnostic(true, &previous);
        assert!(ready);
        assert!(detail.contains("CURRENTLY AVAILABLE"));
        assert!(detail.contains("STALE"));
    }

    #[test]
    fn missing_live_manager_overrides_stale_successful_initialization_snapshot() {
        let previous = GuestGpuMemoryInitDiagnostic {
            manager_ready: true,
            detail: "NATIVE VULKAN-BACKED MANAGER INITIALIZED".to_owned(),
            ..GuestGpuMemoryInitDiagnostic::default()
        };
        let (ready, detail) = current_gpu_manager_diagnostic(false, &previous);
        assert!(!ready);
        assert!(detail.contains("NO LIVE"));
        assert!(detail.contains("PREVIOUS INITIALIZATION"));
    }
}
