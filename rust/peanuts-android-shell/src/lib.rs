//! Rust-only Android NativeActivity entry point.
//!
//! This shell owns Activity lifecycle, touch-operated diagnostics, native input,
//! and Vulkan presentation. Title/package selection remains a separate integration
//! stage; the diagnostics screen runs real core and current-device checks.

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
    title_memory_pool_snapshot,
    reset_title_hid_input, clear_title_hid_touches, update_title_hid_axes,
    update_title_hid_key, update_title_hid_touch, AndroidTitleSessionDrawBackend,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_device::{SwapchainPresentStatus, VulkanAndroidDevice};
use peanuts_graphics_core::diagnostic_ui::{
    DiagnosticEnvironment, DiagnosticLogLevel, DiagnosticPoolUsage, DiagnosticTab,
    DiagnosticUiAction, DiagnosticUiModel,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_memory::AshVulkanBufferMemoryBackend;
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
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};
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

/// Start a short-lived loopback HTTP endpoint so Android's browser can save the
/// diagnostic report into its normal public Downloads area. The file itself is
/// never exposed on the network interface: the listener binds to 127.0.0.1 only.
fn start_local_diagnostic_download(report: String) -> Result<String, String> {
    const SERVER_LIFETIME: Duration = Duration::from_secs(5 * 60);
    const MAX_REQUEST_BYTES: usize = 4096;

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("LOCAL DOWNLOAD LISTENER: {error}"))?;
    listener.set_nonblocking(true)
        .map_err(|error| format!("LOCAL DOWNLOAD SOCKET: {error}"))?;
    let port = listener.local_addr()
        .map_err(|error| format!("LOCAL DOWNLOAD ADDRESS: {error}"))?
        .port();

    std::thread::Builder::new()
        .name("peanuts-log-download".to_owned())
        .spawn(move || {
            let deadline = Instant::now() + SERVER_LIFETIME;
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        let mut request = [0u8; MAX_REQUEST_BYTES];
                        let mut received = 0usize;
                        while received < request.len() {
                            match stream.read(&mut request[received..]) {
                                Ok(0) => break,
                                Ok(count) => {
                                    received += count;
                                    if request[..received].windows(4)
                                        .any(|window| window == b"\\r\\n\\r\\n")
                                    {
                                        break;
                                    }
                                }
                                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                                Err(_) => break,
                            }
                        }

                        let request_text = String::from_utf8_lossy(&request[..received]);
                        let request_line = request_text.lines().next().unwrap_or_default();
                        if request_line.starts_with("GET /peanuts-diagnostics.txt ")
                            || request_line.starts_with("GET / ")
                        {
                            let body = report.as_bytes();
                            let header = format!(
                                "HTTP/1.1 200 OK\\r\\nContent-Type: text/plain; charset=utf-8\\r\\nContent-Length: {}\\r\\nContent-Disposition: attachment; filename=\\"peanuts-diagnostics.txt\\"\\r\\nCache-Control: no-store\\r\\nConnection: close\\r\\n\\r\\n",
                                body.len(),
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(body);
                            let _ = stream.flush();
                            break;
                        }

                        let body = b"Peanuts Atmosphere diagnostics download is ready. Open /peanuts-diagnostics.txt.";
                        let header = format!(
                            "HTTP/1.1 404 Not Found\\r\\nContent-Type: text/plain; charset=utf-8\\r\\nContent-Length: {}\\r\\nConnection: close\\r\\n\\r\\n",
                            body.len(),
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Err(_) => break,
                }
            }
        })
        .map_err(|error| format!("START DOWNLOAD WORKER: {error}"))?;

    Ok(format!("http://127.0.0.1:{port}/peanuts-diagnostics.txt"))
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
mod diagnostic_download_tests {
    use super::*;
    use std::net::TcpStream;

    #[test]
    fn local_download_endpoint_returns_the_complete_report_as_an_attachment() {
        let report = "PEANUTS TEST REPORT\\nRESULTS: 4 PASS / 0 FAIL\\n".to_owned();
        let url = start_local_diagnostic_download(report.clone()).unwrap();
        let address = url.strip_prefix("http://")
            .and_then(|value| value.split('/').next())
            .unwrap();
        let mut stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(
            b"GET /peanuts-diagnostics.txt HTTP/1.1\\r\\nHost: 127.0.0.1\\r\\nConnection: close\\r\\n\\r\\n",
        ).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(response.contains("Content-Disposition: attachment; filename=\\"peanuts-diagnostics.txt\\""));
        assert!(response.ends_with(&report));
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
fn collect_diagnostic_environment(
    gpu: &VulkanAndroidDevice,
    title_active: bool,
) -> DiagnosticEnvironment {
    let swapchain = gpu.swapchain_info();
    let stats = gpu.tegra_gpu_memory_manager().map(|manager| manager.stats());
    let guest_memory_pools = active_title_session_handle()
        .and_then(|handle| title_memory_pool_snapshot(handle).ok())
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
    DiagnosticEnvironment {
        vulkan_ready: true,
        swapchain_ready: swapchain.is_some(),
        swapchain_width: swapchain.map_or(0, |info| info.extent.width),
        swapchain_height: swapchain.map_or(0, |info| info.extent.height),
        swapchain_images: swapchain.map_or(0, |info| info.image_count),
        device_name: gpu.physical_device_name().to_owned(),
        gpu_manager_ready: stats.is_some(),
        gpu_budget_bytes: stats.map_or(0, |value| value.total_budget_bytes),
        gpu_used_bytes: stats.map_or(0, |value| value.used_bytes),
        guest_title_active: title_active,
        guest_memory_pools,
    }
}

#[cfg(target_os = "android")]
fn export_diagnostic_logs(app: &AndroidApp, ui: &mut DiagnosticUiModel) {
    let Some(directory) = app.external_data_path().or_else(|| app.internal_data_path()) else {
        ui.export_failed("ANDROID APP DATA DIRECTORY UNAVAILABLE");
        return;
    };
    if let Err(error) = std::fs::create_dir_all(&directory) {
        ui.export_failed(&format!("CREATE DIRECTORY: {error}"));
        return;
    }
    let path = directory.join("peanuts-diagnostics.txt");
    let report = ui.export_text();
    if let Err(error) = std::fs::write(&path, report.as_bytes()) {
        ui.export_failed(&format!("PRIVATE BACKUP WRITE: {error}"));
        return;
    }
    match start_local_diagnostic_download(report) {
        Ok(url) => {
            ui.export_succeeded(&url);
            eprintln!("Peanuts diagnostics download is ready at {url}");
        }
        Err(error) => ui.export_failed(&error),
    }
}

#[cfg(target_os = "android")]
fn dispatch_diagnostic_ui_action(
    action: DiagnosticUiAction,
    app: &AndroidApp,
    ui: &mut DiagnosticUiModel,
) -> InputStatus {
    match action {
        DiagnosticUiAction::None => InputStatus::Unhandled,
        DiagnosticUiAction::RunAllTests => {
            ui.push_log(DiagnosticLogLevel::Info, "USER STARTED ALL ON-DEVICE DIAGNOSTICS");
            ui.run_all_tests();
            InputStatus::Handled
        }
        DiagnosticUiAction::RunTest(id) => {
            ui.push_log(DiagnosticLogLevel::Info, "USER STARTED ONE ON-DEVICE DIAGNOSTIC");
            ui.run_test(id);
            InputStatus::Handled
        }
        DiagnosticUiAction::ExportLogs => {
            export_diagnostic_logs(app, ui);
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
    app: &AndroidApp,
    ui: &mut DiagnosticUiModel,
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
    let action_status = dispatch_diagnostic_ui_action(action, app, ui);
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

    let mut diagnostic_ui = DiagnosticUiModel::default();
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
                                let graphics_limits = gpu.graphics_device_limits();
                                diagnostic_ui.update_environment(collect_diagnostic_environment(
                                    &gpu,
                                    active_title_session_handle().is_some(),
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
                                &app,
                                &mut diagnostic_ui,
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
                PollEvent::Main(MainEvent::LostFocus | MainEvent::Pause | MainEvent::Stop) => {
                    if let Some(session) = active_title_session_handle() {
                        let _ = reset_title_hid_input(session);
                    }
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    if let Some(session) = active_title_session_handle() {
                        let _ = reset_title_hid_input(session);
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

        let environment_now = Instant::now();
        if last_diagnostic_environment_update.is_none_or(|last| {
            environment_now.saturating_duration_since(last) >= diagnostic_environment_interval
        }) {
            if let Some(active) = active_vulkan_window.as_ref() {
                diagnostic_ui.update_environment(collect_diagnostic_environment(
                    &active._gpu,
                    active_title_session_handle().is_some(),
                ));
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

