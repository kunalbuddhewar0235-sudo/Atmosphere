//! Rust-only Android NativeActivity entry point.
//!
//! This shell owns Activity lifecycle, native input, a Rust-rendered package
//! library, authenticated title selection, guest execution and Vulkan presentation.
//! The launcher includes a Rust-rendered filesystem browser. Android's
//! all-files-access settings screen is invoked from Rust only; no Java/Kotlin
//! application classes or source files are shipped.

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
    copy_guest_gpu_memory_with_expected_identity,
    title_guest_gpu_memory_identity_and_revision,
    reset_title_hid_input, clear_title_hid_touches, update_title_hid_axes,
    update_title_hid_key, update_title_hid_touch, AndroidTitleSessionDrawBackend,
    peanuts_title_session_create_from_package_set_files_with_memory_sample,
    peanuts_title_session_run_slice, peanuts_title_session_stop_and_release,
    PeanutsGuestMemoryBudgetReport, PeanutsTitleSessionCreateReport,
    PeanutsTitleSessionStepReport, TITLE_SESSION_OK,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_device::{
    SwapchainPresentStatus, VulkanAndroidDevice, VulkanGuestColorTarget,
    VulkanGuestTextureResource, VulkanOverlayRect,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_memory::AshVulkanBufferMemoryBackend;
#[cfg(all(target_os = "android", feature = "graphics-diagnostics"))]
use peanuts_graphics_core::ash_vulkan_device::{
    VulkanGuestColorTargetDiagnosticReport, VulkanGuestColorTargetDiagnosticStatus,
};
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
    GuestBufferUploadSpec, GuestTextureImageOwner, NativeGpuBufferBinding,
    NativeGuestTextureBinding, StagedGraphicsDrawBatch, StagedGraphicsDraw,
    VulkanGraphicsDrawExecutor, MAX_GRAPHICS_DRAW_UPLOAD_BYTES,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_vulkan_draw_description::GuestGpuMemoryReader;
#[cfg(target_os = "android")]
use peanuts_graphics_core::parallel_runtime_contracts::{
    GpuAllocationIdentity, GpuWorkKind, PreparedGpuSubmission, ResourceAccess,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::tegra_gpu_memory::{
    GpuMemoryBackend, GpuMemoryError, TegraGpuMemoryManager,
};
use std::time::{Duration, Instant};
mod storage;
#[cfg(target_os = "android")]
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};
use peanuts_graphics_core::guest_memory_budget::{
    calculate_guest_memory_budget, split_guest_memory_backing_budget,
    GuestMemoryBudgetSample, GuestMemoryBudgetStatus,
};
#[cfg(all(target_os = "android", feature = "bringup-diagnostics"))]
use std::sync::atomic::{AtomicBool, Ordering};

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

#[cfg(target_os = "android")]
fn current_guest_memory_sample() -> Option<GuestMemoryBudgetSample> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    guest_memory_sample_from_meminfo(&meminfo)
}

#[cfg(target_os = "android")]
fn current_guest_gpu_budget() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    guest_gpu_budget_from_meminfo(&meminfo)
}

#[cfg(test)]
mod device_memory_policy_tests {
    use super::*;

    const PHONE_3A_8_GIB_MEMINFO: &str = "MemTotal: 8388608 kB\nMemAvailable: 7000000 kB\n";
    const PHONE_3A_PRESSURE_MEMINFO: &str = "MemTotal: 8388608 kB\nMemAvailable: 3000000 kB\n";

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
            "MemTotal: 8388608 kB\nMemAvailable: 1800000 kB\n",
        ).is_none());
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
fn cancel_prepared_native_gpu_submission(
    pending_serial: &mut Option<u64>,
    pending_session: &mut Option<u64>,
    pending_resource_ids: &mut Vec<u64>,
    pending_write_resource_ids: &mut Vec<u64>,
    next_serial: &mut u64,
    manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
) -> Result<(), String> {
    let Some(serial) = *pending_serial else {
        return Ok(());
    };
    manager.cancel_submission(serial)
        .map_err(|error| format!("prepared native GPU submission {serial} cancellation failed: {error:?}"))?;
    *pending_serial = None;
    *pending_session = None;
    pending_resource_ids.clear();
    pending_write_resource_ids.clear();
    *next_serial = serial.checked_add(1).unwrap_or(0);
    Ok(())
}

#[cfg(target_os = "android")]
fn prepare_guest_color_target_for_batch(
    gpu: &VulkanAndroidDevice,
    guest_color_target: &mut Option<VulkanGuestColorTarget>,
    pending_serial: &mut Option<u64>,
    pending_session: &mut Option<u64>,
    pending_resource_ids: &mut Vec<u64>,
    pending_write_resource_ids: &mut Vec<u64>,
    next_serial: &mut u64,
    batch: &StagedGraphicsDrawBatch,
    manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
) -> Result<Option<GpuAllocationIdentity>, String> {
    if batch.draws.is_empty() {
        if guest_color_target.is_some() {
            cancel_prepared_native_gpu_submission(
                pending_serial,
                pending_session,
                pending_resource_ids,
                pending_write_resource_ids,
                next_serial,
                manager,
            )?;
            *guest_color_target = None;
        }
        return Ok(None);
    }
    let mut selected = None;
    let mut saw_unconfigured = false;
    for draw in &batch.draws {
        let targets = peanuts_graphics_core::maxwell_render_target_state::decode_enabled_color_targets(
            &draw.render_state_snapshot,
        ).map_err(|error| format!("B197 render-target descriptor rejected: {error:?}"))?;
        if targets.iter().skip(1).any(Option::is_some) {
            return Err("guest draw batch uses unsupported MRT color targets".to_owned());
        }
        match targets[0] {
            Some(descriptor) => {
                if saw_unconfigured || selected.is_some_and(|prior| prior != descriptor) {
                    return Err("guest draw batch changes B197 color-target state between draws".to_owned());
                }
                selected = Some(descriptor);
            }
            None => {
                if selected.is_some() {
                    return Err("guest draw batch mixes configured and unconfigured color targets".to_owned());
                }
                saw_unconfigured = true;
            }
        }
    }

    let Some(descriptor) = selected else {
        if guest_color_target.is_some() {
            cancel_prepared_native_gpu_submission(
                pending_serial,
                pending_session,
                pending_resource_ids,
                pending_write_resource_ids,
                next_serial,
                manager,
            )?;
            *guest_color_target = None;
        }
        return Ok(None);
    };
    let byte_len = descriptor.pitch_writeback_byte_len()
        .map_err(|error| format!("B197 target layout is not executable: {error:?}"))?;
    let resolved = manager.resolve_native_gpu_address(
        descriptor.gpu_address,
        byte_len,
        ResourceAccess::ReadWrite,
    ).map_err(|error| format!("B197 target guest range is not a native readable/writable allocation: {error:?}"))?;
    let end = resolved.allocation_offset.checked_add(byte_len)
        .ok_or_else(|| "B197 target allocation range overflow".to_owned())?;
    if resolved.requested_bytes != byte_len
        || resolved.contiguous_bytes < byte_len
        || end > resolved.allocation.byte_len
    {
        return Err("B197 target guest range exceeds its exact writable allocation".to_owned());
    }

    let already_bound = guest_color_target.as_ref().is_some_and(|target| {
        target.descriptor() == descriptor
            && target.allocation() == resolved.allocation
            && target.allocation_offset() == resolved.allocation_offset
            && target.writeback_byte_len() == byte_len
    });
    if !already_bound {
        cancel_prepared_native_gpu_submission(
                pending_serial,
                pending_session,
                pending_resource_ids,
                pending_write_resource_ids,
                next_serial,
                manager,
            )?;
        let target = gpu.create_guest_color_target(manager, descriptor)
            .map_err(|error| format!("B197 guest color-target Vulkan allocation failed: {error:?}"))?;
        if target.allocation() != resolved.allocation
            || target.allocation_offset() != resolved.allocation_offset
            || target.writeback_byte_len() != byte_len
        {
            return Err("created guest color target did not retain the resolved allocation range".to_owned());
        }
        *guest_color_target = Some(target);
    }
    Ok(Some(resolved.allocation))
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
    if active.pending_gpu_memory_submission_serial.is_some()
        && active.pending_gpu_memory_session_handle != Some(session_handle)
    {
        cancel_prepared_native_gpu_submission(
                &mut active.pending_gpu_memory_submission_serial,
                &mut active.pending_gpu_memory_session_handle,
                &mut active.pending_gpu_memory_resource_ids,
                &mut active.pending_gpu_memory_write_resource_ids,
                &mut active.next_gpu_memory_submission_serial,
                manager,
            )?;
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
    let guest_target_allocation = prepare_guest_color_target_for_batch(
        &active._gpu,
        &mut active.guest_color_target,
        &mut active.pending_gpu_memory_submission_serial,
        &mut active.pending_gpu_memory_session_handle,
        &mut active.pending_gpu_memory_resource_ids,
        &mut active.pending_gpu_memory_write_resource_ids,
        &mut active.next_gpu_memory_submission_serial,
        batch,
        manager,
    )?;
    if let Some(target) = guest_target_allocation {
        if bindings.iter().any(|binding| binding.allocation.resource_id == target.resource_id) {
            return Err("guest color target aliases a vertex/index/constant-buffer read resource".to_owned());
        }
    }
    let resource_capacity = bindings.len().checked_add(usize::from(guest_target_allocation.is_some()))
        .ok_or_else(|| "GPU resource-ID count overflow".to_owned())?;
    let mut resource_ids = Vec::new();
    resource_ids.try_reserve_exact(resource_capacity)
        .map_err(|_| "GPU resource-ID list allocation failed".to_owned())?;
    resource_ids.extend(bindings.iter().map(|binding| binding.allocation.resource_id));
    if let Some(target) = guest_target_allocation {
        resource_ids.push(target.resource_id);
    }
    resource_ids.sort_unstable();
    resource_ids.dedup();

    let mut gpu_write_resource_ids = Vec::new();
    if let Some(target) = guest_target_allocation {
        gpu_write_resource_ids.try_reserve_exact(1)
            .map_err(|_| "GPU write resource-ID metadata allocation failed".to_owned())?;
        gpu_write_resource_ids.push(target.resource_id);
    }

    let mut pending_resource_ids = Vec::new();
    pending_resource_ids.try_reserve_exact(resource_ids.len())
        .map_err(|_| "pending GPU resource-set metadata allocation failed".to_owned())?;
    pending_resource_ids.extend_from_slice(&resource_ids);
    let mut pending_write_resource_ids = Vec::new();
    pending_write_resource_ids.try_reserve_exact(gpu_write_resource_ids.len())
        .map_err(|_| "pending GPU write-set metadata allocation failed".to_owned())?;
    pending_write_resource_ids.extend_from_slice(&gpu_write_resource_ids);

    let pending_matches = active.pending_gpu_memory_submission_serial.is_some()
        && active.pending_gpu_memory_session_handle == Some(session_handle)
        && active.pending_gpu_memory_resource_ids == resource_ids
        && active.pending_gpu_memory_write_resource_ids == gpu_write_resource_ids;
    if active.pending_gpu_memory_submission_serial.is_some() && !pending_matches {
        cancel_prepared_native_gpu_submission(
                &mut active.pending_gpu_memory_submission_serial,
                &mut active.pending_gpu_memory_session_handle,
                &mut active.pending_gpu_memory_resource_ids,
                &mut active.pending_gpu_memory_write_resource_ids,
                &mut active.next_gpu_memory_submission_serial,
                manager,
            )?;
    }
    if active.pending_gpu_memory_submission_serial.is_none() {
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
        manager.prepare_submission(&submission, &gpu_write_resource_ids)
            .map_err(|error| format!("native GPU resource pin/flush preparation failed: {error:?}"))?;
        active.pending_gpu_memory_submission_serial = Some(serial);
        active.pending_gpu_memory_session_handle = Some(session_handle);
        active.pending_gpu_memory_resource_ids = pending_resource_ids;
        active.pending_gpu_memory_write_resource_ids = pending_write_resource_ids;
    }
    Ok(bindings)
}

#[cfg(target_os = "android")]
const MAX_CACHED_GUEST_TEXTURE_IMAGES: usize = 128;

#[cfg(target_os = "android")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GuestTextureCacheKey {
    session_handle: u64,
    texture_index: u32,
    sampler_index: u32,
    header_identity: GuestGpuBufferIdentity,
    header_revision: u64,
    sampler_identity: GuestGpuBufferIdentity,
    sampler_revision: u64,
    image_identity: GuestGpuBufferIdentity,
    image_revision: u64,
}

#[cfg(target_os = "android")]
struct CachedGuestTextureResource {
    key: GuestTextureCacheKey,
    resource: VulkanGuestTextureResource,
}

#[cfg(target_os = "android")]
struct AndroidTitleGuestGpuMemoryReader {
    session_handle: u64,
}

#[cfg(target_os = "android")]
impl GuestGpuMemoryReader for AndroidTitleGuestGpuMemoryReader {
    type Error = i32;

    fn identity_and_revision(
        &self,
        gpu_va: u64,
        byte_len: usize,
    ) -> Result<(GuestGpuBufferIdentity, u64), Self::Error> {
        title_guest_gpu_memory_identity_and_revision(
            self.session_handle,
            gpu_va,
            byte_len,
        )
    }

    fn read_with_identity_and_revision(
        &self,
        gpu_va: u64,
        expected: GuestGpuBufferIdentity,
        output: &mut [u8],
    ) -> Result<u64, Self::Error> {
        copy_guest_gpu_memory_with_expected_identity(
            self.session_handle,
            gpu_va,
            expected,
            output,
        )
    }
}

#[cfg(target_os = "android")]
fn prepare_native_guest_textures<'a>(
    gpu: &VulkanAndroidDevice,
    resources: &'a mut Vec<CachedGuestTextureResource>,
    batch: &StagedGraphicsDrawBatch,
    session_handle: u64,
) -> Result<Vec<Vec<NativeGuestTextureBinding<'a>>>, String> {
    if session_handle == 0 {
        return Err("guest texture resolution requires an authenticated title session".to_owned());
    }
    let manager = gpu.tegra_gpu_memory_manager()
        .ok_or_else(|| "guest texture resolution has no device-owned GPU memory manager".to_owned())?;
    let reader = AndroidTitleGuestGpuMemoryReader { session_handle };

    // Resolve the B197 header, sampler and image allocations against each
    // draw-time snapshot. All descriptor revisions participate in the key:
    // a reused TIC/TSC index is not enough to prove identical texture state.
    let total = batch.draws.iter().try_fold(0usize, |count, draw| {
        count.checked_add(draw.guest_shaders.as_ref()
            .map_or(0, |pair| pair.texture_bindings.len()))
    }).ok_or_else(|| "guest texture binding count overflow".to_owned())?;
    let mut requirements = Vec::<(usize, GuestTextureCacheKey)>::new();
    requirements.try_reserve_exact(total)
        .map_err(|_| "guest texture requirement metadata allocation failed".to_owned())?;

    for (draw_index, draw) in batch.draws.iter().enumerate() {
        let Some(pair) = draw.guest_shaders.as_deref() else {
            continue;
        };
        for descriptor in &pair.texture_bindings {
            let resolved = peanuts_graphics_core::maxwell_texture_state::resolve_texture_sampler(
                &draw.render_state_snapshot,
                descriptor.texture_index,
                descriptor.sampler_index,
                &reader,
            ).map_err(|error| format!(
                "guest TIC {}/TSC {} descriptor resolution failed: {error:?}",
                descriptor.texture_index, descriptor.sampler_index,
            ))?;
            let key = GuestTextureCacheKey {
                session_handle,
                texture_index: descriptor.texture_index,
                sampler_index: descriptor.sampler_index,
                header_identity: resolved.header_descriptor.identity,
                header_revision: resolved.header_descriptor.content_revision,
                sampler_identity: resolved.sampler_descriptor.identity,
                sampler_revision: resolved.sampler_descriptor.content_revision,
                image_identity: resolved.image_data.identity,
                image_revision: resolved.image_data.content_revision,
            };

            if let Some((_, prior)) = requirements.iter().find(|(prior_draw, prior)| {
                *prior_draw == draw_index
                    && prior.texture_index == descriptor.texture_index
                    && prior.sampler_index == descriptor.sampler_index
            }) {
                if *prior != key {
                    return Err("one draw observed changing descriptor identity/revision for the same TIC/TSC".to_owned());
                }
                continue;
            }
            if requirements.iter().any(|(prior_draw, prior)| {
                *prior_draw == draw_index
                    && prior.texture_index == descriptor.texture_index
                    && prior.sampler_index != descriptor.sampler_index
            }) {
                return Err("one draw uses multiple unsupported samplers for the same TIC".to_owned());
            }
            requirements.push((draw_index, key));
        }
    }

    // The render loop calls this only after the previous frame's Vulkan fence
    // has retired. Drop stale versions of a TIC/TSC and resources from a
    // previous title session before creating replacements.
    resources.retain(|cached| {
        cached.key.session_handle == session_handle
            && !requirements.iter().any(|(_, required)| {
                required.texture_index == cached.key.texture_index
                    && required.sampler_index == cached.key.sampler_index
                    && *required != cached.key
            })
    });

    let mut unique_keys = Vec::<GuestTextureCacheKey>::new();
    unique_keys.try_reserve_exact(requirements.len())
        .map_err(|_| "guest texture cache-key metadata allocation failed".to_owned())?;
    for (_, key) in &requirements {
        if !unique_keys.contains(key) {
            unique_keys.push(*key);
        }
    }
    if unique_keys.len() > MAX_CACHED_GUEST_TEXTURE_IMAGES {
        return Err(format!(
            "guest texture batch requires {} distinct images; bounded cache limit is {}",
            unique_keys.len(), MAX_CACHED_GUEST_TEXTURE_IMAGES,
        ));
    }

    for key in &unique_keys {
        if resources.iter().any(|cached| cached.key == *key) {
            continue;
        }
        let draw = requirements.iter()
            .find(|(_, required)| required == key)
            .and_then(|(draw_index, _)| batch.draws.get(*draw_index))
            .ok_or_else(|| "guest texture cache key has no staged draw snapshot".to_owned())?;
        let mut resource = gpu.create_and_upload_guest_texture(
            manager,
            &draw.render_state_snapshot,
            key.texture_index,
            key.sampler_index,
            &reader,
        ).map_err(|error| format!(
            "guest TIC {}/TSC {} upload failed: {error:?}",
            key.texture_index, key.sampler_index,
        ))?;
        if !resource.image.retire_texture_upload()
            .map_err(|error| format!("guest texture upload fence retirement failed: {error:?}"))?
        {
            return Err(format!("guest TIC {} image did not become sample-ready", key.texture_index));
        }
        if resource.image.guest_resource_identity() != Some(key.image_identity)
            || resource.image.guest_content_revision() != Some(key.image_revision)
            || resource.header_identity != key.header_identity
            || resource.header_revision != key.header_revision
            || resource.sampler_identity != key.sampler_identity
            || resource.sampler_revision != key.sampler_revision
        {
            return Err(format!(
                "guest TIC {}/TSC {} changed descriptor identity/revision during upload",
                key.texture_index, key.sampler_index,
            ));
        }

        // Keep the cache bounded. A current batch's required images are never
        // eviction candidates; oldest unrelated images are retired first.
        while resources.len() >= MAX_CACHED_GUEST_TEXTURE_IMAGES {
            let Some(oldest_unused) = resources.iter().position(|cached| {
                !unique_keys.contains(&cached.key)
            }) else {
                return Err("guest texture cache has no safe eviction candidate".to_owned());
            };
            resources.remove(oldest_unused);
        }
        resources.try_reserve(1)
            .map_err(|_| "guest texture cache owner allocation failed".to_owned())?;
        resources.push(CachedGuestTextureResource {
            key: *key,
            resource,
        });
    }

    let mut groups = Vec::new();
    groups.try_reserve_exact(batch.draws.len())
        .map_err(|_| "per-draw texture group allocation failed".to_owned())?;
    for _ in &batch.draws {
        groups.push(Vec::<NativeGuestTextureBinding<'a>>::new());
    }
    for (draw_index, key) in requirements {
        let image = &resources.iter()
            .find(|cached| cached.key == key)
            .ok_or_else(|| "guest texture cache lost a required image owner".to_owned())?
            .resource.image;
        let binding = NativeGuestTextureBinding::new(
            key.texture_index,
            key.image_identity,
            key.image_revision,
            image,
        ).ok_or_else(|| "guest TIC image failed native identity/layout/readiness validation".to_owned())?;
        let group = groups.get_mut(draw_index)
            .ok_or_else(|| "guest texture draw group is out of range".to_owned())?;
        group.try_reserve(1)
            .map_err(|_| "guest texture descriptor group allocation failed".to_owned())?;
        group.push(binding);
    }
    Ok(groups)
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
        active.pending_gpu_memory_resource_ids.clear();
        active.pending_gpu_memory_write_resource_ids.clear();
        return;
    };
    let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
        eprintln!("Native GPU manager disappeared with a prepared submission {serial}");
        if submitted {
            active.pending_gpu_memory_session_handle = None;
            active.pending_gpu_memory_resource_ids.clear();
            active.pending_gpu_memory_write_resource_ids.clear();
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
        active.pending_gpu_memory_resource_ids.clear();
        active.pending_gpu_memory_write_resource_ids.clear();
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
                active.pending_gpu_memory_resource_ids.clear();
                active.pending_gpu_memory_write_resource_ids.clear();
                active.next_gpu_memory_submission_serial = serial.checked_add(1).unwrap_or(0);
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
    if active.pending_gpu_memory_submission_serial.is_some()
        && active.pending_gpu_memory_session_handle != current_session
    {
        if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
            if let Err(error) = cancel_prepared_native_gpu_submission(
                &mut active.pending_gpu_memory_submission_serial,
                &mut active.pending_gpu_memory_session_handle,
                &mut active.pending_gpu_memory_resource_ids,
                &mut active.pending_gpu_memory_write_resource_ids,
                &mut active.next_gpu_memory_submission_serial,
                manager,
            ) {
                eprintln!("Stale queued native GPU submission remains pinned: {error}");
            }
        } else {
            eprintln!("Native GPU manager disappeared with a stale prepared submission");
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
    // A successful fence wait (Completed), or an idle coordinator with no
    // pending frame (Idle), proves these sampled images are no longer in use.
    // BackendError follows a successful fence wait but failed NvDrv bookkeeping;
    // the image owners are still safe to release.
    // Texture owners remain cached across frames. Their keys include title
    // session, TIC/TSC, descriptor revisions, image allocation and content
    // revision; stale entries are replaced only after this fence retires.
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

    // A failed frame-fence wait is not permission to destroy any image that
    // may still be sampled. Try a device-wide idle boundary; if even that
    // cannot be proven, deliberately leak the Rust image owners rather than
    // issue Vulkan destruction calls against live driver references.
    let frame_completion_proven = matches!(
        &outcome,
        FrameRetireOutcome::Idle
            | FrameRetireOutcome::Completed { .. }
            | FrameRetireOutcome::BackendError { .. }
    );
    // BackendError can follow a successful Vulkan fence but still retain the
    // coordinator's NvDrv IDs for retry. Resolve those IDs at device-idle
    // before tearing down the title window.
    let coordinator_still_owns_submission = active.frame_coordinator.has_in_flight();
    let device_idle_proven = if !coordinator_still_owns_submission
        && frame_completion_proven
    {
        false
    } else {
        match active._gpu.wait_for_device_idle() {
            Ok(()) => {
                if let Err(error) = active.frame_coordinator
                    .cancel_in_flight_after_device_idle(backend)
                {
                    eprintln!("Peanuts GPU submission cancellation after device-idle failed: {error:?}");
                }
                if let Some(serial) = active.in_flight_gpu_memory_submission_serial.take() {
                    if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
                        if let Err(error) = manager.cancel_submission(serial) {
                            eprintln!("Native GPU submission {serial} device-idle cancellation failed: {error:?}");
                            active.in_flight_gpu_memory_submission_serial = Some(serial);
                        }
                    }
                }
                true
            }
            Err(error) => {
                eprintln!("Peanuts Vulkan device-idle proof failed; guest texture owners will be abandoned: {error:?}");
                false
            }
        }
    };
    if frame_completion_proven || device_idle_proven {
        active.guest_texture_resources.clear();
        active.guest_color_target.take();
    } else {
        let unsafe_to_drop = core::mem::take(&mut active.guest_texture_resources);
        core::mem::forget(unsafe_to_drop);
        if let Some(unsafe_target) = active.guest_color_target.take() {
            core::mem::forget(unsafe_target);
        }
    }

    if let Some(serial) = active.pending_gpu_memory_submission_serial {
        if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
            match manager.cancel_submission(serial) {
                Ok(_) => {
                    active.pending_gpu_memory_submission_serial = None;
                    active.pending_gpu_memory_session_handle = None;
                    active.pending_gpu_memory_resource_ids.clear();
                    active.pending_gpu_memory_write_resource_ids.clear();
                    active.next_gpu_memory_submission_serial =
                        serial.checked_add(1).unwrap_or(0);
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
    guest_buffer_upload_cache: GuestGpuUploadCache,
    guest_color_target: Option<VulkanGuestColorTarget>,
    next_gpu_memory_submission_serial: u64,
    pending_gpu_memory_submission_serial: Option<u64>,
    pending_gpu_memory_session_handle: Option<u64>,
    pending_gpu_memory_resource_ids: Vec<u64>,
    pending_gpu_memory_write_resource_ids: Vec<u64>,
    in_flight_gpu_memory_submission_serial: Option<u64>,
    // Keep images alive across the draw submission until the real frame fence
    // signals. This field drops before VulkanAndroidDevice destroys VkDevice.
    guest_texture_resources: Vec<CachedGuestTextureResource>,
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
const LAUNCHER_INSTRUCTION_BUDGET: u64 = 100_000;
#[cfg(target_os = "android")]
const LAUNCHER_VISIBLE_ENTRIES: usize = 5;
#[cfg(target_os = "android")]
const LAUNCHER_DOCK_ACTIONS: usize = 7;
#[cfg(target_os = "android")]
const LAUNCHER_MAX_ENTRIES: usize = 4096;

#[cfg(target_os = "android")]
#[derive(Clone, Debug)]
struct LauncherGameEntry {
    name: String,
    path: PathBuf,
}

#[cfg(target_os = "android")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LauncherScreen { Library, Browser, KeyManager, ContentManager }

#[cfg(target_os = "android")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LauncherFocus {
    GameTiles,
    SystemDock,
}

#[cfg(target_os = "android")]
const BROWSER_VISIBLE_ENTRIES: usize = 7;

#[cfg(target_os = "android")]
#[derive(Clone, Copy, Debug)]
struct HomeTouchState {
    start_x: f32,
    start_y: f32,
    start_logical_x: f32,
    last_x: f32,
    drag_accumulator: f32,
    moved: bool,
}

#[cfg(target_os = "android")]
#[derive(Clone, Copy, Debug)]
struct BrowserTouchState {
    start_x: f32,
    start_y: f32,
    start_logical_y: f32,
    last_y: f32,
    drag_accumulator: f32,
    moved: bool,
}

#[cfg(target_os = "android")]
struct LauncherState {
    games_dir: PathBuf,
    keys_dir: PathBuf,
    entries: Vec<LauncherGameEntry>,
    selected_index: usize,
    target_fps: u32,
    status: String,
    loading: bool,
    load_result: Option<Receiver<Result<PeanutsTitleSessionCreateReport, String>>>,
    screen: LauncherScreen,
    browser_mode: Option<storage::BrowserMode>,
    browser_dir: PathBuf,
    browser_entries: Vec<storage::BrowserEntry>,
    browser_selected_index: usize,
    browser_scroll_offset: usize,
    browser_truncated: bool,
    browser_touch: Option<BrowserTouchState>,
    home_touch: Option<HomeTouchState>,
    content_selected_index: usize,
    home_focus: LauncherFocus,
    dock_selected_index: usize,
    shared_root_accessible: bool,
    registry_dir: PathBuf,
    settings_file: PathBuf,
    #[cfg(feature = "graphics-diagnostics")]
    diagnostics_open: bool,
    #[cfg(feature = "graphics-diagnostics")]
    diagnostic_requested: bool,
    #[cfg(feature = "graphics-diagnostics")]
    diagnostic_report: Option<VulkanGuestColorTargetDiagnosticReport>,
}

#[cfg(target_os = "android")]
impl LauncherState {
    fn new(app: &AndroidApp) -> Self {
        let private_base = app.internal_data_path()
            .or_else(|| app.external_data_path())
            .unwrap_or_else(|| PathBuf::from("."));
        let external_base = app.external_data_path().unwrap_or_else(|| private_base.clone());
        let settings_dir = private_base.join("settings");
        let settings_file = settings_dir.join("game-folder.path");
        let default_games_dir = external_base.join("games");
        let games_dir = std::fs::read_to_string(&settings_file)
            .ok().map(PathBuf::from).filter(|path| path.is_dir())
            .unwrap_or(default_games_dir);
        // Console keys stay in app-private internal storage.
        let keys_dir = private_base.join("keys");
        let registry_dir = private_base.join("content");
        let _ = std::fs::create_dir_all(&settings_dir);
        let _ = std::fs::create_dir_all(&games_dir);
        let _ = std::fs::create_dir_all(&keys_dir);
        let shared_root_accessible = storage::shared_storage_root_is_accessible();
        let browser_dir = if shared_root_accessible { storage::shared_storage_root() } else { games_dir.clone() };
        let mut state = Self {
            games_dir, keys_dir, entries: Vec::new(), selected_index: 0,
            target_fps: 60,
            status: String::from("SELECT A GAME FOLDER AND IMPORT YOUR CONSOLE KEYS"),
            loading: false, load_result: None,
            screen: LauncherScreen::Library, browser_mode: None, browser_dir,
            browser_entries: Vec::new(), browser_selected_index: 0,
            browser_scroll_offset: 0, browser_truncated: false, browser_touch: None,
            home_touch: None,
            content_selected_index: 0,
            home_focus: LauncherFocus::GameTiles,
            dock_selected_index: 0,
            shared_root_accessible, registry_dir, settings_file,
            #[cfg(feature = "graphics-diagnostics")]
            diagnostics_open: false,
            #[cfg(feature = "graphics-diagnostics")]
            diagnostic_requested: false,
            #[cfg(feature = "graphics-diagnostics")]
            diagnostic_report: None,
        };
        state.refresh();
        state
    }

    fn refresh(&mut self) {
        let previous = self.entries.get(self.selected_index).map(|entry| entry.path.clone());
        let mut scan_status = None;
        let entries = match storage::discover_game_packages(&self.games_dir) {
            Ok(scan) => {
                let mut entries = Vec::new();
                let visible_count = scan.packages.len().min(LAUNCHER_MAX_ENTRIES);
                if entries.try_reserve_exact(visible_count).is_err() {
                    scan_status = Some(String::from("GAME LIBRARY MEMORY RESERVATION FAILED"));
                } else {
                    for package in scan.packages.into_iter().take(LAUNCHER_MAX_ENTRIES) {
                        entries.push(LauncherGameEntry {
                            name: package.name,
                            path: package.path,
                        });
                    }
                    if scan.truncated {
                        scan_status = Some(String::from("GAME SCAN LIMIT REACHED; NARROW THE SELECTED FOLDER"));
                    } else if scan.unreadable_directories > 0 {
                        scan_status = Some(format!(
                            "{} SUBFOLDER(S) COULD NOT BE READ; CHECK STORAGE ACCESS",
                            scan.unreadable_directories,
                        ));
                    }
                }
                entries
            }
            Err(error) => {
                scan_status = Some(format!("CANNOT READ GAME FOLDER: {error}"));
                Vec::new()
            }
        };

        self.entries = entries;
        self.selected_index = previous
            .as_ref()
            .and_then(|path| self.entries.iter().position(|entry| &entry.path == path))
            .unwrap_or(self.selected_index)
            .min(self.entries.len().saturating_sub(1));
        if !self.loading {
            if let Some(status) = scan_status {
                self.status = status;
            } else if self.entries.is_empty() {
                self.status = String::from("NO NSP/XCI FOUND; CHECK FOLDER, NESTED FOLDERS AND STORAGE ACCESS");
            } else {
                self.status = format!("{} NSP/XCI PACKAGE(S) FOUND", self.entries.len());
            }
        }
    }

    fn visible_start(&self) -> usize {
        self.selected_index
            .saturating_sub(LAUNCHER_VISIBLE_ENTRIES / 2)
            .min(self.entries.len().saturating_sub(LAUNCHER_VISIBLE_ENTRIES))
    }

    fn move_selection(&mut self, delta: isize) {
        if self.entries.is_empty() {
            return;
        }
        let last = self.entries.len() - 1;
        self.selected_index = if delta < 0 {
            self.selected_index.saturating_sub(delta.unsigned_abs())
        } else {
            self.selected_index.saturating_add(delta as usize).min(last)
        };
        self.status = format!(
            "SELECTED {} OF {}",
            self.selected_index + 1,
            self.entries.len()
        );
    }

    fn toggle_fps(&mut self) {
        self.target_fps = if self.target_fps == 60 { 30 } else { 60 };
        self.status = format!("NATIVE {} FPS SELECTED", self.target_fps);
    }

    fn activate_dock_action(&mut self) {
        match self.dock_selected_index {
            0 => self.launch_selected(),
            1 => self.open_browser(storage::BrowserMode::GameFolder),
            2 => {
                self.screen = LauncherScreen::KeyManager;
                self.status = String::from("CONSOLE KEY MANAGER");
            }
            3 => {
                if self.entries.get(self.selected_index).is_some() {
                    self.content_selected_index = 0;
                    self.screen = LauncherScreen::ContentManager;
                } else {
                    self.status = String::from("SELECT A GAME BEFORE OPENING CONTENT");
                }
            }
            4 => self.toggle_fps(),
            5 => {
                #[cfg(feature = "graphics-diagnostics")]
                {
                    self.diagnostics_open = true;
                    self.diagnostic_requested = false;
                    self.diagnostic_report = None;
                    self.status = String::from("GRAPHICS DIAGNOSTICS");
                }
                #[cfg(not(feature = "graphics-diagnostics"))]
                {
                    self.status = String::from("GRAPHICS DIAGNOSTICS NOT INCLUDED IN THIS BUILD");
                }
            }
            6 => self.refresh(),
            _ => {}
        }
    }

    fn launch_selected(&mut self) {
        if self.loading {
            return;
        }
        let Some(entry) = self.entries.get(self.selected_index).cloned() else {
            self.status = String::from("SELECT A GAME PACKAGE FIRST");
            return;
        };
        let keys_dir = self.keys_dir.clone();
        let registered_content = storage::read_content_packages(&self.registry_dir, &entry.path);
        let update_count = registered_content.iter()
            .filter(|(kind, _)| *kind == storage::ContentKind::Update).count();
        let dlc_count = registered_content.iter()
            .filter(|(kind, _)| *kind == storage::ContentKind::Dlc).count();
        let mut update_paths = Vec::new();
        let mut dlc_paths = Vec::new();
        if update_paths.try_reserve_exact(update_count).is_err()
            || dlc_paths.try_reserve_exact(dlc_count).is_err()
        {
            self.status = String::from("CONTENT REGISTRY MEMORY RESERVATION FAILED");
            return;
        }
        for (kind, path) in registered_content {
            match kind {
                storage::ContentKind::Update => update_paths.push(path),
                storage::ContentKind::Dlc => dlc_paths.push(path),
            }
        }
        let (sender, receiver) = mpsc::channel();
        self.load_result = Some(receiver);
        self.loading = true;
        self.status = format!("AUTHENTICATING {}", entry.name);
        match thread::Builder::new()
            .name(String::from("peanuts-title-loader"))
            .spawn(move || {
                let result = load_title_from_package_file(
                    &entry.path, &update_paths, &dlc_paths, &keys_dir,
                );
                let _ = sender.send(result);
            })
        {
            Ok(_) => {}
            Err(error) => {
                self.load_result = None;
                self.loading = false;
                self.status = format!("TITLE LOADER THREAD FAILED: {error}");
            }
        }
    }

    fn poll_load_result(&mut self) {
        let received = match self.load_result.as_ref() {
            Some(receiver) => match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => {
                    Some(Err(String::from("TITLE LOADER WORKER STOPPED")))
                }
                Err(TryRecvError::Empty) => None,
            },
            None => None,
        };
        let Some(result) = received else {
            return;
        };
        self.load_result = None;
        self.loading = false;
        match result {
            Ok(report) => {
                self.status = format!(
                    "TITLE READY: {:016X} / {} FPS",
                    report.program_id,
                    self.target_fps,
                );
            }
            Err(error) => {
                self.status = error;
            }
        }
    }

    fn handle_tap(&mut self, x: f32, y: f32, width: u32, height: u32) -> bool {
        let Some((logical_x, logical_y)) = launcher_logical_point(x, y, width, height) else { return false; };
        if self.screen != LauncherScreen::Library {
            return self.handle_subscreen_tap(logical_x, logical_y);
        }
        #[cfg(feature = "graphics-diagnostics")]
        if self.diagnostics_open {
            if logical_x >= 790.0 && logical_y >= 445.0 && logical_y <= 510.0 {
                self.diagnostics_open = false;
                self.diagnostic_requested = false;
                self.status = String::from("GRAPHICS DIAGNOSTICS CLOSED");
                return true;
            }
            if logical_x >= 625.0 && logical_x < 790.0
                && logical_y >= 445.0 && logical_y <= 510.0
            {
                if !self.diagnostic_requested {
                    self.diagnostic_requested = true;
                    self.diagnostic_report = None;
                    self.status = String::from("RUNNING ISOLATED RT0 PITCH TEST");
                }
                return true;
            }
            return true;
        }

        if (132.0..385.0).contains(&logical_y)
            && (34.0..912.0).contains(&logical_x)
        {
            let slot = ((logical_x - 34.0) / 178.0) as usize;
            if slot < LAUNCHER_VISIBLE_ENTRIES {
                let tile_left = 34.0 + slot as f32 * 178.0;
                if logical_x < tile_left + 164.0 {
                    let index = self.visible_start().saturating_add(slot);
                    if index < self.entries.len() {
                        self.selected_index = index;
                        self.home_focus = LauncherFocus::GameTiles;
                        self.status = format!("SELECTED {}", self.entries[index].name);
                    }
                }
            }
            return true;
        }
        if (414.0..496.0).contains(&logical_y) && (30.0..942.0).contains(&logical_x) {
            let slot = ((logical_x - 30.0) / 132.0) as usize;
            if slot < LAUNCHER_DOCK_ACTIONS {
                let dock_left = 30.0 + slot as f32 * 132.0;
                if logical_x < dock_left + 120.0 {
                    self.home_focus = LauncherFocus::SystemDock;
                    self.dock_selected_index = slot;
                    self.activate_dock_action();
                }
            }
            return true;
        }
        false
    }

    fn open_browser(&mut self, mode: storage::BrowserMode) {
        self.browser_mode = Some(mode);
        self.screen = LauncherScreen::Browser;
        self.browser_selected_index = 0;
        self.browser_scroll_offset = 0;
        self.browser_truncated = false;
        self.browser_touch = None;
        self.browser_dir = if self.shared_root_accessible { storage::shared_storage_root() } else { self.games_dir.clone() };
        self.refresh_browser();
    }

    fn refresh_browser(&mut self) {
        let Some(mode) = self.browser_mode else { return; };
        match storage::list_browser_entries(&self.browser_dir, mode) {
            Ok(entries) => {
                self.browser_entries = entries;
                self.browser_truncated = self.browser_entries.len() >= storage::MAX_BROWSER_ENTRIES;
                self.browser_selected_index = self.browser_selected_index.min(self.browser_entries.len().saturating_sub(1));
                self.browser_scroll_offset = self.browser_scroll_offset.min(
                    self.browser_entries.len().saturating_sub(BROWSER_VISIBLE_ENTRIES),
                );
                self.status = if self.browser_entries.is_empty() {
                    String::from("NO MATCHING FILES OR FOLDERS HERE")
                } else if self.browser_truncated {
                    format!("FIRST {} ITEMS SHOWN; OPEN A SUBFOLDER TO NARROW THE LIST", storage::MAX_BROWSER_ENTRIES)
                } else {
                    format!("{} ITEMS FOUND", self.browser_entries.len())
                };
            }
            Err(error) => {
                self.browser_entries.clear();
                self.browser_selected_index = 0;
                self.browser_scroll_offset = 0;
                self.browser_truncated = false;
                self.status = format!("CANNOT READ THIS FOLDER: {error}");
            }
        }
    }

    fn browser_visible_start(&self) -> usize {
        self.browser_scroll_offset.min(
            self.browser_entries.len().saturating_sub(BROWSER_VISIBLE_ENTRIES),
        )
    }

    fn scroll_browser_by(&mut self, rows: isize) {
        self.browser_scroll_offset = storage::clamp_browser_scroll_offset(
            self.browser_scroll_offset,
            rows,
            self.browser_entries.len(),
            BROWSER_VISIBLE_ENTRIES,
        );
        if !self.browser_entries.is_empty() {
            let first = self.browser_visible_start();
            let last = (first + BROWSER_VISIBLE_ENTRIES - 1)
                .min(self.browser_entries.len() - 1);
            self.browser_selected_index = self.browser_selected_index.clamp(first, last);
        }
    }

    fn move_browser_selection(&mut self, delta: isize) {
        if self.browser_entries.is_empty() {
            return;
        }
        let last = self.browser_entries.len() - 1;
        self.browser_selected_index = if delta < 0 {
            self.browser_selected_index.saturating_sub(delta.unsigned_abs())
        } else {
            self.browser_selected_index.saturating_add(delta as usize).min(last)
        };
        self.browser_scroll_offset = storage::browser_offset_for_selection(
            self.browser_scroll_offset,
            self.browser_selected_index,
            self.browser_entries.len(),
            BROWSER_VISIBLE_ENTRIES,
        );
        self.status = format!(
            "SELECTED FOLDER/FILE {} OF {}",
            self.browser_selected_index + 1,
            self.browser_entries.len(),
        );
    }

    fn begin_home_touch(
        &mut self,
        x: f32,
        y: f32,
        width: u32,
        height: u32,
    ) -> bool {
        if self.screen != LauncherScreen::Library {
            return false;
        }
        let Some((logical_x, logical_y)) = launcher_logical_point(x, y, width, height) else {
            return false;
        };
        if !(132.0..385.0).contains(&logical_y)
            || !(34.0..912.0).contains(&logical_x)
        {
            return false;
        }
        self.home_touch = Some(HomeTouchState {
            start_x: x,
            start_y: y,
            start_logical_x: logical_x,
            last_x: logical_x,
            drag_accumulator: 0.0,
            moved: false,
        });
        true
    }

    fn move_home_touch(
        &mut self,
        x: f32,
        y: f32,
        width: u32,
        height: u32,
    ) -> bool {
        let Some((logical_x, _)) = launcher_logical_point(x, y, width, height) else {
            return self.home_touch.is_some();
        };
        let move_delta = {
            let Some(touch) = self.home_touch.as_mut() else {
                return false;
            };
            touch.drag_accumulator += logical_x - touch.last_x;
            touch.last_x = logical_x;
            if (logical_x - touch.start_logical_x).abs() > 12.0 {
                touch.moved = true;
            }

            if touch.drag_accumulator <= -54.0 {
                let steps = (-touch.drag_accumulator / 54.0).floor() as usize;
                touch.drag_accumulator += steps as f32 * 54.0;
                Some(steps.min(isize::MAX as usize) as isize)
            } else if touch.drag_accumulator >= 54.0 {
                let steps = (touch.drag_accumulator / 54.0).floor() as usize;
                touch.drag_accumulator -= steps as f32 * 54.0;
                Some(-(steps.min(isize::MAX as usize) as isize))
            } else {
                None
            }
        };
        if let Some(delta) = move_delta {
            self.move_selection(delta);
        }
        true
    }

    fn end_home_touch(
        &mut self,
        width: u32,
        height: u32,
    ) -> bool {
        let Some(touch) = self.home_touch.take() else {
            return false;
        };
        if !touch.moved {
            self.handle_tap(touch.start_x, touch.start_y, width, height);
        }
        true
    }

    fn begin_browser_touch(
        &mut self,
        x: f32,
        y: f32,
        width: u32,
        height: u32,
    ) -> bool {
        if self.screen != LauncherScreen::Browser {
            return false;
        }
        let Some((logical_x, logical_y)) = launcher_logical_point(x, y, width, height) else {
            return false;
        };
        if !(30.0..680.0).contains(&logical_x)
            || !(150.0..444.0).contains(&logical_y)
        {
            return false;
        }
        self.browser_touch = Some(BrowserTouchState {
            start_x: x,
            start_y: y,
            start_logical_y: logical_y,
            last_y: logical_y,
            drag_accumulator: 0.0,
            moved: false,
        });
        true
    }

    fn move_browser_touch(
        &mut self,
        x: f32,
        y: f32,
        width: u32,
        height: u32,
    ) -> bool {
        let Some((_, logical_y)) = launcher_logical_point(x, y, width, height) else {
            return self.browser_touch.is_some();
        };
        let Some(touch) = self.browser_touch.as_mut() else {
            return false;
        };
        let delta = touch.last_y - logical_y;
        touch.last_y = logical_y;
        touch.drag_accumulator += delta;
        if (logical_y - touch.start_logical_y).abs() > 12.0 {
            touch.moved = true;
        }
        let rows = if touch.drag_accumulator >= 42.0 {
            (touch.drag_accumulator / 42.0).floor() as isize
        } else if touch.drag_accumulator <= -42.0 {
            (touch.drag_accumulator / 42.0).ceil() as isize
        } else {
            0
        };
        if rows != 0 {
            touch.drag_accumulator -= rows as f32 * 42.0;
        }
        if rows != 0 {
            self.scroll_browser_by(rows);
        }
        true
    }

    fn end_browser_touch(&mut self, width: u32, height: u32) -> bool {
        let Some(touch) = self.browser_touch.take() else {
            return false;
        };
        if !touch.moved {
            self.handle_tap(touch.start_x, touch.start_y, width, height);
        }
        true
    }

    fn close_subscreen(&mut self) {
        self.screen = match self.screen {
            LauncherScreen::Browser => match self.browser_mode {
                Some(storage::BrowserMode::ProdKeys | storage::BrowserMode::TitleKeys) => LauncherScreen::KeyManager,
                Some(storage::BrowserMode::UpdatePackage | storage::BrowserMode::DlcPackage) => LauncherScreen::ContentManager,
                _ => LauncherScreen::Library,
            },
            LauncherScreen::KeyManager | LauncherScreen::ContentManager | LauncherScreen::Library => LauncherScreen::Library,
        };
        self.browser_mode = None;
        self.browser_touch = None;
        self.browser_scroll_offset = 0;
        self.refresh();
    }

    fn browser_parent(&mut self) {
        if let Some(parent) = self.browser_dir.parent().map(Path::to_path_buf) {
            self.browser_dir = parent;
            self.browser_selected_index = 0;
            self.browser_scroll_offset = 0;
            self.browser_touch = None;
            self.refresh_browser();
        } else { self.close_subscreen(); }
    }

    fn choose_browser_entry(&mut self, index: usize) {
        let Some(mode) = self.browser_mode else { return; };
        let Some(entry) = self.browser_entries.get(index).cloned() else { return; };
        if entry.is_directory {
            self.browser_dir = entry.path;
            self.browser_selected_index = 0;
            self.browser_scroll_offset = 0;
            self.browser_touch = None;
            self.refresh_browser();
            return;
        }
        match mode {
            storage::BrowserMode::GameFolder => {}
            storage::BrowserMode::ProdKeys | storage::BrowserMode::TitleKeys => {
                match storage::import_key_file(&entry.path, &self.keys_dir, mode) {
                    Ok(path) => self.status = format!("IMPORTED {}", path.file_name().unwrap_or_default().to_string_lossy()),
                    Err(error) => self.status = error,
                }
                self.screen = LauncherScreen::KeyManager;
                self.browser_mode = None;
            }
            storage::BrowserMode::UpdatePackage | storage::BrowserMode::DlcPackage => {
                let Some(base) = self.entries.get(self.selected_index) else {
                    self.status = String::from("SELECT A BASE GAME FIRST");
                    return;
                };
                let kind = if mode == storage::BrowserMode::UpdatePackage { storage::ContentKind::Update } else { storage::ContentKind::Dlc };
                match storage::register_content_package(&self.registry_dir, &base.path, &entry.path, kind) {
                    Ok(()) => self.status = String::from("REGISTERED; CNMT/NCA AUTHENTICATION AND AVAILABLE CONTENT MOUNTS OCCUR AT TITLE LAUNCH"),
                    Err(error) => self.status = error,
                }
                self.screen = LauncherScreen::ContentManager;
                self.browser_mode = None;
                self.content_selected_index = storage::read_content_packages(
                    &self.registry_dir,
                    &self.entries[self.selected_index].path,
                ).len().saturating_sub(1);
            }
        }
    }

    fn use_current_game_folder(&mut self) {
        if self.browser_mode != Some(storage::BrowserMode::GameFolder) { return; }
        if !self.browser_dir.is_dir() {
            self.status = String::from("SELECTED GAME FOLDER IS NOT ACCESSIBLE");
            return;
        }
        self.games_dir = self.browser_dir.clone();
        match std::fs::write(&self.settings_file, self.games_dir.to_string_lossy().as_bytes()) {
            Ok(()) => {
                self.screen = LauncherScreen::Library;
                self.browser_mode = None;
                self.status = String::from("GAME FOLDER SAVED");
                self.refresh();
            }
            Err(error) => self.status = format!("GAME FOLDER SETTINGS SAVE FAILED: {error}"),
        }
    }

    fn settings_overlay_rects(&self, width: u32, height: u32) -> Vec<VulkanOverlayRect> {
        let Some(mut canvas) = LauncherOverlayCanvas::new(width, height) else { return Vec::new(); };
        let frame = [0.88, 0.92, 0.96, 1.0];
        let panel = [0.98, 0.99, 1.0, 1.0];
        let row = [0.91, 0.94, 0.97, 1.0];
        let selected = [0.72, 0.91, 0.97, 1.0];
        let button = [0.02, 0.62, 0.79, 1.0];
        let white = [0.09, 0.15, 0.23, 1.0];
        let muted = [0.34, 0.42, 0.52, 1.0];
        let warning = [0.78, 0.30, 0.14, 1.0];
        canvas.rect(0.0, 0.0, 960.0, 540.0, frame);
        canvas.rect(20.0, 18.0, 920.0, 68.0, panel);
        canvas.rect(20.0, 100.0, 680.0, 400.0, panel);
        canvas.rect(710.0, 100.0, 230.0, 400.0, panel);

        match self.screen {
            LauncherScreen::Browser => {
                let mode = self.browser_mode.unwrap_or(storage::BrowserMode::GameFolder);
                let heading = match mode {
                    storage::BrowserMode::GameFolder => "SELECT GAME FOLDER",
                    storage::BrowserMode::ProdKeys => "IMPORT PROD.KEYS",
                    storage::BrowserMode::TitleKeys => "IMPORT TITLE.KEYS",
                    storage::BrowserMode::UpdatePackage => "SELECT GAME UPDATE",
                    storage::BrowserMode::DlcPackage => "SELECT GAME DLC",
                };
                canvas.text(heading, 38.0, 42.0, 1.9, white, 35);
                canvas.text(&truncate_ascii(&self.browser_dir.to_string_lossy(), 72), 40.0, 116.0, 1.0, muted, 72);
                for visible in 0..BROWSER_VISIBLE_ENTRIES {
                    let y = 150.0 + visible as f32 * 42.0;
                    let index = self.browser_visible_start() + visible;
                    let Some(entry) = self.browser_entries.get(index) else { break; };
                    canvas.rect(30.0, y, 650.0, 38.0, if index == self.browser_selected_index { selected } else { row });
                    canvas.text(&truncate_ascii(&format!("{} {}", if entry.is_directory { "DIR" } else { "FILE" }, entry.name), 68), 42.0, y + 8.0, 1.1, white, 68);
                }
                let total = self.browser_entries.len();
                let first = self.browser_visible_start();
                let shown = total.saturating_sub(first).min(BROWSER_VISIBLE_ENTRIES);
                if total > BROWSER_VISIBLE_ENTRIES {
                    let track_height = 288.0;
                    let thumb_height = (track_height * BROWSER_VISIBLE_ENTRIES as f32 / total as f32).max(18.0);
                    let available = (track_height - thumb_height).max(0.0);
                    let maximum = total.saturating_sub(BROWSER_VISIBLE_ENTRIES);
                    let thumb_y = 150.0 + if maximum == 0 { 0.0 } else {
                        available * first as f32 / maximum as f32
                    };
                    canvas.rect(686.0, 150.0, 5.0, track_height, row);
                    canvas.rect(686.0, thumb_y, 5.0, thumb_height, selected);
                }
                if total > 0 {
                    canvas.text(&format!("ITEMS {}-{} / {}", first + 1, first + shown, total), 728.0, 145.0, 0.85, muted, 30);
                }
                canvas.text("SWIPE UP/DOWN TO SCROLL", 728.0, 174.0, 0.85, white, 32);
                canvas.text("TAP A FOLDER TO OPEN", 728.0, 202.0, 0.85, muted, 30);
                canvas.text("USE CURRENT FOLDER", 728.0, 230.0, 0.85, muted, 30);
                canvas.text(if self.shared_root_accessible { "SHARED STORAGE ROOT REACHABLE" } else { "SHARED STORAGE ROOT BLOCKED" }, 728.0, 270.0, 0.72, warning, 36);
                canvas.text("SETTINGS > APPS > SPECIAL ACCESS", 728.0, 305.0, 0.60, muted, 38);
                canvas.text("ALL FILES ACCESS > PEANUTS", 728.0, 330.0, 0.60, muted, 38);
                canvas.text("ENABLE, THEN REOPEN THIS BROWSER.", 728.0, 355.0, 0.56, warning, 40);
                canvas.text("FOLDERS ARE CHECKED WHEN OPENED.", 728.0, 385.0, 0.56, muted, 40);
                canvas.text("ANDROID/DATA AND ANDROID/OBB", 728.0, 410.0, 0.58, warning, 38);
                if matches!(mode, storage::BrowserMode::ProdKeys | storage::BrowserMode::TitleKeys) {
                    canvas.text("KEYS COPIED TO PRIVATE", 728.0, 410.0, 0.72, muted, 30);
                    canvas.text("APP STORAGE AFTER IMPORT", 728.0, 431.0, 0.72, muted, 30);
                }
                if self.browser_truncated {
                    canvas.text("LIST LIMIT REACHED; OPEN A SUBFOLDER", 728.0, 245.0, 0.62, warning, 40);
                }
                canvas.rect(28.0, 455.0, 120.0, 36.0, button);
                canvas.rect(165.0, 455.0, 220.0, 36.0, button);
                canvas.rect(475.0, 455.0, 170.0, 36.0, button);
                canvas.rect(800.0, 455.0, 120.0, 36.0, button);
                canvas.text("UP", 70.0, 466.0, 1.1, white, 8);
                canvas.text(if mode == storage::BrowserMode::GameFolder { "USE THIS FOLDER" } else { "OPEN SELECTED" }, 190.0, 466.0, 1.0, white, 22);
                canvas.text("RECHECK ACCESS", 486.0, 466.0, 0.78, white, 26);
                canvas.text("CANCEL", 825.0, 466.0, 1.0, white, 12);
            }
            LauncherScreen::KeyManager => {
                canvas.text("CONSOLE KEY IMPORT", 38.0, 42.0, 1.9, white, 35);
                canvas.rect(40.0, 190.0, 600.0, 56.0, button);
                canvas.rect(40.0, 300.0, 600.0, 56.0, button);
                canvas.rect(800.0, 455.0, 120.0, 36.0, button);
                canvas.text(if self.keys_dir.join("prod.keys").is_file() { "PROD.KEYS IMPORTED" } else { "PROD.KEYS MISSING" }, 48.0, 150.0, 1.3, if self.keys_dir.join("prod.keys").is_file() { white } else { warning }, 34);
                canvas.text(if self.keys_dir.join("title.keys").is_file() { "TITLE.KEYS IMPORTED" } else { "TITLE.KEYS OPTIONAL" }, 48.0, 265.0, 1.2, muted, 36);
                canvas.text("CHOOSE PROD.KEYS FILE", 70.0, 212.0, 1.3, white, 35);
                canvas.text("CHOOSE TITLE.KEYS FILE", 70.0, 322.0, 1.3, white, 35);
                canvas.text("BACK", 840.0, 466.0, 1.0, white, 10);
                canvas.text("KEY FILES STAY IN PRIVATE APP STORAGE", 42.0, 405.0, 1.0, muted, 46);
            }
            LauncherScreen::ContentManager => {
                canvas.text("GAME CONTENT MANAGER", 38.0, 42.0, 1.9, white, 36);
                if let Some(base) = self.entries.get(self.selected_index) {
                    canvas.text(&truncate_ascii(&base.name, 64), 42.0, 126.0, 1.1, muted, 64);
                    let links = storage::read_content_packages(&self.registry_dir, &base.path);
                    let updates = links.iter().filter(|(kind, _)| *kind == storage::ContentKind::Update).count();
                    let dlc = links.iter().filter(|(kind, _)| *kind == storage::ContentKind::Dlc).count();
                    canvas.text(&format!("REGISTERED UPDATES: {updates}"), 48.0, 185.0, 1.25, white, 32);
                    canvas.text(&format!("REGISTERED DLC: {dlc}"), 48.0, 230.0, 1.25, white, 32);
                    let visible_start = self.content_selected_index.saturating_sub(2)
                        .min(links.len().saturating_sub(5));
                    for visible in 0..5 {
                        let index = visible_start + visible;
                        let Some((kind, path)) = links.get(index) else { break; };
                        let label = format!(
                            "{} {}",
                            if *kind == storage::ContentKind::Update { "UPDATE" } else { "DLC" },
                            path.file_name().unwrap_or_default().to_string_lossy(),
                        );
                        let y = 265.0 + visible as f32 * 31.0;
                        canvas.rect(
                            40.0, y, 645.0, 28.0,
                            if index == self.content_selected_index { selected } else { row },
                        );
                        canvas.text(&truncate_ascii(&label, 60), 48.0, y + 8.0, 0.78, white, 60);
                    }
                    if links.len() > 5 {
                        canvas.text(
                            &format!("SHOWING {}-{} OF {}: USE UP/DOWN", visible_start + 1, (visible_start + 5).min(links.len()), links.len()),
                            48.0, 430.0, 0.62, muted, 68,
                        );
                    }
                } else {
                    canvas.text("SELECT A BASE GAME FIRST", 48.0, 185.0, 1.2, warning, 36);
                }
                canvas.rect(730.0, 165.0, 190.0, 52.0, button);
                canvas.rect(730.0, 235.0, 190.0, 52.0, button);
                canvas.rect(730.0, 305.0, 190.0, 52.0, button);
                canvas.rect(800.0, 455.0, 120.0, 36.0, button);
                canvas.text("ADD UPDATE", 760.0, 185.0, 1.05, white, 20);
                canvas.text("ADD DLC", 780.0, 255.0, 1.05, white, 20);
                canvas.text("REMOVE SELECTED", 737.0, 325.0, 0.75, white, 26);
                canvas.text("BACK", 840.0, 466.0, 1.0, white, 10);
                canvas.text("CNMT/NCA AUTH AT LAUNCH; AVAILABLE DLC DATA ROMFS IS MOUNTED VIA FSP", 42.0, 440.0, 0.53, warning, 86);
            }
            LauncherScreen::Library => {}
        }
        canvas.text(&truncate_ascii(&self.status, 78), 40.0, 520.0, 0.95, warning, 78);
        canvas.into_rects()
    }

    fn handle_subscreen_tap(&mut self, x: f32, y: f32) -> bool {
        match self.screen {
            LauncherScreen::Library => false,
            LauncherScreen::Browser => {
                let mode = self.browser_mode.unwrap_or(storage::BrowserMode::GameFolder);
                if y >= 445.0 && x >= 790.0 { self.close_subscreen(); return true; }
                if y >= 445.0 && (475.0..645.0).contains(&x) {
                    self.shared_root_accessible = storage::shared_storage_root_is_accessible();
                    self.status = if self.shared_root_accessible {
                        String::from("SHARED ROOT REACHABLE; EACH SUBFOLDER IS TESTED WHEN OPENED")
                    } else {
                        String::from("SHARED ROOT NOT ACCESSIBLE; CHECK ANDROID ALL-FILES ACCESS SETTINGS")
                    };
                    self.refresh_browser();
                    return true;
                }
                if y >= 445.0 && (165.0..385.0).contains(&x) {
                    if mode == storage::BrowserMode::GameFolder { self.use_current_game_folder(); }
                    else { self.choose_browser_entry(self.browser_selected_index); }
                    return true;
                }
                if y >= 445.0 && x <= 150.0 { self.browser_parent(); return true; }
                if (150.0..440.0).contains(&y) && (30.0..690.0).contains(&x) {
                    let row = ((y - 150.0) / 42.0) as usize;
                    self.choose_browser_entry(self.browser_visible_start().saturating_add(row));
                    return true;
                }
                true
            }
            LauncherScreen::KeyManager => {
                if y >= 445.0 && x >= 790.0 { self.screen = LauncherScreen::Library; }
                else if (180.0..250.0).contains(&y) && (40.0..640.0).contains(&x) { self.open_browser(storage::BrowserMode::ProdKeys); }
                else if (290.0..360.0).contains(&y) && (40.0..640.0).contains(&x) { self.open_browser(storage::BrowserMode::TitleKeys); }
                true
            }
            LauncherScreen::ContentManager => {
                if y >= 445.0 && x >= 790.0 {
                    self.screen = LauncherScreen::Library;
                } else if (265.0..420.0).contains(&y) && (40.0..690.0).contains(&x) {
                    if let Some(base) = self.entries.get(self.selected_index) {
                        let links = storage::read_content_packages(&self.registry_dir, &base.path);
                        let visible_start = self.content_selected_index.saturating_sub(2)
                            .min(links.len().saturating_sub(5));
                        let row = ((y - 265.0) / 31.0).max(0.0) as usize;
                        let index = visible_start.saturating_add(row);
                        if index < links.len() {
                            self.content_selected_index = index;
                            self.status = format!("SELECTED REGISTERED CONTENT {} OF {}", index + 1, links.len());
                        }
                    }
                } else if (165.0..220.0).contains(&y) && (730.0..920.0).contains(&x) {
                    if !self.entries.is_empty() { self.open_browser(storage::BrowserMode::UpdatePackage); }
                } else if (235.0..290.0).contains(&y) && (730.0..920.0).contains(&x) {
                    if !self.entries.is_empty() { self.open_browser(storage::BrowserMode::DlcPackage); }
                } else if (305.0..360.0).contains(&y) && (730.0..920.0).contains(&x) {
                    if let Some(base) = self.entries.get(self.selected_index) {
                        let links = storage::read_content_packages(&self.registry_dir, &base.path);
                        if let Some((kind, path)) = links.get(self.content_selected_index).cloned() {
                            match storage::unregister_content_package(
                                &self.registry_dir, &base.path, &path, kind,
                            ) {
                                Ok(()) => {
                                    self.content_selected_index = self.content_selected_index
                                        .min(links.len().saturating_sub(2));
                                    self.status = String::from("REGISTRATION REMOVED; PACKAGE FILE WAS NOT DELETED");
                                }
                                Err(error) => self.status = error,
                            }
                        } else {
                            self.status = String::from("SELECT A REGISTERED UPDATE OR DLC FIRST");
                        }
                    }
                }
                true
            }
        }
    }

    #[cfg(feature = "graphics-diagnostics")]
    fn diagnostics_overlay_rects(&self, width: u32, height: u32) -> Vec<VulkanOverlayRect> {
        let Some(mut canvas) = LauncherOverlayCanvas::new(width, height) else {
            return Vec::new();
        };
        let frame = [0.018, 0.028, 0.050, 1.0];
        let panel = [0.055, 0.080, 0.125, 1.0];
        let row = [0.075, 0.105, 0.160, 1.0];
        let white = [0.92, 0.95, 1.0, 1.0];
        let muted = [0.58, 0.68, 0.80, 1.0];
        let pass_color = [0.32, 0.88, 0.58, 1.0];
        let fail_color = [1.0, 0.38, 0.34, 1.0];
        let warning = [1.0, 0.72, 0.28, 1.0];

        canvas.rect(0.0, 0.0, 960.0, 540.0, frame);
        canvas.rect(20.0, 18.0, 920.0, 68.0, panel);
        canvas.rect(20.0, 100.0, 590.0, 400.0, panel);
        canvas.rect(620.0, 100.0, 320.0, 400.0, panel);
        canvas.rect(625.0, 455.0, 160.0, 38.0, [0.08, 0.25, 0.42, 1.0]);
        canvas.rect(800.0, 455.0, 120.0, 38.0, [0.12, 0.16, 0.23, 1.0]);

        canvas.text("GRAPHICS DIAGNOSTICS", 38.0, 43.0, 1.9, white, 32);
        canvas.text("B197 RT0 PITCH / ISOLATED VULKAN TEST", 40.0, 72.0, 1.0, muted, 44);
        canvas.text("EXECUTION CHECKS", 40.0, 126.0, 1.25, white, 24);
        canvas.text("LAST RUN", 642.0, 126.0, 1.25, white, 12);

        let report = self.diagnostic_report.unwrap_or_default();
        let rows = [
            ("GUEST BUFFER ALLOCATION", report.buffer_allocation),
            ("VULKAN IMAGE ALLOCATION", report.image_allocation),
            ("BUFFER TO IMAGE UPLOAD", report.buffer_to_image_upload),
            ("COLOR ATTACHMENT CLEAR", report.color_attachment_clear),
            ("IMAGE TO BUFFER WRITEBACK", report.image_to_buffer_writeback),
            ("GPU FENCE COMPLETION", report.fence_completion),
            ("PIXEL READBACK VALIDATION", report.readback_validation),
            ("RESOURCE RECLAMATION", report.resource_reclamation),
        ];
        for (index, (label, status)) in rows.into_iter().enumerate() {
            let y = 151.0 + index as f32 * 36.0;
            canvas.rect(30.0, y, 570.0, 32.0, row);
            canvas.text(label, 42.0, y + 5.0, 1.05, white, 34);
            let status_color = match status {
                VulkanGuestColorTargetDiagnosticStatus::Passed => pass_color,
                VulkanGuestColorTargetDiagnosticStatus::Failed => fail_color,
                VulkanGuestColorTargetDiagnosticStatus::NotRun => muted,
            };
            canvas.text(diagnostic_status_label(status), 500.0, y + 5.0, 1.05, status_color, 8);
        }

        if let Some(report) = self.diagnostic_report {
            canvas.text(
                if report.passed() { "ALL CHECKS PASSED" } else { "TEST FAILED" },
                642.0,
                168.0,
                1.3,
                if report.passed() { pass_color } else { fail_color },
                25,
            );
            canvas.text(
                report.failure.unwrap_or("RT0 PITCH PATH VERIFIED"),
                642.0,
                205.0,
                1.0,
                warning,
                42,
            );
            if let Some(error) = report.vulkan_error {
                canvas.text(&format!("VULKAN: {:?}", error), 642.0, 244.0, 0.9, muted, 32);
            }
        } else {
            canvas.text("NO TEST RUN YET", 642.0, 168.0, 1.2, muted, 24);
            canvas.text("USES A TEMPORARY 4 KB", 642.0, 208.0, 0.95, white, 26);
            canvas.text("GUEST GPU ALLOCATION", 642.0, 236.0, 0.95, white, 26);
        }
        canvas.text("NO TITLE MEMORY IS MODIFIED", 642.0, 300.0, 0.9, muted, 30);
        canvas.text("PITCH RT0 SMOKE TEST ONLY", 642.0, 330.0, 0.9, muted, 30);
        canvas.text("DOES NOT TEST GUEST SHADERS", 642.0, 360.0, 0.85, warning, 31);
        canvas.text("RUN RT0 TEST", 645.0, 468.0, 1.05, white, 18);
        canvas.text("BACK", 838.0, 468.0, 1.05, white, 8);
        let status = truncate_ascii(&self.status, 76);
        canvas.text(&status, 40.0, 520.0, 0.95, warning, 76);
        canvas.into_rects()
    }

    fn overlay_rects(&self, width: u32, height: u32) -> Vec<VulkanOverlayRect> {
        #[cfg(feature = "graphics-diagnostics")]
        if self.diagnostics_open {
            return self.diagnostics_overlay_rects(width, height);
        }
        if self.screen != LauncherScreen::Library {
            return self.settings_overlay_rects(width, height);
        }
        let Some(mut canvas) = LauncherOverlayCanvas::new(width, height) else {
            return Vec::new();
        };
        // Original Switch 1-inspired home layout in a fixed 16:9 canvas.
        // The UI uses native Vulkan overlay rectangles and original vector-like cover art.
        let background = [0.88, 0.92, 0.96, 1.0];
        let surface = [0.98, 0.99, 1.0, 1.0];
        let surface_alt = [0.91, 0.94, 0.97, 1.0];
        let ink = [0.09, 0.15, 0.23, 1.0];
        let muted = [0.34, 0.42, 0.52, 1.0];
        let accent = [0.02, 0.62, 0.79, 1.0];
        let accent_light = [0.72, 0.91, 0.97, 1.0];
        let orange = [0.93, 0.39, 0.24, 1.0];
        let white = [1.0, 1.0, 1.0, 1.0];
        let shadow = [0.76, 0.82, 0.89, 1.0];

        canvas.rect(0.0, 0.0, 960.0, 540.0, background);

        // Profile and console-status strip.
        canvas.rect(0.0, 0.0, 960.0, 82.0, surface);
        canvas.rect(28.0, 20.0, 42.0, 42.0, accent);
        canvas.rect(33.0, 25.0, 32.0, 32.0, [0.04, 0.42, 0.57, 1.0]);
        canvas.text("P", 42.0, 29.0, 3.1, white, 1);
        canvas.text("PEANUTS ATMOSPHERE", 84.0, 24.0, 1.35, ink, 28);
        canvas.text("PLAYER 1  |  ANDROID ARM64", 84.0, 49.0, 0.82, muted, 34);
        canvas.rect(730.0, 22.0, 200.0, 40.0, surface_alt);
        canvas.text("NATIVE", 748.0, 29.0, 0.92, muted, 12);
        canvas.text(&format!("{} FPS", self.target_fps), 817.0, 28.0, 1.2, accent, 10);

        // Main title row and horizontally browsable game tiles.
        canvas.text("PLAY", 34.0, 99.0, 1.65, ink, 10);
        canvas.text("RECENT GAMES", 105.0, 103.0, 0.92, muted, 20);
        canvas.text(&format!("{} TITLES", self.entries.len()), 818.0, 103.0, 0.9, muted, 16);

        let first = self.visible_start();
        if self.entries.is_empty() {
            canvas.rect(30.0, 132.0, 900.0, 226.0, surface);
            canvas.rect(44.0, 146.0, 172.0, 198.0, accent_light);
            canvas.rect(64.0, 166.0, 132.0, 158.0, [0.82, 0.91, 0.96, 1.0]);
            canvas.text("+", 112.0, 202.0, 5.0, accent, 1);
            canvas.text("NO GAMES IN LIBRARY", 244.0, 192.0, 1.55, ink, 30);
            canvas.text("SELECT FOLDER TO ADD YOUR NSP OR XCI FILES", 244.0, 232.0, 0.92, muted, 52);
            canvas.text("THEN CHOOSE A GAME TILE TO LOAD IT", 244.0, 262.0, 0.92, muted, 46);
        } else {
            for (slot, entry) in self.entries.iter().skip(first)
                .take(LAUNCHER_VISIBLE_ENTRIES).enumerate()
            {
                let x = 34.0 + slot as f32 * 178.0;
                let y = 136.0;
                let is_selected = first + slot == self.selected_index;
                let (cover, accent_a, accent_b) = launcher_cover_palette(&entry.name);

                // Soft shadow and cyan focus ring surround the active game tile.
                canvas.rect(x - 1.0, y + 5.0, 166.0, 220.0, shadow);
                if is_selected && self.home_focus == LauncherFocus::GameTiles {
                    canvas.rect(x - 4.0, y - 4.0, 172.0, 226.0, accent);
                    canvas.rect(x - 1.0, y - 1.0, 166.0, 220.0, white);
                } else {
                    canvas.rect(x, y, 164.0, 218.0, white);
                }
                canvas.rect(x + 3.0, y + 3.0, 158.0, 212.0, cover);

                // Abstract cover composition with a filename-derived palette.
                canvas.rect(x + 3.0, y + 3.0, 158.0, 10.0, accent_a);
                canvas.rect(x + 14.0, y + 29.0, 136.0, 5.0, accent_b);
                canvas.rect(x + 14.0, y + 43.0, 92.0, 4.0, [0.88, 0.92, 0.96, 0.88]);
                canvas.rect(x + 14.0, y + 58.0, 18.0, 82.0, accent_a);
                canvas.rect(x + 39.0, y + 70.0, 108.0, 16.0, accent_b);
                canvas.rect(x + 55.0, y + 94.0, 92.0, 12.0, accent_a);
                canvas.rect(x + 39.0, y + 114.0, 64.0, 10.0, accent_b);
                canvas.rect(x + 111.0, y + 111.0, 36.0, 24.0, accent_a);
                canvas.rect(x + 14.0, y + 145.0, 136.0, 62.0, [0.035, 0.07, 0.12, 0.94]);

                let initial = entry.name.chars().find(|character| character.is_ascii_alphanumeric())
                    .map(|character| character.to_ascii_uppercase())
                    .unwrap_or('G');
                let initial = initial.to_string();
                canvas.text(&initial, x + 64.0, y + 67.0, 6.2, white, 1);

                let extension = entry.path.extension().and_then(|value| value.to_str())
                    .unwrap_or("PKG").to_ascii_uppercase();
                canvas.text(&truncate_ascii(&extension, 4), x + 119.0, y + 17.0, 0.72, white, 5);
                canvas.text(&truncate_ascii(&entry.name, 20), x + 12.0, y + 164.0, 1.08, white, 22);
                canvas.text(package_format_label(&entry.path), x + 12.0, y + 188.0, 0.58, accent_light, 24);
            }
        }

        // A live system-action dock inspired by the Switch home action rail.
        canvas.rect(18.0, 402.0, 924.0, 94.0, surface);
        let dock_labels = ["PLAY", "FOLDER", "KEYS", "CONTENT", "FPS", "DIAG", "REFRESH"];
        let fps_glyph = if self.target_fps == 60 { "60" } else { "30" };
        let dock_glyphs = ["A", "F", "K", "C", fps_glyph, "T", "R"];
        for index in 0..LAUNCHER_DOCK_ACTIONS {
            let x = 30.0 + index as f32 * 132.0;
            let selected = self.home_focus == LauncherFocus::SystemDock
                && self.dock_selected_index == index;
            if selected {
                canvas.rect(x - 3.0, 411.0, 126.0, 76.0, accent);
                canvas.rect(x, 414.0, 120.0, 70.0, accent_light);
            } else {
                canvas.rect(x, 414.0, 120.0, 70.0, surface_alt);
            }
            let glyph_x = x + if dock_glyphs[index].len() > 1 { 48.0 } else { 54.0 };
            canvas.rect(x + 44.0, 420.0, 32.0, 27.0, if selected { accent } else { white });
            canvas.text(
                dock_glyphs[index],
                glyph_x,
                426.0,
                if dock_glyphs[index].len() > 1 { 1.05 } else { 1.75 },
                if selected { white } else { accent },
                2,
            );
            canvas.text(dock_labels[index], x + 8.0, 458.0, 0.78, ink, 17);
        }

        // D-pad instructions and current loading state.
        canvas.text(
            "LEFT/RIGHT SELECT  UP GAMES  DOWN DOCK  A OPEN",
            32.0,
            508.0,
            0.78,
            muted,
            58,
        );
        let status = truncate_ascii(&self.status, 45);
        canvas.text(&status, 650.0, 508.0, 0.72, if self.loading { orange } else { muted }, 45);
        if self.loading {
            canvas.rect(32.0, 493.0, 896.0, 2.0, accent_light);
            canvas.rect(32.0, 493.0, 180.0, 2.0, accent);
        }

        canvas.into_rects()
    }
}

#[cfg(all(target_os = "android", feature = "graphics-diagnostics"))]
fn diagnostic_status_label(status: VulkanGuestColorTargetDiagnosticStatus) -> &'static str {
    match status {
        VulkanGuestColorTargetDiagnosticStatus::NotRun => "NOT RUN",
        VulkanGuestColorTargetDiagnosticStatus::Passed => "PASS",
        VulkanGuestColorTargetDiagnosticStatus::Failed => "FAIL",
    }
}

#[cfg(target_os = "android")]
fn is_supported_package_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            extension.eq_ignore_ascii_case("nsp") || extension.eq_ignore_ascii_case("xci")
        })
        .unwrap_or(false)
}

#[cfg(target_os = "android")]
fn package_format_label(path: &Path) -> &'static str {
    if path.extension().and_then(|value| value.to_str())
        .map(|value| value.eq_ignore_ascii_case("xci"))
        .unwrap_or(false)
    {
        "XCI GAME CARD"
    } else {
        "NSP PACKAGE"
    }
}

#[cfg(target_os = "android")]
fn launcher_cover_palette(name: &str) -> ([f32; 4], [f32; 4], [f32; 4]) {
    // Original geometric cover colors derived from the selected filename.
    // This renderer does not bundle Nintendo or third-party game cover art.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in name.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    match hash % 6 {
        0 => ([0.08, 0.18, 0.32, 1.0], [0.12, 0.64, 0.76, 1.0], [0.92, 0.49, 0.28, 1.0]),
        1 => ([0.22, 0.12, 0.30, 1.0], [0.72, 0.30, 0.56, 1.0], [0.95, 0.73, 0.38, 1.0]),
        2 => ([0.08, 0.25, 0.22, 1.0], [0.32, 0.70, 0.48, 1.0], [0.82, 0.84, 0.46, 1.0]),
        3 => ([0.20, 0.18, 0.36, 1.0], [0.40, 0.48, 0.84, 1.0], [0.90, 0.54, 0.39, 1.0]),
        4 => ([0.28, 0.16, 0.10, 1.0], [0.84, 0.46, 0.22, 1.0], [0.92, 0.78, 0.45, 1.0]),
        _ => ([0.09, 0.23, 0.32, 1.0], [0.22, 0.62, 0.82, 1.0], [0.77, 0.85, 0.92, 1.0]),
    }
}

#[cfg(target_os = "android")]
fn truncate_ascii(value: &str, maximum: usize) -> String {
    value.chars()
        .take(maximum)
        .map(|character| if character.is_ascii() { character } else { '?' })
        .collect()
}

#[cfg(target_os = "android")]
fn launcher_logical_point(
    x: f32,
    y: f32,
    width: u32,
    height: u32,
) -> Option<(f32, f32)> {
    if !x.is_finite() || !y.is_finite() || width == 0 || height == 0 {
        return None;
    }
    let scale = (width as f32 / 960.0).min(height as f32 / 540.0);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let viewport_width = 960.0 * scale;
    let viewport_height = 540.0 * scale;
    let left = (width as f32 - viewport_width) * 0.5;
    let top = (height as f32 - viewport_height) * 0.5;
    if x < left || y < top || x >= left + viewport_width || y >= top + viewport_height {
        return None;
    }
    Some(((x - left) / scale, (y - top) / scale))
}

#[cfg(target_os = "android")]
struct LauncherOverlayCanvas {
    width: u32,
    height: u32,
    scale: f32,
    offset_x: f32,
    offset_y: f32,
    rects: Vec<VulkanOverlayRect>,
}

#[cfg(target_os = "android")]
impl LauncherOverlayCanvas {
    fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let scale = (width as f32 / 960.0).min(height as f32 / 540.0);
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        Some(Self {
            width,
            height,
            scale,
            offset_x: (width as f32 - 960.0 * scale) * 0.5,
            offset_y: (height as f32 - 540.0 * scale) * 0.5,
            rects: Vec::new(),
        })
    }

    fn rect(&mut self, x: f32, y: f32, width: f32, height: f32, color: [f32; 4]) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let left = (self.offset_x + x * self.scale).floor().max(0.0) as u32;
        let top = (self.offset_y + y * self.scale).floor().max(0.0) as u32;
        let right = (self.offset_x + (x + width) * self.scale)
            .ceil()
            .max(0.0)
            .min(self.width as f32) as u32;
        let bottom = (self.offset_y + (y + height) * self.scale)
            .ceil()
            .max(0.0)
            .min(self.height as f32) as u32;
        if right <= left || bottom <= top {
            return;
        }
        self.rects.push(VulkanOverlayRect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
            color,
        });
    }

    fn text(
        &mut self,
        value: &str,
        x: f32,
        y: f32,
        cell_size: f32,
        color: [f32; 4],
        maximum_characters: usize,
    ) {
        let mut cursor_x = x;
        for character in value.chars().take(maximum_characters) {
            let glyph = launcher_glyph(character);
            for (row_index, row_bits) in glyph.iter().copied().enumerate() {
                for column in 0..5 {
                    if row_bits & (1 << (4 - column)) != 0 {
                        self.rect(
                            cursor_x + column as f32 * cell_size,
                            y + row_index as f32 * cell_size,
                            cell_size,
                            cell_size,
                            color,
                        );
                    }
                }
            }
            cursor_x += 6.0 * cell_size;
        }
    }

    fn into_rects(self) -> Vec<VulkanOverlayRect> {
        self.rects
    }
}

#[cfg(target_os = "android")]
fn launcher_glyph(character: char) -> [u8; 7] {
    match character.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111],
        'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01111, 0b10000, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b10000, 0b11110, 0b00001, 0b00001, 0b11110],
        '6' => [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        ':' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00110, 0b00110],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '_' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '|' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        '>' => [0b10000, 0b01000, 0b00100, 0b00010, 0b00100, 0b01000, 0b10000],
        '?' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100],
        _ => [0; 7],
    }
}

#[cfg(target_os = "android")]
fn load_title_from_package_file(
    package_path: &Path,
    update_paths: &[PathBuf],
    dlc_paths: &[PathBuf],
    keys_dir: &Path,
) -> Result<PeanutsTitleSessionCreateReport, String> {
    let sample = current_guest_memory_sample()
        .ok_or_else(|| String::from("ANDROID MEMORY SAMPLE UNAVAILABLE"))?;
    let mut prod_keys = std::fs::read(keys_dir.join("prod.keys"))
        .map_err(|error| format!("PROD.KEYS READ FAILED: {error}"))?;
    if prod_keys.is_empty() {
        return Err(String::from("PROD.KEYS IS EMPTY"));
    }
    let mut title_keys = match std::fs::read(keys_dir.join("title.keys")) {
        Ok(bytes) if bytes.is_empty() => None,
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("TITLE.KEYS READ FAILED: {error}")),
    };

    // Open every selected file before transferring ownership to the title
    // session API. If any open fails, all earlier File values are dropped.
    let base_file = std::fs::File::open(package_path)
        .map_err(|error| format!("BASE PACKAGE OPEN FAILED: {error}"))?;
    let mut update_files = Vec::new();
    update_files.try_reserve_exact(update_paths.len())
        .map_err(|_| String::from("UPDATE FILE LIST ALLOCATION FAILED"))?;
    for (index, path) in update_paths.iter().enumerate() {
        let file = std::fs::File::open(path)
            .map_err(|error| format!("UPDATE PACKAGE {} OPEN FAILED: {error}", index + 1))?;
        update_files.push(file);
    }
    let mut dlc_files = Vec::new();
    dlc_files.try_reserve_exact(dlc_paths.len())
        .map_err(|_| String::from("DLC FILE LIST ALLOCATION FAILED"))?;
    for (index, path) in dlc_paths.iter().enumerate() {
        let file = std::fs::File::open(path)
            .map_err(|error| format!("DLC PACKAGE {} OPEN FAILED: {error}", index + 1))?;
        dlc_files.push(file);
    }

    let mut report = PeanutsTitleSessionCreateReport::default();
    let mut plan = PeanutsGuestMemoryBudgetReport::default();
    let status = peanuts_title_session_create_from_package_set_files_with_memory_sample(
        base_file,
        update_files,
        dlc_files,
        &prod_keys,
        title_keys.as_deref(),
        sample,
        &mut report,
        Some(&mut plan),
    );

    // Key text is no longer required after the synchronous authenticated load.
    prod_keys.fill(0);
    if let Some(bytes) = title_keys.as_mut() {
        bytes.fill(0);
    }

    if status != TITLE_SESSION_OK {
        let detail_len = (report.failure_detail_len as usize)
            .min(report.failure_detail.len());
        let detail = String::from_utf8_lossy(&report.failure_detail[..detail_len]);
        if detail.is_empty() {
            return Err(format!(
                "TITLE LOAD FAILED: status {}, guest-memory status {}",
                status, plan.status,
            ));
        }
        return Err(format!(
            "TITLE LOAD FAILED: status {}, guest-memory status {}; {}",
            status, plan.status, detail,
        ));
    }
    Ok(report)
}

#[cfg(target_os = "android")]
fn title_execution_failure_detail(report: PeanutsTitleSessionStepReport) -> String {
    let reason = if report.status != TITLE_SESSION_OK {
        format!("GUEST EXECUTION API FAILED WITH STATUS {}", report.status)
    } else {
        match report.cpu_fault_kind {
            1 => String::from("GUEST MEMORY ACCESS FAULT"),
            2 => String::from("MISALIGNED AARCH64 PROGRAM COUNTER"),
            3 => String::from("AARCH64 PROGRAM COUNTER OVERFLOW"),
            4 => format!(
                "UNSUPPORTED AARCH64 INSTRUCTION 0x{:08X}",
                report.fault_instruction,
            ),
            _ if report.disposition == 4 => String::from("GUEST PROCESS FAULTED"),
            _ => format!(
                "GUEST PROCESS STOPPED (state {}, disposition {})",
                report.process_state,
                report.disposition,
            ),
        }
    };
    format!(
        "TITLE STOPPED: {}; thread {}",
        reason,
        report.thread_id,
    )
}

#[cfg(target_os = "android")]
fn handle_launcher_input_event(
    input: &InputEvent<'_>,
    launcher: &mut LauncherState,
    surface_width: u32,
    surface_height: u32,
) -> InputStatus {
    match input {
        InputEvent::KeyEvent(key) if key.action() == KeyAction::Down => {
            let key_code = u32::from(key.key_code());
            if launcher.screen != LauncherScreen::Library {
                match key_code {
                    4 => launcher.close_subscreen(),
                    19 if launcher.screen == LauncherScreen::Browser => launcher.move_browser_selection(-1),
                    20 if launcher.screen == LauncherScreen::Browser => launcher.move_browser_selection(1),
                    19 if launcher.screen == LauncherScreen::ContentManager => {
                        launcher.content_selected_index = launcher.content_selected_index.saturating_sub(1);
                    }
                    20 if launcher.screen == LauncherScreen::ContentManager => {
                        if let Some(base) = launcher.entries.get(launcher.selected_index) {
                            let len = storage::read_content_packages(&launcher.registry_dir, &base.path).len();
                            launcher.content_selected_index = launcher.content_selected_index.saturating_add(1).min(len.saturating_sub(1));
                        }
                    }
                    92 if launcher.screen == LauncherScreen::Browser => launcher.scroll_browser_by(-(BROWSER_VISIBLE_ENTRIES as isize)),
                    93 if launcher.screen == LauncherScreen::Browser => launcher.scroll_browser_by(BROWSER_VISIBLE_ENTRIES as isize),
                    23 | 66 | 96 if launcher.screen == LauncherScreen::Browser => launcher.choose_browser_entry(launcher.browser_selected_index),
                    _ => return InputStatus::Unhandled,
                }
                return InputStatus::Handled;
            }
            #[cfg(feature = "graphics-diagnostics")]
            if launcher.diagnostics_open {
                match key_code {
                    4 => {
                        launcher.diagnostics_open = false;
                        launcher.diagnostic_requested = false;
                        launcher.status = String::from("GRAPHICS DIAGNOSTICS CLOSED");
                    }
                    23 | 66 | 96 => {
                        launcher.diagnostic_requested = true;
                        launcher.diagnostic_report = None;
                        launcher.status = String::from("RUNNING ISOLATED RT0 PITCH TEST");
                    }
                    _ => return InputStatus::Unhandled,
                }
                return InputStatus::Handled;
            }
            match key_code {
                19 => launcher.home_focus = LauncherFocus::GameTiles,
                20 => launcher.home_focus = LauncherFocus::SystemDock,
                21 if launcher.home_focus == LauncherFocus::GameTiles => launcher.move_selection(-1),
                22 if launcher.home_focus == LauncherFocus::GameTiles => launcher.move_selection(1),
                21 if launcher.home_focus == LauncherFocus::SystemDock => {
                    launcher.dock_selected_index = launcher.dock_selected_index.saturating_sub(1);
                }
                22 if launcher.home_focus == LauncherFocus::SystemDock => {
                    launcher.dock_selected_index = launcher.dock_selected_index.saturating_add(1)
                        .min(LAUNCHER_DOCK_ACTIONS - 1);
                }
                23 | 66 | 96 if launcher.home_focus == LauncherFocus::GameTiles => {
                    launcher.launch_selected();
                }
                23 | 66 | 96 if launcher.home_focus == LauncherFocus::SystemDock => {
                    launcher.activate_dock_action();
                }
                _ => return InputStatus::Unhandled,
            }
            InputStatus::Handled
        }
        InputEvent::MotionEvent(motion) if motion.source().is_pointer_class() => {
            if motion.pointer_count() == 0 {
                return InputStatus::Unhandled;
            }
            let Some(pointer) = motion.pointers().next() else {
                return InputStatus::Unhandled;
            };
            match motion.action() {
                MotionAction::Down => {
                    if launcher.begin_browser_touch(
                        pointer.x(), pointer.y(), surface_width, surface_height,
                    ) || launcher.begin_home_touch(
                        pointer.x(), pointer.y(), surface_width, surface_height,
                    ) {
                        InputStatus::Handled
                    } else if launcher.handle_tap(
                        pointer.x(), pointer.y(), surface_width, surface_height,
                    ) {
                        InputStatus::Handled
                    } else {
                        InputStatus::Unhandled
                    }
                }
                MotionAction::Move => {
                    if launcher.move_browser_touch(
                        pointer.x(), pointer.y(), surface_width, surface_height,
                    ) || launcher.move_home_touch(
                        pointer.x(), pointer.y(), surface_width, surface_height,
                    ) {
                        InputStatus::Handled
                    } else {
                        InputStatus::Unhandled
                    }
                }
                MotionAction::Up | MotionAction::PointerUp => {
                    if launcher.end_browser_touch(surface_width, surface_height)
                        || launcher.end_home_touch(surface_width, surface_height)
                    {
                        InputStatus::Handled
                    } else {
                        InputStatus::Unhandled
                    }
                }
                MotionAction::Cancel => {
                    let was_browsing = launcher.browser_touch.take().is_some();
                    let was_on_home = launcher.home_touch.take().is_some();
                    if was_browsing || was_on_home {
                        InputStatus::Handled
                    } else {
                        InputStatus::Unhandled
                    }
                }
                _ => InputStatus::Unhandled,
            }
        }
        _ => InputStatus::Unhandled,
    }
}

#[cfg(target_os = "android")]
fn stop_active_title_session(
    active_vulkan_window: &mut Option<ActiveVulkanWindow>,
) -> Result<(), String> {
    if let Some(active) = active_vulkan_window.as_mut() {
        let mut backend = AndroidTitleSessionDrawBackend;
        let outcome = finish_active_frame(active, &mut backend);
        log_retire_outcome(outcome);
        if active.frame_coordinator.has_queued()
            || active.frame_coordinator.has_in_flight()
            || active.pending_gpu_memory_submission_serial.is_some()
            || active.in_flight_gpu_memory_submission_serial.is_some()
        {
            return Err(String::from(
                "TITLE STOP DEFERRED: GPU submissions or resource pins are still owned",
            ));
        }
    }
    let Some(session) = active_title_session_handle() else {
        return Ok(());
    };
    let status = unsafe { peanuts_title_session_stop_and_release(session) };
    if status == TITLE_SESSION_OK {
        Ok(())
    } else {
        Err(format!("TITLE STOP FAILED: {status}"))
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
fn shutdown_active_window(active_vulkan_window: &mut Option<ActiveVulkanWindow>) {
    if let Some(active) = active_vulkan_window.as_mut() {
        let mut backend = AndroidTitleSessionDrawBackend;
        let outcome = finish_active_frame(active, &mut backend);
        log_retire_outcome(outcome);
    }
    drop(active_vulkan_window.take());
}

/// Android NativeActivity calls this exported Rust-ABI entry point on its
/// dedicated app thread. Rendering is initialized only while a native window
/// is available; Vulkan objects are destroyed on TerminateWindow before the
/// Activity releases that window.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    // Android only buffers X/Y axes by default. Opt into the conventional
    // right-stick and trigger axes used by game controllers.
    app.enable_motion_axis(Axis::Z);
    app.enable_motion_axis(Axis::Rz);
    app.enable_motion_axis(Axis::Ltrigger);
    app.enable_motion_axis(Axis::Rtrigger);

    let mut destroy_requested = false;
    let mut native_window_available = app.native_window().is_some();
    let mut input_events_seen = 0_u64;
    let mut active_vulkan_window: Option<ActiveVulkanWindow> = None;
    let mut frame_pacer = FramePacer::default();
    let mut launcher = LauncherState::new(&app);
    let mut last_storage_access_check = Instant::now();
    let mut last_memory_policy_update: Option<Instant> = None;
    let mut pending_title_fault: Option<PeanutsTitleSessionStepReport> = None;
    let memory_policy_interval = Duration::from_secs(5);

    while !destroy_requested {
        let event_wait = frame_pacer.wait_duration(
            Instant::now(),
            Duration::from_millis(8),
        );
        app.poll_events(Some(event_wait), |event| {
            match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    shutdown_active_window(&mut active_vulkan_window);
                    native_window_available = app.native_window().is_some();
                    if let Some(window) = app.native_window() {
                        // SAFETY: window is an acquired NativeWindow retained in ActiveVulkanWindow.
                        match unsafe { VulkanAndroidDevice::create(window.ptr().cast()) } {
                            Ok(mut gpu) => {
                                // Adreno shares the phone's system RAM. Derive the
                                // native GPU backing cap from current host headroom instead
                                // of committing a fixed 1 GiB allowance on every launch.
                                match current_guest_gpu_budget() {
                                    Some(guest_gpu_budget) => {
                                        eprintln!(
                                            "Peanuts native GPU backing budget: {} MiB",
                                            guest_gpu_budget / (1024 * 1024),
                                        );
                                        if let Err(error) = gpu.create_owned_tegra_gpu_memory_manager(
                                            0x4000_0000,
                                            4096,
                                            guest_gpu_budget / 4096,
                                            guest_gpu_budget,
                                        ) {
                                            eprintln!("Peanuts native guest GPU memory manager unavailable: {error:?}");
                                        }
                                    }
                                    None => {
                                        eprintln!(
                                            "Peanuts native guest GPU allocations disabled: insufficient or invalid Android memory headroom"
                                        );
                                    }
                                }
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
                                            "Peanuts Vulkan initialized: {}; window {}x{}, swapchain {}x{} with {} images; Android surface transform {:?}, selected pre-transform {:?}{}",
                                            gpu.physical_device_name(),
                                            window.width().max(0),
                                            window.height().max(0),
                                            swapchain.extent.width,
                                            swapchain.extent.height,
                                            swapchain.image_count,
                                            swapchain.current_transform,
                                            swapchain.pre_transform,
                                            if swapchain.current_transform != swapchain.pre_transform {
                                                " (Android compositor handles display rotation)"
                                            } else if swapchain.application_pre_rotation_required {
                                                " (identity transform unavailable; app-side rotation required)"
                                            } else {
                                                ""
                                            }
                                        );
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan swapchain initialization failed: {error:?}");
                                    }
                                }
                                let graphics_limits = gpu.graphics_device_limits();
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
                                let initial_upload = bringup_batch
                                    .as_ref()
                                    .map_or(4096, |batch| batch.staging_bytes.len() as u64);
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
                                    guest_buffer_upload_cache: GuestGpuUploadCache::default(),
                                    guest_color_target: None,
                                    next_gpu_memory_submission_serial: 1,
                                    pending_gpu_memory_submission_serial: None,
                                    pending_gpu_memory_session_handle: None,
                                    pending_gpu_memory_resource_ids: Vec::new(),
                                    pending_gpu_memory_write_resource_ids: Vec::new(),
                                    in_flight_gpu_memory_submission_serial: None,
                                    guest_texture_resources: Vec::new(),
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
                            let status = if active_title_session_handle().is_some() {
                                let is_back = matches!(
                                    input,
                                    InputEvent::KeyEvent(key)
                                        if key.action() == KeyAction::Down
                                            && u32::from(key.key_code()) == 4
                                );
                                if is_back {
                                    match stop_active_title_session(&mut active_vulkan_window) {
                                        Ok(()) => launcher.status = String::from("TITLE STOPPED"),
                                        Err(error) => launcher.status = error,
                                    }
                                    InputStatus::Handled
                                } else {
                                    handle_android_input_event(
                                        input,
                                        active_title_session_handle(),
                                        touch_width,
                                        touch_height,
                                    )
                                }
                            } else {
                                handle_launcher_input_event(
                                    input,
                                    &mut launcher,
                                    touch_width,
                                    touch_height,
                                )
                            };
                            if frame_pacer.target_fps() != launcher.target_fps {
                                frame_pacer.set_target_fps(launcher.target_fps);
                            }
                            #[cfg(feature = "graphics-diagnostics")]
                            if launcher.diagnostic_requested {
                                launcher.diagnostic_requested = false;
                                let readiness = if active_title_session_handle().is_some() {
                                    Err("STOP THE RUNNING TITLE BEFORE TESTING")
                                } else if let Some(active) = active_vulkan_window.as_ref() {
                                    if active.frame_coordinator.has_queued()
                                        || active.frame_coordinator.has_in_flight()
                                        || active.pending_gpu_memory_submission_serial.is_some()
                                        || active.in_flight_gpu_memory_submission_serial.is_some()
                                    {
                                        Err("WAIT FOR PRIOR GPU SUBMISSIONS TO RETIRE")
                                    } else {
                                        Ok(())
                                    }
                                } else {
                                    Err("VULKAN WINDOW IS NOT READY")
                                };
                                match readiness {
                                    Err(message) => launcher.status = String::from(message),
                                    Ok(()) => {
                                        if let Some(active) = active_vulkan_window.as_ref() {
                                            let report = active._gpu.run_guest_color_target_pitch_diagnostic();
                                            launcher.status = if report.passed() {
                                                String::from("RT0 PITCH TEST PASSED")
                                            } else {
                                                format!(
                                                    "RT0 TEST FAILED: {}",
                                                    report.failure.unwrap_or("CHECK RESULTS")
                                                )
                                            };
                                            if let Some(error) = report.vulkan_error {
                                                eprintln!("Peanuts RT0 graphics diagnostic Vulkan error: {error:?}");
                                            }
                                            launcher.diagnostic_report = Some(report);
                                        }
                                    }
                                }
                            }
                            status
                        }) {}
                    }
                }
                PollEvent::Main(MainEvent::LostFocus | MainEvent::Pause | MainEvent::Stop) => {
                    if let Some(session) = active_title_session_handle() {
                        let _ = reset_title_hid_input(session);
                    }
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    if let Some(session) = active_title_session_handle() {
                        let _ = reset_title_hid_input(session);
                    }
                    if let Err(error) = stop_active_title_session(&mut active_vulkan_window) {
                        eprintln!("Peanuts title session could not be fully stopped during Activity destruction: {error}");
                    }
                    shutdown_active_window(&mut active_vulkan_window);
                    destroy_requested = true;
                }
                PollEvent::Wake | PollEvent::Timeout => {}
                _ => {}
            }
        });

        if destroy_requested { break; }

        if last_storage_access_check.elapsed() >= Duration::from_secs(1) {
            let accessible = storage::shared_storage_root_is_accessible();
            if accessible != launcher.shared_root_accessible {
                launcher.shared_root_accessible = accessible;
                if accessible && launcher.screen == LauncherScreen::Browser {
                    launcher.browser_dir = storage::shared_storage_root();
                    launcher.browser_selected_index = 0;
                    launcher.browser_scroll_offset = 0;
                    launcher.refresh_browser();
                }
                launcher.status = if accessible {
                    String::from("SHARED ROOT REACHABLE; CHILD DIRECTORIES ARE CHECKED SEPARATELY")
                } else {
                    String::from("SHARED ROOT NOT REACHABLE; CHECK ANDROID STORAGE SETTINGS")
                };
            }
            last_storage_access_check = Instant::now();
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

            // A missing/invalid/critical sample closes GPU allocation admission.
            // Existing Vulkan allocations stay alive until normal fence-safe release.
            let requested_gpu_budget = guest_gpu_budget_from_sample(memory_sample).unwrap_or(0);
            if let Some(active) = active_vulkan_window.as_ref() {
                let previous_gpu_budget = active._gpu.tegra_gpu_memory_manager()
                    .map(|manager| manager.total_budget_bytes());
                if let Some(previous) = previous_gpu_budget {
                    if previous != requested_gpu_budget {
                        if let Some(updated) = active._gpu
                            .set_tegra_gpu_memory_budget_limit(requested_gpu_budget)
                        {
                            eprintln!(
                                "Peanuts GPU aggregate budget update: {} -> {} MiB; live={} MiB / {} MiB{}",
                                previous / (1024 * 1024),
                                updated.total_budget_bytes / (1024 * 1024),
                                updated.used_bytes / (1024 * 1024),
                                updated.budget_bytes / (1024 * 1024),
                                if updated.used_bytes > updated.budget_bytes { " (retained live allocations exceed new limit)" } else { "" },
                            );
                        }
                    }
                }
            }
            last_memory_policy_update = Some(now);
        }

        launcher.poll_load_result();
        if !frame_pacer.should_render(Instant::now()) {
            continue;
        }

        // Android event polling remains responsive, but rendering is paced at
        // 60 FPS by default (or 30 FPS when the title policy selects it). On
        // the 120 Hz Phone (3a) display, 60 FPS uses every second refresh and
        // avoids the previous ~120 FPS render loop while preserving FIFO vsync.
        if let Some(active) = active_vulkan_window.as_mut() {
            if active._gpu.swapchain_info().is_some() {
                let clear = [0.012, 0.020, 0.035, 1.0];
                if active_title_session_handle().is_none() {
                    let mut backend = AndroidTitleSessionDrawBackend;
                    let retire = retire_active_frame(active, &mut backend);
                    if matches!(
                        retire,
                        FrameRetireOutcome::Idle
                            | FrameRetireOutcome::Completed { .. }
                            | FrameRetireOutcome::BackendError { .. }
                    ) {
                        active.guest_texture_resources.clear();
                    }
                    let extent = active._gpu.swapchain_info()
                        .map(|info| info.extent)
                        .unwrap_or_default();
                    let overlays = launcher.overlay_rects(extent.width, extent.height);
                    match active._gpu.present_overlay_rects_tracked(clear, &overlays) {
                        Ok(outcome) => {
                            if matches!(
                                outcome.status,
                                SwapchainPresentStatus::OutOfDate | SwapchainPresentStatus::Suboptimal
                            ) {
                                let width = active._window.width().max(0) as u32;
                                let height = active._window.height().max(0) as u32;
                                if width > 0 && height > 0 {
                                    if let Err(error) = active._gpu.create_or_resize_swapchain(width, height) {
                                        eprintln!("Peanuts launcher swapchain recreation failed: {error:?}");
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            eprintln!("Peanuts launcher presentation failed: {:?}", error.error);
                        }
                    }
                } else {
                    let mut backend = AndroidTitleSessionDrawBackend;
                    // Retire the previous submission before advancing guest
                    // CPU state; CPU writes must not race with outstanding GPU
                    // reads from the prior frame.
                    log_retire_outcome(retire_active_frame(active, &mut backend));
                    let guest_cpu_may_advance = !active.frame_coordinator.has_in_flight()
                        && !active.frame_coordinator.has_queued()
                        && active.in_flight_gpu_memory_submission_serial.is_none()
                        && active.pending_gpu_memory_submission_serial.is_none();
                    if guest_cpu_may_advance {
                        if let Some(session_handle) = active_title_session_handle() {
                            let mut step = PeanutsTitleSessionStepReport::default();
                            let status = unsafe {
                                peanuts_title_session_run_slice(
                                    session_handle,
                                    LAUNCHER_INSTRUCTION_BUDGET,
                                    &mut step,
                                )
                            };
                            if status != TITLE_SESSION_OK {
                                step.status = status;
                                pending_title_fault.get_or_insert(step);
                                eprintln!(
                                    "Peanuts guest execution slice failed for session {session_handle}: {status}"
                                );
                            } else if step.process_state == 7 || step.disposition == 4 {
                                pending_title_fault.get_or_insert(step);
                            }
                        }
                    } else {
                        // A queued pre-submit retry or an unretired Vulkan
                        // resource pin owns the previous guest-memory snapshot.
                        // Retry/retire it before allowing another guest CPU slice.
                        eprintln!("Peanuts guest CPU slice paused while prior GPU work remains queued or pinned");
                    }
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
                                    let session_handle = active.frame_coordinator.queued_session_handle()
                                        .filter(|handle| *handle != 0)
                                        .unwrap_or(0);
                                    let texture_groups_result = {
                                        let gpu = &active._gpu;
                                        let texture_resources = &mut active.guest_texture_resources;
                                        prepare_native_guest_textures(
                                            gpu,
                                            texture_resources,
                                            &live_batch,
                                            session_handle,
                                        )
                                    };
                                    match texture_groups_result {
                                        Ok(texture_groups) => {
                                            let result = match active.graphics_executor.as_mut() {
                                                Some(executor) => {
                                                    let tracked = if let Some(target) = active.guest_color_target.as_ref() {
                                                        active._gpu
                                                            .present_graphics_draws_with_native_texture_groups_to_guest_color_target_tracked(
                                                                clear,
                                                                executor,
                                                                &live_batch,
                                                                &native_bindings,
                                                                &texture_groups,
                                                                target,
                                                            )
                                                    } else {
                                                        active._gpu
                                                            .present_graphics_draws_with_native_texture_groups_tracked(
                                                                clear,
                                                                executor,
                                                                &live_batch,
                                                                &native_bindings,
                                                                &texture_groups,
                                                            )
                                                    };
                                                    let outcome = tracked.outcome;
                                                    // The ActiveVulkanWindow owns each image independently;
                                                    // these leases only prevent callers from dropping a
                                                    // referenced owner before the recorded frame is settled.
                                                    drop(tracked.texture_leases);
                                                    Some(outcome)
                                                }
                                                None if live_batch.draws.is_empty() => {
                                                    Some(active._gpu.present_clear_frame_tracked(clear))
                                                }
                                                None => None,
                                            };
                                            Some(result)
                                        }
                                        Err(error) => {
                                            eprintln!("Peanuts guest texture preparation rejected the draw batch: {error}");
                                            active.guest_texture_resources.clear();
                                            Some(None)
                                        }
                                    }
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
                        active.bringup_batch.as_ref(),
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
        }
        if let Some(report) = pending_title_fault {
            let detail = title_execution_failure_detail(report);
            match stop_active_title_session(&mut active_vulkan_window) {
                Ok(()) => {
                    pending_title_fault = None;
                    launcher.status = detail;
                }
                Err(error) => {
                    launcher.status = format!("{detail}; {error}");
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

