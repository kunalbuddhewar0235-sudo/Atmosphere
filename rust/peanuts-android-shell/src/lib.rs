//! Experimental Rust-only Android NativeActivity entry point.
//!
//! This shell owns Activity lifecycle, the native window and the Vulkan
//! instance/surface/device. Swapchain creation, UI, rendering and SAF remain
//! separate integration stages.

mod aaudio_sink;
mod hid_bridge;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[cfg(target_os = "android")]
use aaudio_sink::AAudioOutputSink;
#[cfg(target_os = "android")]
use android_activity::{AndroidApp, MainEvent, PollEvent};
#[cfg(target_os = "android")]
use android_activity::ndk::native_window::NativeWindow;
#[cfg(target_os = "android")]
use peanuts_graphics_core::android_title_session::{
    attach_title_audio_sink, clear_title_hid_touches, detach_title_audio_sink,
    run_title_session_slice, stop_title_session, AndroidTitleSessionDrawBackend,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_device::{SwapchainPresentStatus, VulkanAndroidDevice};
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
use peanuts_graphics_core::maxwell_texture_upload::VulkanTextureCache;
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_vulkan_compute_executor::PersistentSm53FaddExecutor;
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_vulkan_graphics_pipeline::{
    MaxwellBringupTriangleFixture, StagedGraphicsDrawBatch, VulkanGraphicsDrawExecutor,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::parallel_runtime_contracts::ResourceAccess;
#[cfg(target_os = "android")]
use std::time::Duration;

#[cfg(target_os = "android")]
static SM53_BATCH_DIAGNOSTIC_RAN: AtomicBool = AtomicBool::new(false);
static CUSTOM_VK_GIPA_ADDR: AtomicUsize = AtomicUsize::new(0);
static CUSTOM_VK_IS_TURNIP: AtomicBool = AtomicBool::new(false);
static SHELL_OWNED_SESSION_HANDLE: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "android")]
const SHELL_SLICE_INSTRUCTION_BUDGET: u64 = 100_000;

/// Version of the narrow C ABI used by Android packaging smoke checks.
pub const ANDROID_SHELL_ABI_VERSION: u32 = 1;

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_abi_version() -> u32 {
    ANDROID_SHELL_ABI_VERSION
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
        let resolved = manager.resolve_gpu_address(
            allocation.gpu_virtual_address,
            allocation.byte_len,
            ResourceAccess::ReadWrite,
        ).map_err(|error| format!("generation-qualified GPU VA resolve: {error:?}"))?;
        if resolved.allocation != allocation
            || resolved.allocation_offset != 0
            || resolved.contiguous_bytes < allocation.byte_len
        {
            return Err("GPU VA resolve returned a different allocation generation/range".to_owned());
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
struct ActiveVulkanWindow {
    // Field drop order matters: destroy pipelines/shaders/upload buffer
    // and texture/sampler cache before VulkanAndroidDevice destroys VkDevice
    // and releases NativeWindow.
    frame_coordinator: LiveTitleFrameCoordinator,
    graphics_executor: Option<VulkanGraphicsDrawExecutor>,
    texture_cache: Option<VulkanTextureCache>,
    bringup_batch: Option<StagedGraphicsDrawBatch>,
    audio_sink: Option<AAudioOutputSink>,
    audio_open_failed: bool,
    attached_audio_session: Option<u64>,
    _gpu: VulkanAndroidDevice,
    _window: NativeWindow,
}

#[cfg(target_os = "android")]
fn sync_active_audio_sink(
    active: &mut ActiveVulkanWindow,
    session_handle: Option<u64>,
) {
    let Some(handle) = session_handle else {
        active.attached_audio_session = None;
        return;
    };
    if active.attached_audio_session == Some(handle) {
        return;
    }
    if active.audio_sink.is_none() && !active.audio_open_failed {
        match AAudioOutputSink::open(48_000) {
            Ok(sink) => {
                eprintln!(
                    "Peanuts AAudio initialized: {} Hz stereo i16 (shared, low-latency)",
                    peanuts_graphics_core::horizon_audren::AudrenAudioSink::sample_rate(&sink),
                );
                active.audio_sink = Some(sink);
            }
            Err(error) => {
                eprintln!("Peanuts AAudio initialization failed: {error}");
                active.audio_open_failed = true;
                return;
            }
        }
    }
    if let Some(sink) = active.audio_sink.take() {
        match attach_title_audio_sink(handle, Box::new(sink)) {
            Ok(()) => {
                active.attached_audio_session = Some(handle);
                eprintln!("Peanuts AAudio sink attached to title session {handle}");
            }
            Err(status) => {
                eprintln!(
                    "Peanuts AAudio sink attach failed for title session {handle}: status {status}"
                );
                active.attached_audio_session = None;
            }
        }
    }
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
                "Peanuts Vulkan fence wait failed for session {session_handle} ({submission_count} submissions cancelled without advancing syncpoints): {error}"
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
    }
}

#[cfg(target_os = "android")]
fn shutdown_active_window(active_vulkan_window: &mut Option<ActiveVulkanWindow>) {
    if let Some(active) = active_vulkan_window.as_mut() {
        if let Some(handle) = active.attached_audio_session.take() {
            if let Err(status) = detach_title_audio_sink(handle) {
                eprintln!(
                    "Peanuts AAudio sink detach failed for title session {handle}: status {status}"
                );
            }
        }
        drop(active.audio_sink.take());
        let mut backend = AndroidTitleSessionDrawBackend;
        log_retire_outcome(active.frame_coordinator.finish_and_cancel_all(
            || active._gpu.wait_for_in_flight_frame(),
            &mut backend,
        ));
    }
    drop(active_vulkan_window.take());
}

#[cfg(target_os = "android")]
fn release_owned_title_session() {
    let handle = SHELL_OWNED_SESSION_HANDLE.swap(0, Ordering::AcqRel);
    if handle != 0 {
        let _ = detach_title_audio_sink(handle);
        match stop_title_session(handle) {
            Ok(()) => eprintln!("Peanuts Rust shell released title session {handle}"),
            Err(status) => eprintln!(
                "Peanuts Rust shell failed to release title session {handle}: status {status}"
            ),
        }
    }
}

#[cfg(target_os = "android")]
fn step_owned_title_session(active: &mut ActiveVulkanWindow) {
    let handle = SHELL_OWNED_SESSION_HANDLE.load(Ordering::Acquire);
    if handle == 0 {
        return;
    }
    match run_title_session_slice(handle, SHELL_SLICE_INSTRUCTION_BUDGET) {
        Ok(outcome) => {
            if outcome.slices_completed == 1 || outcome.slices_completed % 120 == 0 {
                eprintln!(
                    "Peanuts Rust shell CPU slice {}: state={}, thread={}, disp={}",
                    outcome.slices_completed,
                    outcome.process_state,
                    outcome.thread_id,
                    outcome.disposition
                );
            }
            if outcome.process_state == GuestProcessState::Stopped as u32
                || outcome.process_state == GuestProcessState::Faulted as u32
            {
                eprintln!(
                    "Peanuts Rust shell title session {handle} ended in state {}; releasing",
                    outcome.process_state
                );
                if active.attached_audio_session == Some(handle) {
                    active.attached_audio_session = None;
                }
                release_owned_title_session();
            }
        }
        Err(status) => {
            eprintln!(
                "Peanuts Rust shell CPU slice failed for session {handle}: status {status}; releasing"
            );
            if active.attached_audio_session == Some(handle) {
                active.attached_audio_session = None;
            }
            release_owned_title_session();
        }
    }
}

/// Android NativeActivity calls this exported Rust-ABI entry point on its
/// dedicated app thread. Rendering is initialized only while a native window
/// is available; Vulkan objects are destroyed on TerminateWindow before the
/// Activity releases that window.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    let mut destroy_requested = false;
    let mut native_window_available = app.native_window().is_some();
    let mut input_events_seen = 0_u64;
    let mut active_vulkan_window: Option<ActiveVulkanWindow> = None;
    let mut hat_dpad_tracker = hid_bridge::HatDpadTracker::new();
    let mut last_input_session: Option<u64> = None;

    while !destroy_requested {
        app.poll_events(Some(Duration::from_millis(8)), |event| {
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
                                    eprintln!(
                                        "Peanuts custom Turnip Vulkan init failed ({error:?}); falling back to system Vulkan loader"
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
                                eprintln!(
                                    "Peanuts Vulkan device: {} | driver={} ({}) | custom_loader={} | turnip={}",
                                    gpu.physical_device_name(),
                                    gpu.driver_name(),
                                    gpu.driver_info(),
                                    gpu.is_using_custom_loader(),
                                    gpu.is_turnip_driver(),
                                );
                                match smoke_test_tegra_gpu_memory_ownership(&gpu) {
                                    Ok(()) => eprintln!(
                                        "Peanuts Rust Tegra GPU backing/VA lifecycle smoke passed"
                                    ),
                                    Err(error) => eprintln!(
                                        "Peanuts Rust Tegra GPU backing/VA lifecycle smoke failed: {error}"
                                    ),
                                }
                                // This is a bring-up diagnostic, not a per-resume
                                // benchmark. Run it once after the first Vulkan device
                                // bootstrap and permit a retry only when it fails.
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
                                match gpu.create_or_resize_swapchain_with_depth(width, height, true) {
                                    Ok(swapchain) => {
                                        eprintln!(
                                            "Peanuts Vulkan initialized: {}; swapchain {}x{} with {} images (depth {:?})",
                                            gpu.physical_device_name(),
                                            swapchain.extent.width,
                                            swapchain.extent.height,
                                            swapchain.image_count,
                                            gpu.swapchain_depth_format(),
                                        );
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan swapchain initialization failed: {error:?}");
                                    }
                                }
                                let graphics_limits = gpu.graphics_device_limits();
                                let bringup_batch = match MaxwellBringupTriangleFixture::new()
                                    .decode_and_stage(&graphics_limits)
                                {
                                    Ok(batch) => Some(batch),
                                    Err(error) => {
                                        eprintln!("Peanuts Maxwell bring-up draw decode failed: {error}");
                                        None
                                    }
                                };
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
                                let texture_cache = match gpu.create_texture_cache() {
                                    Ok(cache) => Some(cache),
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan texture cache init failed: {error:?}");
                                        None
                                    }
                                };
                                let (audio_sink, audio_open_failed) = match AAudioOutputSink::open(48_000) {
                                    Ok(sink) => {
                                        eprintln!(
                                            "Peanuts AAudio initialized: {} Hz stereo i16 (shared, low-latency)",
                                            peanuts_graphics_core::horizon_audren::AudrenAudioSink::sample_rate(&sink),
                                        );
                                        (Some(sink), false)
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts AAudio initialization failed: {error}");
                                        (None, true)
                                    }
                                };
                                // Keep the device/window pair alive even when initial
                                // swapchain negotiation fails; a later resize may retry.
                                active_vulkan_window = Some(ActiveVulkanWindow {
                                    frame_coordinator: LiveTitleFrameCoordinator::new(),
                                    graphics_executor,
                                    texture_cache,
                                    bringup_batch,
                                    audio_sink,
                                    audio_open_failed,
                                    attached_audio_session: None,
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
                    // Release any active touches before destroying the window so
                    // backgrounding mid-gesture cannot leave stuck contacts.
                    if let Some(handle) = AndroidTitleSessionDrawBackend.active_session_handle() {
                        let _ = clear_title_hid_touches(handle);
                    }
                    // Retire/cancel pending live submissions, detach AAudio, and
                    // destroy swapchain/surface/device while keeping any owned
                    // title session alive in RAM for resume.
                    shutdown_active_window(&mut active_vulkan_window);
                    native_window_available = false;
                }
                PollEvent::Main(MainEvent::LostFocus) => {
                    if let Some(handle) = AndroidTitleSessionDrawBackend.active_session_handle() {
                        let _ = clear_title_hid_touches(handle);
                    }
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
                        log_retire_outcome(active.frame_coordinator.retire_in_flight(
                            || active._gpu.wait_for_in_flight_frame(),
                            &mut backend,
                        ));
                        let err = active
                            ._gpu
                            .create_or_resize_swapchain_with_depth(width, height, true)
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
                    release_owned_title_session();
                    hat_dpad_tracker.reset();
                    last_input_session = None;
                    destroy_requested = true;
                }
                PollEvent::Wake | PollEvent::Timeout => {}
                _ => {}
            }
        });

        // FIFO presentation remains controlled by the Android surface; the
        // short event-pump wait is only input/lifecycle responsiveness, not a
        // guest FPS override. When an authenticated title session is handed
        // to the Rust shell, step one bounded guest CPU slice, attach AAudio,
        // execute queued Maxwell draws, and advance nvdrv syncpoints only
        // after vkWaitForFences succeeds.
        if let Some(active) = active_vulkan_window.as_mut() {
            let mut backend = AndroidTitleSessionDrawBackend;
            sync_active_audio_sink(active, backend.active_session_handle());
            step_owned_title_session(active);
            if active._gpu.swapchain_info().is_some() {
                let clear = [0.012, 0.020, 0.035, 1.0];
                log_retire_outcome(active.frame_coordinator.retire_in_flight(
                    || active._gpu.wait_for_in_flight_frame(),
                    &mut backend,
                ));
                let graphics_limits = active._gpu.graphics_device_limits();
                let texture_caps = active._gpu.texture_device_capabilities();
                let mut need_recreate = false;
                let live_present = match active
                    .frame_coordinator
                    .prepare_next_batch_with_caps(&graphics_limits, &texture_caps, &mut backend)
                {
                    Ok(Some((live_batch, draw_resources))) => {
                        let result = match active.graphics_executor.as_mut() {
                            Some(executor) => Some(
                                active._gpu.present_graphics_draws_with_resources_tracked(
                                    clear,
                                    executor,
                                    active.texture_cache.as_mut(),
                                    live_batch,
                                    draw_resources,
                                ),
                            ),
                            None if live_batch.draws.is_empty() => {
                                Some(active._gpu.present_clear_frame_tracked(clear))
                            }
                            None => None,
                        };
                        Some(result)
                    }
                    Ok(None) => None,
                    Err(error) => {
                        eprintln!("Peanuts live Maxwell draw stage failed: {error:?}");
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
                            if let Err(error) = active
                                .frame_coordinator
                                .record_present_result(outcome.submitted, retry, &mut backend)
                            {
                                eprintln!("Peanuts frame coordinator error: {error:?}");
                            }
                            if matches!(outcome.status, SwapchainPresentStatus::Presented) {
                                if let Some(handle) = backend.active_session_handle() {
                                    backend.on_frame_presented(handle);
                                }
                            } else if matches!(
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
                            if let Err(coord_err) = active
                                .frame_coordinator
                                .record_present_result(error.submitted, false, &mut backend)
                            {
                                eprintln!("Peanuts frame coordinator error: {coord_err:?}");
                            }
                        }
                        None => {
                            eprintln!("Peanuts Vulkan graphics executor unavailable for live draws");
                            if let Err(coord_err) = active
                                .frame_coordinator
                                .record_present_result(false, false, &mut backend)
                            {
                                eprintln!("Peanuts frame coordinator error: {coord_err:?}");
                            }
                        }
                    }
                } else {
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
                        Ok(SwapchainPresentStatus::Presented) => {
                            if let Some(handle) = backend.active_session_handle() {
                                backend.on_frame_presented(handle);
                            }
                        }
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
                        log_retire_outcome(active.frame_coordinator.retire_in_flight(
                            || active._gpu.wait_for_in_flight_frame(),
                            &mut backend,
                        ));
                        let result = active
                            ._gpu
                            .create_or_resize_swapchain_with_depth(width, height, true);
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

    shutdown_active_window(&mut active_vulkan_window);
    release_owned_title_session();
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
        assert_eq!(peanuts_android_shell_abi_version(), 1);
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
