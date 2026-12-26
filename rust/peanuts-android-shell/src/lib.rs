//! Rust NativeActivity shell for authenticated title execution and guest rendering.
//!
//! The shell owns Activity/window lifecycle and the Android Vulkan device/swapchain.
//! It coordinates title-session stepping, live guest-frame batching, revision-checked
//! GPU resource preparation, guest draw presentation, and fence-gated resource and
//! syncpoint retirement. The full launcher/library UI and document/SAF selection
//! remain separate Android integration surfaces; CI packaging does not prove A059
//! execution or complete commercial-title compatibility.

#[cfg(target_os = "android")]
mod aaudio_sink;
#[cfg(target_os = "android")]
mod hid_bridge;

#[cfg(target_os = "android")]
use aaudio_sink::{
    set_global_audio_muted, set_global_audio_paused, snapshot_audio_diagnostics, AAudioOutputSink,
};
#[cfg(target_os = "android")]
use android_activity::{AndroidApp, MainEvent, PollEvent};
#[cfg(target_os = "android")]
use android_activity::ndk::native_window::NativeWindow;
#[cfg(target_os = "android")]
use peanuts_graphics_core::android_title_session::{
    guest_memory_auxiliary_backing_bytes,
    active_title_session_handle, attach_title_audio_sink, clear_title_hid_touches,
    guest_memory_committed_bytes, set_guest_memory_backing_budget,
    trim_cached_guest_memory,
    detach_title_audio_sink, last_session_error, run_title_session_slice, stop_title_session,
    write_title_guest_render_target_readbacks, AndroidTitleSessionDrawBackend,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_device::{SwapchainPresentStatus, VulkanAndroidDevice};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_memory::AshVulkanBufferMemoryBackend;
#[cfg(target_os = "android")]
use peanuts_graphics_core::guest_gpu_memory_map::{
    GuestGpuBufferIdentity, GuestGpuUploadCacheKey, GuestGpuUploadRevisionCache,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::guest_process::GuestProcessState;
#[cfg(target_os = "android")]
use peanuts_graphics_core::live_gpu_frame_coordinator::{
    FrameRetireOutcome, LiveTitleDrawBackend, LiveTitleFrameCoordinator,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_shader_spirv::emit_sm53_fadd_spirv_batched;
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_sm53_fadd::{
    lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_vulkan_compute_executor::PersistentSm53FaddExecutor;
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_texture_upload::{TextureDeviceCapabilities, VulkanTextureCache};
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_render_target::{
    GuestRenderTargetImageCache, GuestRenderTargetReadbackBatch,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_vulkan_graphics_pipeline::{
    GuestBufferUploadSpec, MaxwellBringupTriangleFixture, NativeGpuBufferBinding,
    StagedGraphicsDrawBatch, StagedGraphicsDraw, VulkanGraphicsDrawExecutor,
    MAX_GRAPHICS_DRAW_UPLOAD_BYTES,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::parallel_runtime_contracts::{
    GpuAllocationIdentity, GpuWorkKind, PreparedGpuSubmission, ResourceAccess,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::tegra_gpu_memory::{
    GpuMemoryError, TegraGpuMemoryManager,
};
#[cfg(target_os = "android")]
use std::time::{Duration, Instant};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use peanuts_graphics_core::memory_pools::{
    application_cpu_backing_limit_bytes, application_gpu_backing_limit_bytes,
    calculate_memory_pool_plan, clear_active_memory_pools, configure_active_memory_pools,
    set_active_application_usage, set_active_applet_usage,
    active_application_reserved_bytes, MemoryPoolSample, RENDERER_STAGING_RESERVE_BYTES,
};

#[cfg(target_os = "android")]
static SM53_BATCH_DIAGNOSTIC_RAN: AtomicBool = AtomicBool::new(false);
static CUSTOM_VK_GIPA_ADDR: AtomicUsize = AtomicUsize::new(0);
static CUSTOM_VK_IS_TURNIP: AtomicBool = AtomicBool::new(false);
static SHELL_OWNED_SESSION_HANDLE: AtomicU64 = AtomicU64::new(0);
static SHELL_PAUSED: AtomicBool = AtomicBool::new(false);
static SHELL_EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);
static SHELL_MEMORY_TOTAL_BYTES: AtomicU64 = AtomicU64::new(0);
static SHELL_MEMORY_AVAILABLE_BYTES: AtomicU64 = AtomicU64::new(0);
static SHELL_MEMORY_THRESHOLD_BYTES: AtomicU64 = AtomicU64::new(0);
static SHELL_MEMORY_LOW: AtomicBool = AtomicBool::new(false);
static SHELL_MEMORY_LOW_RAM_DEVICE: AtomicBool = AtomicBool::new(false);
static SHELL_APPLET_USAGE_BYTES: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "android")]
fn parse_cpu_list_mask(cpu_list: &str) -> u64 {
    let mut mask = 0u64;
    for segment in cpu_list.trim().split(',') {
        let mut bounds = segment.trim().splitn(2, '-');
        let Some(start) = bounds.next().and_then(|v| v.parse::<usize>().ok()) else {
            continue;
        };
        let end = bounds
            .next()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(start);
        for cpu in start..=end.min(63) {
            if cpu < 64 {
                mask |= 1u64 << cpu;
            }
        }
    }
    mask
}

#[cfg(target_os = "android")]
fn android_cpu_capacity_masks() -> Option<(u64, u64)> {
    let online = std::fs::read_to_string("/sys/devices/system/cpu/online").ok()?;
    let online_mask = parse_cpu_list_mask(&online);
    if online_mask == 0 {
        return None;
    }
    let allowed = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines()
                .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
                .map(parse_cpu_list_mask)
        })
        .unwrap_or(u64::MAX);
    let eligible = online_mask & allowed;
    let mut capacities = Vec::<(usize, u64)>::new();
    for cpu in 0..64 {
        if eligible & (1u64 << cpu) == 0 {
            continue;
        }
        let path = format!("/sys/devices/system/cpu/cpu{cpu}/cpu_capacity");
        let capacity = std::fs::read_to_string(path).ok()?
            .trim().parse::<u64>().ok()?;
        capacities.push((cpu, capacity));
    }
    if capacities.len() < 2 {
        return None;
    }
    let mut ordered = capacities.iter().map(|(_, capacity)| *capacity).collect::<Vec<_>>();
    ordered.sort_unstable();
    let median = ordered[ordered.len() / 2];
    let mut efficiency = 0u64;
    let mut performance = 0u64;
    for (cpu, capacity) in capacities {
        if capacity < median {
            efficiency |= 1u64 << cpu;
        } else {
            performance |= 1u64 << cpu;
        }
    }
    if efficiency == 0 || performance == 0 {
        return None;
    }
    Some((efficiency, performance))
}

#[cfg(target_os = "android")]
fn set_current_thread_cpu_mask(mask: u64) -> bool {
    if mask == 0 {
        return false;
    }
    #[repr(C, align(8))]
    struct CpuSet {
        bits: [u64; 16],
    }
    let mut set = CpuSet { bits: [0; 16] };
    set.bits[0] = mask;
    unsafe extern "C" {
        fn sched_setaffinity(
            pid: core::ffi::c_int,
            cpusetsize: usize,
            mask: *const core::ffi::c_void,
        ) -> core::ffi::c_int;
    }
    unsafe {
        sched_setaffinity(
            0,
            core::mem::size_of::<CpuSet>(),
            (&set as *const CpuSet).cast(),
        ) == 0
    }
}

#[cfg(target_os = "android")]
fn bind_android_render_thread_to_performance_cores() -> bool {
    android_cpu_capacity_masks()
        .map(|(_, performance)| set_current_thread_cpu_mask(performance))
        .unwrap_or(false)
}

fn current_memory_pool_sample() -> MemoryPoolSample {
    MemoryPoolSample {
        total_memory_bytes: SHELL_MEMORY_TOTAL_BYTES.load(Ordering::Acquire),
        available_memory_bytes: SHELL_MEMORY_AVAILABLE_BYTES.load(Ordering::Acquire),
        memory_threshold_bytes: SHELL_MEMORY_THRESHOLD_BYTES.load(Ordering::Acquire),
        low_memory: SHELL_MEMORY_LOW.load(Ordering::Acquire),
        low_ram_device: SHELL_MEMORY_LOW_RAM_DEVICE.load(Ordering::Acquire),
    }
}

const MAX_SHELL_LOG_LINES: usize = 256;

#[derive(Default)]
struct ShellRuntimeTelemetry {
    logs: VecDeque<String>,
    driver_name: String,
    driver_info: String,
    device_name: String,
    using_custom_loader: bool,
    is_turnip: bool,
    swapchain_width: u32,
    swapchain_height: u32,
    frames_presented: u64,
    live_frames_presented: u64,
    live_stage_failures: u64,
    present_errors: u64,
    readback_warnings: u64,
    slices_completed: u64,
    input_events: u64,
    fps_milli: u32,
    avg_frame_us: u32,
    max_frame_us: u32,
    exit_reason: String,
    last_error: String,
}

static SHELL_TELEMETRY: OnceLock<Mutex<ShellRuntimeTelemetry>> = OnceLock::new();

fn telemetry() -> &'static Mutex<ShellRuntimeTelemetry> {
    SHELL_TELEMETRY.get_or_init(|| Mutex::new(ShellRuntimeTelemetry::default()))
}

#[cfg(target_os = "android")]
#[link(name = "log")]
extern "C" {
    fn __android_log_write(
        prio: core::ffi::c_int,
        tag: *const core::ffi::c_char,
        text: *const core::ffi::c_char,
    ) -> core::ffi::c_int;
}

fn push_shell_log(is_error: bool, msg: String) {
    #[cfg(target_os = "android")]
    {
        if let Ok(c_msg) = std::ffi::CString::new(msg.replace('\0', " ")) {
            let prio = if is_error { 6 } else { 4 }; // ANDROID_LOG_ERROR / INFO
            let tag = c"PeanutsShell";
            unsafe {
                let _ = __android_log_write(prio, tag.as_ptr(), c_msg.as_ptr());
            }
        }
    }
    if let Ok(mut t) = telemetry().lock() {
        let level = if is_error { "E" } else { "I" };
        if t.logs.len() >= MAX_SHELL_LOG_LINES {
            t.logs.pop_front();
        }
        t.logs.push_back(format!("[{level}] {msg}"));
        if is_error {
            t.last_error = msg;
        }
    }
}

fn set_shell_exit_reason(reason: impl Into<String>) {
    let text = reason.into();
    if let Ok(mut t) = telemetry().lock() {
        t.exit_reason = text;
    }
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn copy_str_to_out(text: &str, out_ptr: *mut u8, out_cap: usize) -> usize {
    if out_ptr.is_null() || out_cap == 0 {
        return 0;
    }
    let bytes = text.as_bytes();
    let n = bytes.len().min(out_cap);
    if n > 0 {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, n) };
    }
    n
}

#[cfg(target_os = "android")]
const SHELL_SLICE_INSTRUCTION_BUDGET: u64 = 250_000;

#[cfg(target_os = "android")]
const MAX_PIPELINE_CACHE_BYTES: usize = 16 * 1024 * 1024;

#[cfg(target_os = "android")]
const PIPELINE_CACHE_FILE_NAME: &str = "adreno_pipeline_cache.bin";

#[cfg(target_os = "android")]
fn load_pipeline_cache(path: &std::path::Path) -> Vec<u8> {
    peanuts_graphics_core::persistent_cache::load_bounded(path, MAX_PIPELINE_CACHE_BYTES)
        .ok()
        .flatten()
        .unwrap_or_default()
}

#[cfg(target_os = "android")]
fn save_pipeline_cache(path: &std::path::Path, bytes: &[u8]) {
    if let Err(error) = peanuts_graphics_core::persistent_cache::save_atomic(
        path,
        bytes,
        MAX_PIPELINE_CACHE_BYTES,
    ) {
        push_shell_log(true, format!("Vulkan pipeline cache checkpoint failed: {error}"));
    }
}

/// Pins the calling emulation/render thread to the highest-clocked performance
/// cores (e.g. Snapdragon 7s Gen 3's 4× Cortex-A720 @ 2.4-2.5 GHz, avoiding the
/// 4× 1.8 GHz Cortex-A520 efficiency cores on Nothing Phone 3a).
#[cfg(target_os = "android")]
fn pin_thread_to_performance_cores() {
    let mut freqs: Vec<(usize, u64)> = Vec::new();
    for cpu in 0..16usize {
        let p = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq");
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Ok(khz) = text.trim().parse::<u64>() {
                freqs.push((cpu, khz));
            }
        }
    }
    if freqs.len() < 2 {
        return;
    }
    let max_khz = freqs.iter().map(|(_, f)| *f).max().unwrap_or(0);
    // Keep cores within 80% of peak frequency (selects all 4 A720s on SM7635: 2.4 & 2.5 GHz).
    let threshold_khz = max_khz.saturating_mul(80) / 100;
    let perf_cpus: Vec<usize> = freqs
        .iter()
        .filter(|(_, f)| *f >= threshold_khz)
        .map(|(cpu, _)| *cpu)
        .collect();
    if perf_cpus.is_empty() || perf_cpus.len() >= freqs.len() {
        return;
    }
    let mut mask = [0u64; 16]; // 128-byte Linux cpu_set_t on arm64 bionic
    for &cpu in &perf_cpus {
        if cpu < 64 {
            mask[0] |= 1u64 << cpu;
        }
    }
    extern "C" {
        fn sched_setaffinity(pid: i32, cpusetsize: usize, mask: *const u64) -> i32;
    }
    let rc = unsafe { sched_setaffinity(0, core::mem::size_of::<[u64; 16]>(), mask.as_ptr()) };
    if rc == 0 {
        push_shell_log(
            false,
            format!(
                "Pinned emulation thread to performance cores {:?} (threshold >= {} MHz, total {} cores)",
                perf_cpus,
                threshold_khz / 1000,
                freqs.len()
            ),
        );
    } else {
        push_shell_log(
            true,
            format!("sched_setaffinity returned {rc} for cores {:?}", perf_cpus),
        );
    }
}

/// Version of the narrow C ABI used by Android packaging smoke checks.
pub const ANDROID_SHELL_ABI_VERSION: u32 = 2;

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_abi_version() -> u32 {
    ANDROID_SHELL_ABI_VERSION
}

/// Update the latest Android memory sample used by the NativeActivity's
/// Vulkan backing budget. Invalid samples disable new guest GPU allocations.
#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_set_memory_pool_sample(
    total_memory_bytes: u64,
    available_memory_bytes: u64,
    memory_threshold_bytes: u64,
    low_memory: u32,
    low_ram_device: u32,
) {
    let valid = total_memory_bytes != 0
        && available_memory_bytes <= total_memory_bytes
        && memory_threshold_bytes <= total_memory_bytes
        && low_memory <= 1
        && low_ram_device <= 1;
    if !valid {
        SHELL_MEMORY_TOTAL_BYTES.store(0, Ordering::Release);
        SHELL_MEMORY_AVAILABLE_BYTES.store(0, Ordering::Release);
        SHELL_MEMORY_THRESHOLD_BYTES.store(0, Ordering::Release);
        SHELL_MEMORY_LOW.store(true, Ordering::Release);
        SHELL_MEMORY_LOW_RAM_DEVICE.store(false, Ordering::Release);
        clear_active_memory_pools();
        return;
    }
    SHELL_MEMORY_TOTAL_BYTES.store(total_memory_bytes, Ordering::Release);
    SHELL_MEMORY_AVAILABLE_BYTES.store(available_memory_bytes, Ordering::Release);
    SHELL_MEMORY_THRESHOLD_BYTES.store(memory_threshold_bytes, Ordering::Release);
    SHELL_MEMORY_LOW.store(low_memory != 0, Ordering::Release);
    SHELL_MEMORY_LOW_RAM_DEVICE.store(low_ram_device != 0, Ordering::Release);
    let plan = calculate_memory_pool_plan(current_memory_pool_sample(), true);
    if plan.status == 0 {
        if let Err(error) = configure_active_memory_pools(plan) {
            push_shell_log(true, format!("Unable to configure strict memory pools: {error:?}"));
            clear_active_memory_pools();
        } else if let Err(error) = set_active_applet_usage(SHELL_APPLET_USAGE_BYTES.load(Ordering::Acquire)) {
            push_shell_log(true, format!("Unable to restore Applet UI accounting: {error:?}"));
        }
    } else {
        clear_active_memory_pools();
    }
}

/// Set the measured Applet UI footprint reported by the Kotlin home surface.
/// The value is retained across a pressure-triggered memory manager reset.
#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_set_applet_pool_usage(bytes: u64) -> i32 {
    if bytes == 0 { return -1; }
    SHELL_APPLET_USAGE_BYTES.store(bytes, Ordering::Release);
    match set_active_applet_usage(bytes) {
        Ok(_) => 0,
        Err(_) => -12,
    }
}

/// Configures the optional `libadrenotools` custom Vulkan loader entrypoint
/// (`PFN_vkGetInstanceProcAddr`) for subsequent `NativeActivity` Vulkan device
/// creation. Passing null clears back to the system Vulkan loader.
///
/// The owning loader handle in `libpeanuts_vulkan.so` must remain loaded for
/// at least the lifetime of any `VkInstance`/`VkDevice` created from it.
#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_set_vulkan_loader(
    get_instance_proc_addr: *const core::ffi::c_void,
    is_custom: u32,
) {
    if get_instance_proc_addr.is_null() || is_custom == 0 {
        CUSTOM_VK_GIPA_ADDR.store(0, Ordering::Release);
        CUSTOM_VK_IS_TURNIP.store(false, Ordering::Release);
    } else {
        CUSTOM_VK_GIPA_ADDR.store(get_instance_proc_addr as usize, Ordering::Release);
        CUSTOM_VK_IS_TURNIP.store(true, Ordering::Release);
    }
}

/// Hands ownership of an authenticated title session's CPU slice loop and
/// `MainEvent::Destroy` release to `peanuts-android-shell`.
#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_set_session_ownership(session_handle: u64) {
    SHELL_OWNED_SESSION_HANDLE.store(session_handle, Ordering::Release);
    if session_handle != 0 {
        SHELL_EXIT_REQUESTED.store(false, Ordering::Release);
        SHELL_PAUSED.store(false, Ordering::Release);
        if let Ok(mut t) = telemetry().lock() {
            t.exit_reason.clear();
            t.last_error.clear();
            t.frames_presented = 0;
            t.live_frames_presented = 0;
            t.live_stage_failures = 0;
            t.present_errors = 0;
            t.readback_warnings = 0;
            t.slices_completed = 0;
            t.input_events = 0;
            t.fps_milli = 0;
            t.avg_frame_us = 0;
            t.max_frame_us = 0;
        }
        #[cfg(target_os = "android")]
        set_global_audio_paused(false);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_set_audio_muted(muted: u32) {
    #[cfg(target_os = "android")]
    set_global_audio_muted(muted != 0);
    #[cfg(not(target_os = "android"))]
    let _ = muted;
}

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_set_paused(paused: u32) {
    let p = paused != 0;
    SHELL_PAUSED.store(p, Ordering::Release);
    #[cfg(target_os = "android")]
    set_global_audio_paused(p);
}

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_request_exit() {
    SHELL_EXIT_REQUESTED.store(true, Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_copy_logs(out_ptr: *mut u8, out_cap: usize) -> usize {
    let joined = telemetry()
        .lock()
        .map(|t| t.logs.iter().cloned().collect::<Vec<_>>().join("\n"))
        .unwrap_or_default();
    copy_str_to_out(&joined, out_ptr, out_cap)
}

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_copy_status(out_ptr: *mut u8, out_cap: usize) -> usize {
    #[cfg(target_os = "android")]
    let audio = snapshot_audio_diagnostics();
    #[cfg(not(target_os = "android"))]
    let audio_json = "\"audioActive\":false,\"audioSampleRate\":0,\"audioPaused\":false,\"audioMuted\":false,\"audioDisconnected\":false,\"audioXruns\":0,\"audioPartialWrites\":0,\"audioWriteErrors\":0,\"audioLastError\":0";
    #[cfg(target_os = "android")]
    let audio_json = format!(
        "\"audioActive\":{},\"audioSampleRate\":{},\"audioPaused\":{},\"audioMuted\":{},\"audioDisconnected\":{},\"audioXruns\":{},\"audioPartialWrites\":{},\"audioWriteErrors\":{},\"audioLastError\":{}",
        audio.active,
        audio.sample_rate,
        audio.paused,
        audio.muted,
        audio.disconnected,
        audio.xrun_count,
        audio.partial_writes,
        audio.write_errors,
        audio.last_error_code,
    );
    let json = telemetry()
        .lock()
        .map(|t| {
            format!(
                "{{\"deviceName\":\"{}\",\"driverName\":\"{}\",\"driverInfo\":\"{}\",\"usingCustomLoader\":{},\"isTurnip\":{},\"swapchainWidth\":{},\"swapchainHeight\":{},\"framesPresented\":{},\"liveFramesPresented\":{},\"liveStageFailures\":{},\"presentErrors\":{},\"readbackWarnings\":{},\"slicesCompleted\":{},\"inputEvents\":{},\"fps\":{:.2},\"avgFrameMs\":{:.2},\"maxFrameMs\":{:.2},\"paused\":{},\"ownedSessionHandle\":{},\"exitReason\":\"{}\",\"lastError\":\"{}\",{}}}",
                json_escape(&t.device_name),
                json_escape(&t.driver_name),
                json_escape(&t.driver_info),
                t.using_custom_loader,
                t.is_turnip,
                t.swapchain_width,
                t.swapchain_height,
                t.frames_presented,
                t.live_frames_presented,
                t.live_stage_failures,
                t.present_errors,
                t.readback_warnings,
                t.slices_completed,
                t.input_events,
                t.fps_milli as f32 / 1000.0,
                t.avg_frame_us as f32 / 1000.0,
                t.max_frame_us as f32 / 1000.0,
                SHELL_PAUSED.load(Ordering::Acquire),
                SHELL_OWNED_SESSION_HANDLE.load(Ordering::Acquire),
                json_escape(&t.exit_reason),
                json_escape(&t.last_error),
                audio_json,
            )
        })
        .unwrap_or_else(|_| "{}".to_owned());
    copy_str_to_out(&json, out_ptr, out_cap)
}

#[cfg(target_os = "android")]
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

#[cfg(target_os = "android")]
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

        // Build a replacement off to the side. It is not published in the
        // revision cache until the entire upload and native-range validation pass.
        let allocation = manager.allocate(byte_len, 16, ResourceAccess::ReadOnly)
            .map_err(|error| format!("native guest buffer allocation failed: {error:?}"))?;
        if let Err(error) = manager.write_cpu(allocation, 0, bytes) {
            let _ = manager.release(allocation);
            return Err(format!("native guest buffer upload failed: {error:?}"));
        }
        let resolved = match manager.resolve_native_gpu_address(
            allocation.gpu_virtual_address,
            byte_len,
            ResourceAccess::ReadOnly,
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                let _ = manager.release(allocation);
                return Err(format!("new native guest buffer validation failed: {error:?}"));
            }
        };
        if resolved.allocation != allocation
            || resolved.allocation_offset != 0
            || resolved.requested_bytes != byte_len
            || resolved.contiguous_bytes < byte_len
            || resolved.native_handle == 0
            || resolved.native_byte_len < byte_len
        {
            let _ = manager.release(allocation);
            return Err("new native guest buffer does not cover the exact guest upload".to_owned());
        }

        if let Some(previous) = self.revisions.insert(key, content_revision, allocation) {
            self.retired.push(previous);
        }
        if self.revisions.len() > MAX_GUEST_GPU_UPLOAD_CACHE_ENTRIES {
            if let Some(oldest) = self.revisions.remove_oldest_except(key) {
                self.retired.push(oldest);
            }
        }
        Ok(allocation)
    }

    fn retire_other_sessions(&mut self, session_handle: u64) {
        self.retired.extend(self.revisions.remove_other_sessions(session_handle));
    }

    fn collect_retired(
        &mut self,
        manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
    ) {
        let retired = core::mem::take(&mut self.retired);
        for allocation in retired {
            match manager.release(allocation) {
                Ok(()) | Err(GpuMemoryError::StaleAllocation) => {}
                Err(GpuMemoryError::AllocationInUse) => self.retired.push(allocation),
                Err(error) => {
                    eprintln!("Peanuts deferred native GPU buffer release failed: {error:?}");
                    self.retired.push(allocation);
                }
            }
        }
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
    let mut bindings = Vec::new();
    bindings.try_reserve(batch.draws.len().saturating_mul(2))
        .map_err(|_| "native GPU binding list allocation failed".to_owned())?;
    for draw in &batch.draws {
        for spec in &draw.plan.vertex_uploads {
            append_native_binding(manager, cache, session_handle, batch, draw, spec, &mut bindings)?;
        }
        if let Some(spec) = draw.plan.index_upload.as_ref() {
            append_native_binding(manager, cache, session_handle, batch, draw, spec, &mut bindings)?;
        }
    }
    Ok(bindings)
}

#[cfg(target_os = "android")]
fn prepare_native_gpu_submission(
    gpu: &mut VulkanAndroidDevice,
    guest_buffer_upload_cache: &mut GuestGpuUploadCache,
    pending_gpu_memory_submission_serial: &mut Option<u64>,
    pending_gpu_memory_session_handle: &mut Option<u64>,
    next_gpu_memory_submission_serial: &u64,
    session_handle: u64,
    batch: &StagedGraphicsDrawBatch,
) -> Result<Vec<NativeGpuBufferBinding>, String> {
    if session_handle == 0 {
        return Err("production guest draw rejected: queued batch has no authenticated title session".to_owned());
    }
    let manager = gpu.tegra_gpu_memory_manager()
        .ok_or_else(|| "production guest draw rejected: device-owned native GPU memory manager is unavailable".to_owned())?;

    // A pre-submit OutOfDate retry may outlive its title session. The frame
    // coordinator replaces stale queued batches when the active session changes;
    // cancel the corresponding prepared Vulkan-memory submission before pinning
    // the replacement batch, otherwise the new buffers would not be fenced.
    if let Some(serial) = *pending_gpu_memory_submission_serial {
        if *pending_gpu_memory_session_handle != Some(session_handle) {
            manager.cancel_submission(serial)
                .map_err(|error| format!("stale queued native GPU submission cancellation failed: {error:?}"))?;
            *pending_gpu_memory_submission_serial = None;
            *pending_gpu_memory_session_handle = None;
        }
    }

    guest_buffer_upload_cache.retire_other_sessions(session_handle);
    if batch.draws.is_empty() {
        guest_buffer_upload_cache.collect_retired(manager);
        return Ok(Vec::new());
    }
    let bindings = native_bindings_for_batch(
        manager, guest_buffer_upload_cache, session_handle, batch,
    )?;
    if bindings.is_empty() {
        return Err("production guest draw rejected: no native vertex/index buffers were resolved".to_owned());
    }
    if pending_gpu_memory_submission_serial.is_none() {
        let mut resource_ids: Vec<u64> = bindings.iter()
            .map(|binding| binding.allocation.resource_id)
            .collect();
        resource_ids.sort_unstable();
        resource_ids.dedup();
        let serial = *next_gpu_memory_submission_serial;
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
        *pending_gpu_memory_submission_serial = Some(serial);
        *pending_gpu_memory_session_handle = Some(session_handle);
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
    let Some(serial) = active.pending_gpu_memory_submission_serial.take() else {
        active.pending_gpu_memory_session_handle = None;
        return;
    };
    active.pending_gpu_memory_session_handle = None;
    let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
        eprintln!("Native GPU manager disappeared with a prepared submission {serial}");
        active.in_flight_gpu_memory_submission_serial = Some(serial);
        return;
    };
    if submitted {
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
    } else if let Err(error) = manager.cancel_submission(serial) {
        eprintln!("Unsubmitted native GPU submission {serial} cancellation failed: {error:?}");
        active.in_flight_gpu_memory_submission_serial = Some(serial);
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
        active.guest_buffer_upload_cache.retire_other_sessions(current_session.unwrap_or(0));
        active.guest_buffer_upload_cache.collect_retired(manager);
    }
}

#[cfg(target_os = "android")]
struct ActiveVulkanWindow {
    frame_coordinator: LiveTitleFrameCoordinator,
    graphics_executor: Option<VulkanGraphicsDrawExecutor>,
    bringup_batch: Option<StagedGraphicsDrawBatch>,
    texture_cache: Option<VulkanTextureCache>,
    guest_render_target_cache: Option<GuestRenderTargetImageCache>,
    guest_buffer_upload_cache: GuestGpuUploadCache,
    next_gpu_memory_submission_serial: u64,
    pending_gpu_memory_submission_serial: Option<u64>,
    pending_gpu_memory_session_handle: Option<u64>,
    in_flight_gpu_memory_submission_serial: Option<u64>,
    audio_sink: Option<AAudioOutputSink>,
    audio_open_failed: bool,
    attached_audio_session: Option<u64>,
    pipeline_cache_path: Option<std::path::PathBuf>,
    _gpu: VulkanAndroidDevice,
    _window: NativeWindow,
}

#[cfg(target_os = "android")]
fn sync_active_audio_sink(active: &mut ActiveVulkanWindow, session_handle: Option<u64>) {
    let Some(handle) = session_handle else {
        active.attached_audio_session = None;
        return;
    };
    let audio_diag = snapshot_audio_diagnostics();
    if active.attached_audio_session == Some(handle) {
        if audio_diag.disconnected {
            push_shell_log(true, "AAudio stream disconnected; reopening output stream".to_owned());
            let _ = detach_title_audio_sink(handle);
            active.attached_audio_session = None;
            active.audio_open_failed = false;
        } else {
            return;
        }
    }
    if active.audio_sink.is_none() && !active.audio_open_failed {
        match AAudioOutputSink::open(48_000) {
            Ok(sink) => {
                push_shell_log(
                    false,
                    format!(
                        "AAudio initialized: {} Hz stereo i16 (shared, low-latency)",
                        peanuts_graphics_core::horizon_audren::AudrenAudioSink::sample_rate(&sink),
                    ),
                );
                active.audio_sink = Some(sink);
            }
            Err(error) => {
                push_shell_log(true, format!("AAudio initialization failed: {error}"));
                active.audio_open_failed = true;
                return;
            }
        }
    }
    if let Some(sink) = active.audio_sink.take() {
        match attach_title_audio_sink(handle, Box::new(sink)) {
            Ok(()) => {
                active.attached_audio_session = Some(handle);
                push_shell_log(false, format!("AAudio sink attached to title session {handle}"));
            }
            Err(status) => {
                let detail = last_session_error();
                push_shell_log(
                    true,
                    format!(
                        "AAudio sink attach failed for title session {handle}: status {status} ({detail})"
                    ),
                );
                active.attached_audio_session = None;
                // Stop retry storming every ~8ms when session rejects audio attachment.
                active.audio_open_failed = true;
            }
        }
    }
}

#[cfg(target_os = "android")]
fn release_owned_title_session(reason: Option<String>) {
    let handle = SHELL_OWNED_SESSION_HANDLE.swap(0, Ordering::AcqRel);
    if let Some(r) = reason {
        set_shell_exit_reason(r);
    }
    if handle != 0 {
        let _ = clear_title_hid_touches(handle);
        let _ = detach_title_audio_sink(handle);
        match stop_title_session(handle) {
            Ok(()) => push_shell_log(false, format!("Released title session {handle}")),
            Err(status) => push_shell_log(
                true,
                format!("Failed to release title session {handle}: status {status} ({})", last_session_error()),
            ),
        }
    }
}

#[cfg(target_os = "android")]
fn refresh_shared_backing_budgets(gpu: &VulkanAndroidDevice, session_handle: u64) {
    let plan = calculate_memory_pool_plan(current_memory_pool_sample(), true);
    if plan.status == 0 {
        if let Err(error) = configure_active_memory_pools(plan) {
            push_shell_log(true, format!("Unable to refresh strict memory pools: {error:?}"));
            clear_active_memory_pools();
        } else if let Err(error) = set_active_applet_usage(SHELL_APPLET_USAGE_BYTES.load(Ordering::Acquire)) {
            push_shell_log(true, format!("Unable to refresh Applet UI accounting: {error:?}"));
        }
    } else {
        clear_active_memory_pools();
    }
    let gpu_committed_bytes = gpu.guest_gpu_memory_used_bytes().unwrap_or(0);
    let guest_auxiliary_bytes = guest_memory_auxiliary_backing_bytes(session_handle).unwrap_or(0);
    let auxiliary_application_bytes = active_application_reserved_bytes();
    let requested_cpu = application_cpu_backing_limit_bytes(
        plan,
        gpu_committed_bytes
            .saturating_add(guest_auxiliary_bytes)
            .saturating_add(auxiliary_application_bytes),
        RENDERER_STAGING_RESERVE_BYTES,
    );
    let committed_cpu_bytes = match set_guest_memory_backing_budget(session_handle, requested_cpu) {
        Ok((_, applied, committed)) => {
            if applied < requested_cpu {
                push_shell_log(
                    false,
                    format!(
                        "CPU guest backing held at {} MiB ({} MiB committed; Vulkan owns {} MiB)",
                        applied / (1024 * 1024),
                        committed / (1024 * 1024),
                        gpu_committed_bytes / (1024 * 1024),
                    ),
                );
            }
            committed
        }
        Err(status) => {
            push_shell_log(true, format!("Unable to refresh CPU guest backing limit: status {status}"));
            guest_memory_committed_bytes(session_handle).unwrap_or(0)
        }
    };
    let requested_gpu = application_gpu_backing_limit_bytes(
        plan,
        committed_cpu_bytes
            .saturating_add(guest_auxiliary_bytes)
            .saturating_add(active_application_reserved_bytes()),
        RENDERER_STAGING_RESERVE_BYTES,
    );
    if let Some(applied) = gpu.set_guest_gpu_memory_budget(requested_gpu) {
        if applied < requested_gpu {
            push_shell_log(
                false,
                format!(
                    "GPU guest backing held at {} MiB ({} MiB CPU committed)",
                    applied / (1024 * 1024),
                    committed_cpu_bytes / (1024 * 1024),
                ),
            );
        }
    }
    let live_gpu_committed = gpu.guest_gpu_memory_used_bytes().unwrap_or(gpu_committed_bytes);
    // CPU guest pages and Tegra buffer backing are the baseline. The fixed
    // renderer envelope is held back by both backing-budget calculations and
    // is consumed only by the per-resource Application leases in the graphics
    // staging and sampled-image paths; do not charge it twice here.
    let guest_auxiliary_bytes = guest_memory_auxiliary_backing_bytes(session_handle)
        .unwrap_or(guest_auxiliary_bytes);
    let application_used = committed_cpu_bytes
        .saturating_add(guest_auxiliary_bytes)
        .saturating_add(live_gpu_committed);
    if let Err(error) = set_active_application_usage(application_used) {
        push_shell_log(
            true,
            format!(
                "Live Application-pool accounting rejected {} MiB: {error:?}",
                application_used / (1024 * 1024),
            ),
        );
    }
}

#[cfg(target_os = "android")]
fn step_owned_title_session(active: &mut ActiveVulkanWindow) {
    let handle = SHELL_OWNED_SESSION_HANDLE.load(Ordering::Acquire);
    if handle == 0 || SHELL_PAUSED.load(Ordering::Acquire) {
        return;
    }
    refresh_shared_backing_budgets(&active._gpu, handle);
    match run_title_session_slice(handle, SHELL_SLICE_INSTRUCTION_BUDGET) {
        Ok(outcome) => {
            refresh_shared_backing_budgets(&active._gpu, handle);
            if let Ok(mut t) = telemetry().lock() {
                t.slices_completed = outcome.slices_completed;
            }
            if outcome.slices_completed == 1 || outcome.slices_completed % 120 == 0 {
                push_shell_log(
                    false,
                    format!(
                        "CPU slice {}: state={}, thread={}, disp={}",
                        outcome.slices_completed,
                        outcome.process_state,
                        outcome.thread_id,
                        outcome.disposition
                    ),
                );
            }
            if outcome.process_state == GuestProcessState::Stopped as u32 {
                push_shell_log(false, format!("Title session {handle} stopped cleanly"));
                if active.attached_audio_session == Some(handle) {
                    active.attached_audio_session = None;
                }
                release_owned_title_session(Some("Guest process exited cleanly.".to_owned()));
            } else if outcome.process_state == GuestProcessState::Faulted as u32 {
                let detail = last_session_error();
                let msg = if detail.is_empty() {
                    format!("Guest process faulted (thread {}, disp {}).", outcome.thread_id, outcome.disposition)
                } else {
                    format!("Guest process faulted (thread {}, disp {}): {detail}", outcome.thread_id, outcome.disposition)
                };
                push_shell_log(true, msg.clone());
                if active.attached_audio_session == Some(handle) {
                    active.attached_audio_session = None;
                }
                release_owned_title_session(Some(msg));
            }
        }
        Err(status) => {
            let detail = last_session_error();
            let msg = if detail.is_empty() {
                format!("Guest CPU slice failed with status {status}")
            } else {
                format!("Guest CPU slice failed (status {status}): {detail}")
            };
            push_shell_log(true, msg.clone());
            if active.attached_audio_session == Some(handle) {
                active.attached_audio_session = None;
            }
            release_owned_title_session(Some(msg));
        }
    }
}

#[cfg(target_os = "android")]
fn log_retire_outcome(outcome: FrameRetireOutcome) {
    match outcome {
        FrameRetireOutcome::Idle => {}
        FrameRetireOutcome::Completed { session_handle, fences } => {
            push_shell_log(
                false,
                format!("GPU frame retired for session {session_handle}: {} fence(s)", fences.len()),
            );
        }
        FrameRetireOutcome::FenceFailed { session_handle, submission_count, error } => {
            push_shell_log(
                true,
                format!("GPU fence wait pending for session {session_handle} ({submission_count} submission(s)): {error}"),
            );
        }
        FrameRetireOutcome::BackendError { session_handle, error } => {
            push_shell_log(
                true,
                format!("GPU completion ack failed for session {session_handle}: {error}"),
            );
        }
    }
}

#[cfg(target_os = "android")]
fn retire_active_frame(
    active: &mut ActiveVulkanWindow,
    backend: &mut AndroidTitleSessionDrawBackend,
) -> FrameRetireOutcome {
    let in_flight_session = active.frame_coordinator.in_flight_session_handle();
    let outcome = active.frame_coordinator.retire_in_flight(
        || {
            // Only a failed/pending fence wait proves the GPU is NOT done and
            // must retain the in-flight frame lease.
            active._gpu.wait_for_in_flight_frame()?;
            if let (Some(session_handle), Some(readbacks)) = (
                in_flight_session,
                active._gpu.guest_render_target_readbacks_after_fence()?,
            ) {
                // Once the fence has signaled, a stale content_revision means the
                // guest CPU already overwrote the page; log and continue instead of
                // pinning the coordinator and freezing live draws permanently.
                if let Err(status) = write_title_guest_render_target_readbacks(session_handle, &readbacks) {
                    if let Ok(mut t) = telemetry().lock() {
                        t.readback_warnings = t.readback_warnings.saturating_add(1);
                    }
                    push_shell_log(
                        true,
                        format!(
                            "Render-target readback skipped after completed fence (session {session_handle}, status {status:?}): {}",
                            last_session_error()
                        ),
                    );
                }
            }
            active._gpu.retire_guest_render_target_resources_after_fence()?;
            Ok::<(), ash::vk::Result>(())
        },
        backend,
    );
    if matches!(
        &outcome,
        FrameRetireOutcome::Completed { .. } | FrameRetireOutcome::BackendError { .. }
    ) {
        if let Some(serial) = active.in_flight_gpu_memory_submission_serial.take() {
            if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
                match manager.complete_submission(serial) {
                    Ok(_) => {}
                    Err(error) => {
                        push_shell_log(true, format!("Native GPU submission {serial} fence retirement failed: {error:?}"));
                        active.in_flight_gpu_memory_submission_serial = Some(serial);
                    }
                }
            } else {
                active.in_flight_gpu_memory_submission_serial = Some(serial);
            }
        }
    }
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
    let in_flight_session = active.frame_coordinator.in_flight_session_handle();
    let outcome = active.frame_coordinator.finish_and_cancel_all(
        || {
            active._gpu.wait_for_in_flight_frame()?;
            if let (Some(session_handle), Some(readbacks)) = (
                in_flight_session,
                active._gpu.guest_render_target_readbacks_after_fence()?,
            ) {
                if let Err(status) = write_title_guest_render_target_readbacks(session_handle, &readbacks) {
                    push_shell_log(
                        true,
                        format!(
                            "Shutdown render-target readback skipped (session {session_handle}, status {status:?}): {}",
                            last_session_error()
                        ),
                    );
                }
            }
            active._gpu.retire_guest_render_target_resources_after_fence()?;
            Ok::<(), ash::vk::Result>(())
        },
        backend,
    );
    if matches!(
        &outcome,
        FrameRetireOutcome::Completed { .. } | FrameRetireOutcome::BackendError { .. }
    ) {
        if let Some(serial) = active.in_flight_gpu_memory_submission_serial.take() {
            if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
                match manager.complete_submission(serial) {
                    Ok(_) => {}
                    Err(error) => {
                        push_shell_log(true, format!("Native GPU submission {serial} shutdown retirement failed: {error:?}"));
                        active.in_flight_gpu_memory_submission_serial = Some(serial);
                    }
                }
            } else {
                active.in_flight_gpu_memory_submission_serial = Some(serial);
            }
        }
    }
    if let Some(serial) = active.pending_gpu_memory_submission_serial.take() {
        active.pending_gpu_memory_session_handle = None;
        if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
            if let Err(error) = manager.cancel_submission(serial) {
                push_shell_log(true, format!("Queued native GPU submission {serial} shutdown cancellation failed: {error:?}"));
            }
        }
    }
    if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
        active.guest_buffer_upload_cache.collect_retired(manager);
    }
    outcome
}

#[cfg(target_os = "android")]
fn shutdown_active_window(active_vulkan_window: &mut Option<ActiveVulkanWindow>) {
    if let Some(active) = active_vulkan_window.as_mut() {
        if let Some(handle) = active.attached_audio_session.take() {
            if let Err(status) = detach_title_audio_sink(handle) {
                push_shell_log(
                    true,
                    format!("AAudio sink detach failed for title session {handle}: status {status}"),
                );
            }
        }
        drop(active.audio_sink.take());
        let mut backend = AndroidTitleSessionDrawBackend;
        let outcome = finish_active_frame(active, &mut backend);
        log_retire_outcome(outcome);
        if let (Some(ref path), Some(ref executor)) = (&active.pipeline_cache_path, &active.graphics_executor) {
            if let Ok(bytes) = executor.export_pipeline_cache_bytes() {
                if !bytes.is_empty() {
                    save_pipeline_cache(path, &bytes);
                    push_shell_log(false, format!("Saved Vulkan pipeline cache ({} bytes)", bytes.len()));
                }
            }
        }
    }
    drop(active_vulkan_window.take());
}

#[cfg(target_os = "android")]
fn record_frame_timing(
    window_start: &mut Instant,
    window_frames: &mut u32,
    window_sum_us: &mut u64,
    window_max_us: &mut u32,
    frame_us: u32,
    live: bool,
) {
    *window_frames = window_frames.saturating_add(1);
    *window_sum_us = window_sum_us.saturating_add(frame_us as u64);
    if frame_us > *window_max_us {
        *window_max_us = frame_us;
    }
    let elapsed = window_start.elapsed();
    if let Ok(mut t) = telemetry().lock() {
        t.frames_presented = t.frames_presented.saturating_add(1);
        if live {
            t.live_frames_presented = t.live_frames_presented.saturating_add(1);
        }
        if elapsed >= Duration::from_millis(500) && *window_frames > 0 {
            let secs = elapsed.as_secs_f64().max(0.001);
            t.fps_milli = ((*window_frames as f64 / secs) * 1000.0).round() as u32;
            t.avg_frame_us = (*window_sum_us / (*window_frames as u64)) as u32;
            t.max_frame_us = *window_max_us;
            *window_start = Instant::now();
            *window_frames = 0;
            *window_sum_us = 0;
            *window_max_us = 0;
        }
    }
}

/// Install a process-wide panic hook that persists the last Rust NativeActivity
/// panic to app-private storage before delegating to Rust's normal hook. This
/// also runs with panic=abort, where unwinding is disabled but the panic hook
/// still executes before process termination.
#[cfg(target_os = "android")]
fn install_persistent_native_panic_hook(app_data_path: Option<std::path::PathBuf>) {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    let Some(app_data_path) = app_data_path else {
        return;
    };
    let log_path = app_data_path.join("logs").join("last_rust_crash.log");
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0);
        let message = format!(
            "[unix_ms={timestamp}] RUST NATIVEACTIVITY PANIC\n{panic_info}\n"
        );
        let bytes = message.as_bytes();
        const MAX_PERSISTED_PANIC_BYTES: usize = 512 * 1024;
        let start = bytes.len().saturating_sub(MAX_PERSISTED_PANIC_BYTES);
        let mut start = start;
        while start < bytes.len() && (bytes[start] & 0xC0) == 0x80 {
            start += 1;
        }
        // Every filesystem operation in a panic hook is best-effort and must
        // never panic again or obscure the original failure.
        let _ = fs::create_dir_all(log_path.parent().unwrap_or(&app_data_path));
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&log_path)
        {
            let _ = file.write_all(&bytes[start..]);
            let _ = file.sync_all();
        }
        previous_hook(panic_info);
    }));
}

/// Android NativeActivity calls this exported Rust-ABI entry point on its
/// dedicated app thread. Rendering is initialized only while a native window
/// is available; Vulkan objects are destroyed on TerminateWindow before the
/// Activity releases that window.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    let performance_affinity_applied = bind_android_render_thread_to_performance_cores();
    install_persistent_native_panic_hook(app.internal_data_path());
    push_shell_log(
        false,
        if performance_affinity_applied {
            "NativeActivity render/event thread bound to the detected high-capacity CPU cluster".to_owned()
        } else {
            "CPU affinity unavailable; Android scheduler retains control of the render/event thread".to_owned()
        },
    );
    let mut destroy_requested = false;
    let mut native_window_available = app.native_window().is_some();
    let mut input_events_seen = 0_u64;
    let mut active_vulkan_window: Option<ActiveVulkanWindow> = None;
    let mut hat_dpad_tracker = hid_bridge::HatDpadTracker::new();
    let mut last_input_session: Option<u64> = None;
    let mut frame_window_start = Instant::now();
    let mut frame_window_count = 0_u32;
    let mut frame_window_sum_us = 0_u64;
    let mut frame_window_max_us = 0_u32;

    push_shell_log(
        false,
        format!(
            "Peanuts Rust shell started (ABI={}, owned_session={})",
            ANDROID_SHELL_ABI_VERSION,
            SHELL_OWNED_SESSION_HANDLE.load(Ordering::Acquire)
        ),
    );
    pin_thread_to_performance_cores();

    while !destroy_requested {
        if SHELL_EXIT_REQUESTED.swap(false, Ordering::AcqRel) {
            push_shell_log(false, "Clean exit requested by player overlay".to_owned());
            shutdown_active_window(&mut active_vulkan_window);
            release_owned_title_session(Some("Exited cleanly via game menu.".to_owned()));
            break;
        }
        let poll_timeout = if SHELL_PAUSED.load(Ordering::Acquire) {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(8)
        };
        app.poll_events(Some(poll_timeout), |event| {
            match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    shutdown_active_window(&mut active_vulkan_window);
                    native_window_available = app.native_window().is_some();
                    if let Some(window) = app.native_window() {
                        let custom_gipa = CUSTOM_VK_GIPA_ADDR.load(Ordering::Acquire);
                        // SAFETY: window is an acquired NativeWindow retained in ActiveVulkanWindow.
                        let device_result = unsafe {
                            match VulkanAndroidDevice::create_with_loader_addr(
                                window.ptr().cast(),
                                custom_gipa,
                            ) {
                                Ok(gpu) => Ok(gpu),
                                Err(error) if custom_gipa != 0 => {
                                    push_shell_log(
                                        true,
                                        format!("Custom Turnip Vulkan init failed ({error:?}); falling back to system Vulkan loader"),
                                    );
                                    VulkanAndroidDevice::create_with_loader_addr(
                                        window.ptr().cast(),
                                        0,
                                    )
                                }
                                Err(error) => Err(error),
                            }
                        };
                        match device_result {
                            Ok(mut gpu) => {
                                push_shell_log(
                                    false,
                                    format!(
                                        "Vulkan device: {} | driver={} ({}) | custom_loader={} | turnip={}",
                                        gpu.physical_device_name(),
                                        gpu.driver_name(),
                                        gpu.driver_info(),
                                        gpu.is_using_custom_loader(),
                                        gpu.is_turnip_driver(),
                                    ),
                                );
                                if let Ok(mut t) = telemetry().lock() {
                                    t.device_name = gpu.physical_device_name().to_owned();
                                    t.driver_name = gpu.driver_name().to_owned();
                                    t.driver_info = gpu.driver_info().to_owned();
                                    t.using_custom_loader = gpu.is_using_custom_loader();
                                    t.is_turnip = gpu.is_turnip_driver();
                                }
                                // CPU guest pages and Vulkan guest-resource backing share
                                // one Android-derived Application envelope. There is no static
                                // CPU/GPU split: each limit is computed from current commitments
                                // and the renderer staging reserve before either side allocates.
                                let memory_plan = calculate_memory_pool_plan(
                                    current_memory_pool_sample(),
                                    true,
                                );
                                let cpu_committed_bytes = active_title_session_handle()
                                    .and_then(|handle| guest_memory_committed_bytes(handle).ok())
                                    .unwrap_or(0);
                                let guest_auxiliary_bytes = active_title_session_handle()
                                    .and_then(|handle| guest_memory_auxiliary_backing_bytes(handle).ok())
                                    .unwrap_or(0);
                                let guest_gpu_budget = application_gpu_backing_limit_bytes(
                                    memory_plan,
                                    cpu_committed_bytes
                                        .saturating_add(guest_auxiliary_bytes)
                                        .saturating_add(active_application_reserved_bytes()),
                                    RENDERER_STAGING_RESERVE_BYTES,
                                );
                                if memory_plan.status == 0 && guest_gpu_budget >= 4096 {
                                    if let Err(error) = gpu.create_owned_tegra_gpu_memory_manager(
                                        0x4000_0000,
                                        4096,
                                        guest_gpu_budget / 4096,
                                        guest_gpu_budget,
                                    ) {
                                        push_shell_log(true, format!("Native guest GPU memory manager unavailable: {error:?}"));
                                    } else {
                                        push_shell_log(false, format!(
                                            "Dynamic Vulkan guest backing budget: {} MiB ({} MiB CPU committed; {} MiB renderer reserve)",
                                            guest_gpu_budget / (1024 * 1024),
                                            cpu_committed_bytes / (1024 * 1024),
                                            RENDERER_STAGING_RESERVE_BYTES / (1024 * 1024),
                                        ));
                                    }
                                } else {
                                    push_shell_log(true, format!(
                                        "Native guest GPU allocations disabled by Android memory plan (status={}, available={} MiB)",
                                        memory_plan.status,
                                        memory_plan.available_memory_bytes / (1024 * 1024),
                                    ));
                                }
                                // Run heavy GPU smoke tests ONLY in standalone bring-up mode so
                                // launching a game never stalls window initialization.
                                let is_bringup = SHELL_OWNED_SESSION_HANDLE.load(Ordering::Acquire) == 0;
                                if is_bringup {
                                    match smoke_test_tegra_gpu_memory_ownership(&gpu) {
                                        Ok(()) => push_shell_log(false, "Tegra GPU backing/VA lifecycle smoke passed".to_owned()),
                                        Err(error) => push_shell_log(true, format!("Tegra GPU backing/VA lifecycle smoke failed: {error}")),
                                    }
                                    if !SM53_BATCH_DIAGNOSTIC_RAN.swap(true, Ordering::AcqRel) {
                                        if let Err(error) = smoke_test_sm53_fadd_batched_compute(&gpu)
                                            .map(|summary| {
                                                push_shell_log(
                                                    false,
                                                    format!(
                                                        "Persistent SM53 executor passed: {} batches, {} lanes, {} workgroups, peak in-flight {}, R3 first=0x{:08x}, last=0x{:08x}",
                                                        summary.batches_submitted,
                                                        summary.lane_count,
                                                        summary.workgroup_count_x,
                                                        summary.peak_in_flight,
                                                        summary.first_lane_r3_bits,
                                                        summary.last_lane_r3_bits
                                                    ),
                                                );
                                            })
                                        {
                                            push_shell_log(true, format!("SM53 batched Vulkan dispatch failed: {error}"));
                                            SM53_BATCH_DIAGNOSTIC_RAN.store(false, Ordering::Release);
                                        }
                                    }
                                }
                                let width = window.width().max(0) as u32;
                                let height = window.height().max(0) as u32;
                                match gpu.create_or_resize_swapchain_with_depth(width, height, true) {
                                    Ok(swapchain) => {
                                        if let Ok(mut t) = telemetry().lock() {
                                            t.swapchain_width = swapchain.extent.width;
                                            t.swapchain_height = swapchain.extent.height;
                                        }
                                        push_shell_log(
                                            false,
                                            format!(
                                                "Vulkan initialized: {}; swapchain {}x{} with {} images",
                                                gpu.physical_device_name(),
                                                swapchain.extent.width,
                                                swapchain.extent.height,
                                                swapchain.image_count
                                            ),
                                        );
                                    }
                                    Err(error) => {
                                        push_shell_log(true, format!("Vulkan swapchain initialization failed ({width}x{height}): {error:?}"));
                                    }
                                }
                                let graphics_limits = gpu.graphics_device_limits();
                                let bringup_batch = if is_bringup {
                                    match MaxwellBringupTriangleFixture::new()
                                        .decode_and_stage(&graphics_limits)
                                    {
                                        Ok(batch) => Some(batch),
                                        Err(error) => {
                                            push_shell_log(true, format!("Maxwell bring-up draw decode failed: {error}"));
                                            None
                                        }
                                    }
                                } else {
                                    None
                                };
                                let texture_cache = match gpu.create_texture_cache() {
                                    Ok(cache) => Some(cache),
                                    Err(error) => {
                                        push_shell_log(true, format!("Vulkan guest texture cache unavailable: {error:?}"));
                                        None
                                    }
                                };
                                let guest_render_target_cache = Some(gpu.create_guest_render_target_cache());
                                let initial_upload = bringup_batch
                                    .as_ref()
                                    .map_or(4096, |batch| batch.staging_bytes.len() as u64);
                                let cache_filename = if gpu.is_turnip_driver() {
                                    "turnip_pipeline_cache.bin"
                                } else {
                                    PIPELINE_CACHE_FILE_NAME
                                };
                                let pipeline_cache_path = app
                                    .internal_data_path()
                                    .map(|dir| dir.join(cache_filename));
                                let initial_cache = pipeline_cache_path
                                    .as_deref()
                                    .map(load_pipeline_cache)
                                    .unwrap_or_default();
                                if !initial_cache.is_empty() {
                                    push_shell_log(
                                        false,
                                        format!("Loaded Vulkan pipeline cache ({} bytes from {cache_filename})", initial_cache.len()),
                                    );
                                }
                                let graphics_executor = match gpu.create_graphics_draw_executor_with_cache(initial_upload, &initial_cache) {
                                    Ok(executor) => Some(executor),
                                    Err(error) => {
                                        push_shell_log(true, format!("Vulkan graphics executor init failed: {error:?}"));
                                        None
                                    }
                                };
                                active_vulkan_window = Some(ActiveVulkanWindow {
                                    frame_coordinator: LiveTitleFrameCoordinator::new(),
                                    graphics_executor,
                                    bringup_batch,
                                    texture_cache,
                                    guest_render_target_cache,
                                    guest_buffer_upload_cache: GuestGpuUploadCache::default(),
                                    next_gpu_memory_submission_serial: 1,
                                    pending_gpu_memory_submission_serial: None,
                                    pending_gpu_memory_session_handle: None,
                                    in_flight_gpu_memory_submission_serial: None,
                                    audio_sink: None,
                                    audio_open_failed: false,
                                    attached_audio_session: None,
                                    pipeline_cache_path,
                                    _gpu: gpu,
                                    _window: window,
                                });
                            }
                            Err(error) => {
                                push_shell_log(true, format!("Vulkan device initialization failed: {error:?}"));
                                set_shell_exit_reason(format!("Vulkan init failed: {error:?}"));
                            }
                        }
                    }
                }
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                    hat_dpad_tracker.reset();
                    if let Some(handle) = AndroidTitleSessionDrawBackend.active_session_handle() {
                        let _ = clear_title_hid_touches(handle);
                    }
                    shutdown_active_window(&mut active_vulkan_window);
                    native_window_available = false;
                }
                PollEvent::Main(MainEvent::Pause) | PollEvent::Main(MainEvent::LostFocus) => {
                    SHELL_PAUSED.store(true, Ordering::Release);
                    set_global_audio_paused(true);
                    hat_dpad_tracker.reset();
                    if let Some(handle) = AndroidTitleSessionDrawBackend.active_session_handle() {
                        let _ = clear_title_hid_touches(handle);
                    }
                    push_shell_log(false, "Shell paused / focus lost; audio paused and touch state cleared".to_owned());
                }
                PollEvent::Main(MainEvent::Resume { .. }) | PollEvent::Main(MainEvent::GainedFocus) => {
                    SHELL_PAUSED.store(false, Ordering::Release);
                    set_global_audio_paused(false);
                    if let Some(active) = active_vulkan_window.as_mut() {
                        active.audio_open_failed = false;
                    }
                    push_shell_log(false, "Shell resumed / focus gained".to_owned());
                }
                PollEvent::Main(MainEvent::LowMemory) => {
                    // Latch the Android pressure signal before calculating new
                    // CPU/GPU backing ceilings. A later system memory sample may
                    // clear this flag after the pressure condition has eased.
                    SHELL_MEMORY_LOW.store(true, Ordering::Release);
                    push_shell_log(true, "Android reported LowMemory inside Rust shell".to_owned());
                    if let Some(active) = active_vulkan_window.as_mut() {
                        // A trim notification is not proof that the GPU has stopped
                        // referencing cached pipelines. First retire the tracked title
                        // frame through its real Vulkan fence. A failed fence wait must
                        // retain every object that may still be referenced by the GPU.
                        let mut backend = AndroidTitleSessionDrawBackend;
                        let outcome = retire_active_frame(active, &mut backend);
                        let mut fence_safe_to_trim =
                            !matches!(&outcome, FrameRetireOutcome::FenceFailed { .. });
                        // Bring-up frames do not pass through the title coordinator.
                        // Cover that path with the device's frame-fence wait as well.
                        if fence_safe_to_trim && matches!(&outcome, FrameRetireOutcome::Idle) {
                            fence_safe_to_trim = active._gpu.wait_for_in_flight_frame().is_ok();
                        }
                        log_retire_outcome(outcome);
                        if fence_safe_to_trim {
                            if let Some(executor) = active.graphics_executor.as_mut() {
                                executor.clear_pipelines();
                            }
                            // Guest pages may be shared with native GPU upload
                            // resources. Compress/evict CPU backing only after the
                            // tracked Vulkan fence has completed successfully.
                            if let Some(handle) = active_title_session_handle() {
                                match trim_cached_guest_memory(handle) {
                                    Ok(released_bytes) if released_bytes > 0 => {
                                        push_shell_log(false, format!(
                                            "Low-memory guest-page compression released {} MiB of resident CPU backing",
                                            released_bytes / (1024 * 1024),
                                        ));
                                    }
                                    Ok(_) => {
                                        push_shell_log(false, "Low-memory guest-page trim found no compressible or cached pages".to_owned());
                                    }
                                    Err(status) => {
                                        push_shell_log(true, format!(
                                            "Low-memory guest-page compression was rejected by the title runtime (status {status})",
                                        ));
                                    }
                                }
                            }
                        } else {
                            push_shell_log(
                                true,
                                "Low-memory trim retained Vulkan and guest resources because fence completion was not proven".to_owned(),
                            );
                        }
                        if let Some(handle) = active_title_session_handle() {
                            refresh_shared_backing_budgets(&active._gpu, handle);
                        } else {
                            let plan = calculate_memory_pool_plan(current_memory_pool_sample(), true);
                            let requested = application_gpu_backing_limit_bytes(
                                plan,
                                active_application_reserved_bytes(),
                                RENDERER_STAGING_RESERVE_BYTES,
                            );
                            let _ = active._gpu.set_guest_gpu_memory_budget(requested);
                        }
                    }
                }
                PollEvent::Main(MainEvent::WindowResized { .. }) => {
                    let resize_error = active_vulkan_window.as_mut().and_then(|active| {
                        let width = active._window.width().max(0) as u32;
                        let height = active._window.height().max(0) as u32;
                        if width == 0 || height == 0 {
                            return None;
                        }
                        let mut backend = AndroidTitleSessionDrawBackend;
                        log_retire_outcome(retire_active_frame(active, &mut backend));
                        let result = active
                            ._gpu
                            .create_or_resize_swapchain_with_depth(width, height, true);
                        if let Ok(ref swapchain) = result {
                            if let Ok(mut t) = telemetry().lock() {
                                t.swapchain_width = swapchain.extent.width;
                                t.swapchain_height = swapchain.extent.height;
                            }
                        }
                        let err = result.err().map(|error| format!("{error:?}"));
                        if err.is_none() || active._gpu.swapchain_info().is_none() {
                            if let Some(executor) = active.graphics_executor.as_mut() {
                                executor.clear_pipelines();
                            }
                        }
                        err
                    });
                    if let Some(error) = resize_error {
                        push_shell_log(true, format!("Vulkan swapchain resize failed: {error}"));
                    }
                }
                PollEvent::Main(MainEvent::InputAvailable) => {
                    let current_session = AndroidTitleSessionDrawBackend.active_session_handle();
                    if current_session != last_input_session {
                        hat_dpad_tracker.reset();
                        last_input_session = current_session;
                    }
                    let surface_size = active_vulkan_window.as_ref().map(|active| {
                        (
                            active._window.width().max(0) as u32,
                            active._window.height().max(0) as u32,
                        )
                    });
                    if let Ok(mut input_events) = app.input_events_iter() {
                        while input_events.next(|input| {
                            input_events_seen = input_events_seen.saturating_add(1);
                            if let Ok(mut t) = telemetry().lock() {
                                t.input_events = input_events_seen;
                            }
                            hid_bridge::forward_android_input_event(
                                input,
                                current_session,
                                surface_size,
                                &mut hat_dpad_tracker,
                            )
                        }) {}
                    }
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    shutdown_active_window(&mut active_vulkan_window);
                    release_owned_title_session(None);
                    hat_dpad_tracker.reset();
                    last_input_session = None;
                    destroy_requested = true;
                }
                PollEvent::Wake | PollEvent::Timeout => {}
                _ => {}
            }
        });

        if SHELL_PAUSED.load(Ordering::Acquire) {
            continue;
        }

        if let Some(active) = active_vulkan_window.as_mut() {
            let frame_start = Instant::now();
            let mut backend = AndroidTitleSessionDrawBackend;
            let active_session = backend.active_session_handle();
            sync_active_audio_sink(active, active_session);
            step_owned_title_session(active);
            if active._gpu.swapchain_info().is_some() {
                let clear = [0.012, 0.020, 0.035, 1.0];
                log_retire_outcome(retire_active_frame(active, &mut backend));
                reconcile_guest_gpu_cache_session(active, active_title_session_handle());
                let graphics_limits = active._gpu.graphics_device_limits();
                let mut need_recreate = false;
                let mut live_stage_failed = false;
                let texture_caps = active._gpu.texture_device_capabilities();
                // Snapshot in-flight state before borrowing the coordinator's
                // queued batch. The returned session handle is carried with
                // those borrowed slices, avoiding a second coordinator borrow.
                let coordinator_has_in_flight = active.frame_coordinator.has_in_flight();
                let live_present = match active
                    .frame_coordinator
                    .prepare_next_batch_with_caps(&graphics_limits, &texture_caps, &mut backend)
                {
                    Ok(Some((live_batch, draw_resources, session_handle))) => {
                        if active.in_flight_gpu_memory_submission_serial.is_some()
                            || coordinator_has_in_flight
                        {
                            push_shell_log(true, "Guest GPU submission remains pinned after an unretired fence; live draws are paused".to_owned());
                            Some(None)
                        } else {
                            let prepared = if session_handle != 0 {
                                prepare_native_gpu_submission(
                                    &mut active._gpu,
                                    &mut active.guest_buffer_upload_cache,
                                    &mut active.pending_gpu_memory_submission_serial,
                                    &mut active.pending_gpu_memory_session_handle,
                                    &active.next_gpu_memory_submission_serial,
                                    session_handle,
                                    live_batch,
                                )
                            } else {
                                Err("production guest draw rejected: queued batch has no authenticated title session".to_owned())
                            };
                            match prepared {
                                Ok(native_bindings) => {
                                    let result = match active.graphics_executor.as_mut() {
                                        Some(executor) => Some(
                                            active._gpu.present_guest_render_target_draws_tracked(
                                                executor,
                                                active.texture_cache.as_mut(),
                                                active.guest_render_target_cache.as_mut()
                                                    .expect("guest render-target cache initialized with Vulkan device"),
                                                live_batch,
                                                draw_resources,
                                                &native_bindings,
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
                                    push_shell_log(true, format!("Native guest GPU preparation rejected draw batch: {error}"));
                                    Some(None)
                                }
                            }
                        }
                    }
                    Ok(None) => None,
                    Err(error) => {
                        push_shell_log(true, format!("Live Maxwell draw stage failed: {error:?}"));
                        if let Ok(mut t) = telemetry().lock() {
                            t.live_stage_failures = t.live_stage_failures.saturating_add(1);
                        }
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
                                push_shell_log(true, format!("Frame coordinator error: {error:?}"));
                            }
                            if outcome.submitted
                                && matches!(
                                    outcome.status,
                                    SwapchainPresentStatus::Presented
                                        | SwapchainPresentStatus::Suboptimal
                                )
                            {
                                if let Some(handle) = backend.active_session_handle() {
                                    backend.on_frame_presented(handle);
                                }
                                record_frame_timing(
                                    &mut frame_window_start,
                                    &mut frame_window_count,
                                    &mut frame_window_sum_us,
                                    &mut frame_window_max_us,
                                    frame_start.elapsed().as_micros().min(u32::MAX as u128) as u32,
                                    true,
                                );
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
                            push_shell_log(
                                true,
                                format!("Vulkan live frame submission/present failed (submitted={}): {:?}", error.submitted, error.error),
                            );
                            if let Ok(mut t) = telemetry().lock() {
                                t.present_errors = t.present_errors.saturating_add(1);
                            }
                            settle_native_gpu_submission(active, error.submitted, false);
                            if let Err(coord_err) = active
                                .frame_coordinator
                                .record_present_result(error.submitted, false, &mut backend)
                            {
                                push_shell_log(true, format!("Frame coordinator error: {coord_err:?}"));
                            }
                            // Always recreate swapchain on present/acquire failure so an acquired
                            // image cannot leak toward an acquire_next_image(u64::MAX) deadlock.
                            need_recreate = true;
                        }
                        None => {
                            push_shell_log(true, "Vulkan graphics executor unavailable or native GPU resources could not be prepared".to_owned());
                            settle_native_gpu_submission(active, false, false);
                            if let Err(coord_err) = active
                                .frame_coordinator
                                .record_present_result(false, false, &mut backend)
                            {
                                push_shell_log(true, format!("Frame coordinator error: {coord_err:?}"));
                            }
                        }
                    }
                } else if !live_stage_failed
                    && !coordinator_has_in_flight
                    && active.in_flight_gpu_memory_submission_serial.is_none()
                {
                    let has_live_session = backend.active_session_handle().is_some();
                    // Never draw the bring-up triangle or emit fake vsync ticks over an active game session.
                    let present_result = if has_live_session {
                        active._gpu.present_clear_frame(clear)
                    } else {
                        match (
                            active.graphics_executor.as_mut(),
                            active.bringup_batch.as_ref(),
                        ) {
                            (Some(executor), Some(batch)) => {
                                active._gpu.present_graphics_draws(clear, executor, batch)
                            }
                            _ => active._gpu.present_clear_frame(clear),
                        }
                    };
                    match present_result {
                        Ok(SwapchainPresentStatus::Presented) => {
                            record_frame_timing(
                                &mut frame_window_start,
                                &mut frame_window_count,
                                &mut frame_window_sum_us,
                                &mut frame_window_max_us,
                                frame_start.elapsed().as_micros().min(u32::MAX as u128) as u32,
                                false,
                            );
                        }
                        Ok(SwapchainPresentStatus::Suboptimal | SwapchainPresentStatus::OutOfDate) => {
                            need_recreate = true;
                        }
                        Err(error) => {
                            push_shell_log(true, format!("Vulkan frame submission/present failed: {error:?}"));
                            need_recreate = true;
                        }
                    }
                }
                if need_recreate {
                    let width = active._window.width().max(0) as u32;
                    let height = active._window.height().max(0) as u32;
                    if width > 0 && height > 0 {
                        log_retire_outcome(retire_active_frame(active, &mut backend));
                        let result = active._gpu.create_or_resize_swapchain_with_depth(width, height, true);
                        if let Ok(ref swapchain) = result {
                            if let Ok(mut t) = telemetry().lock() {
                                t.swapchain_width = swapchain.extent.width;
                                t.swapchain_height = swapchain.extent.height;
                            }
                        }
                        if result.is_ok() || active._gpu.swapchain_info().is_none() {
                            if let Some(executor) = active.graphics_executor.as_mut() {
                                executor.clear_pipelines();
                            }
                        }
                        if let Err(error) = result {
                            push_shell_log(true, format!("Vulkan swapchain recreation failed ({width}x{height}): {error:?}"));
                        }
                    }
                }
            }
        }
    }

    shutdown_active_window(&mut active_vulkan_window);
    release_owned_title_session(None);
    let _final_state = (
        native_window_available,
        input_events_seen,
        active_vulkan_window.is_some(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_abi_version_is_stable() {
        assert_eq!(peanuts_android_shell_abi_version(), 2);
    }

    #[test]
    fn shell_loader_and_session_setters_update_atomics() {
        peanuts_android_shell_set_vulkan_loader(0x1234 as *const core::ffi::c_void, 1);
        assert_eq!(CUSTOM_VK_GIPA_ADDR.load(Ordering::Acquire), 0x1234);
        assert!(CUSTOM_VK_IS_TURNIP.load(Ordering::Acquire));
        peanuts_android_shell_set_vulkan_loader(core::ptr::null(), 0);
        assert_eq!(CUSTOM_VK_GIPA_ADDR.load(Ordering::Acquire), 0);
        assert!(!CUSTOM_VK_IS_TURNIP.load(Ordering::Acquire));
        peanuts_android_shell_set_session_ownership(42);
        assert_eq!(SHELL_OWNED_SESSION_HANDLE.load(Ordering::Acquire), 42);
        peanuts_android_shell_set_session_ownership(0);
    }
}
