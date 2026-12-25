//! Experimental Rust-only Android NativeActivity entry point.
//!
//! This shell owns Activity lifecycle, the native window and the Vulkan
//! instance/surface/device. Swapchain creation, UI, rendering and SAF remain
//! separate integration stages.

#[cfg(target_os = "android")]
mod aaudio_sink;
#[cfg(target_os = "android")]
mod hid_bridge;

#[cfg(target_os = "android")]
use aaudio_sink::AAudioOutputSink;
#[cfg(target_os = "android")]
use android_activity::{AndroidApp, MainEvent, PollEvent};
#[cfg(target_os = "android")]
use android_activity::ndk::native_window::NativeWindow;
#[cfg(target_os = "android")]
use peanuts_graphics_core::android_title_session::{
    active_title_session_handle, attach_title_audio_sink, detach_title_audio_sink,
    run_title_session_slice, stop_title_session, write_title_guest_render_target_readbacks,
    AndroidTitleSessionDrawBackend,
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
use std::time::Duration;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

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

    active.guest_buffer_upload_cache.retire_other_sessions(session_handle);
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
        let mut resource_ids: Vec<u64> = bindings.iter()
            .map(|binding| binding.allocation.resource_id)
            .collect();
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
    _gpu: VulkanAndroidDevice,
    _window: NativeWindow,
}

#[cfg(target_os = "android")]
fn sync_active_audio_sink(active: &mut ActiveVulkanWindow, session_handle: Option<u64>) {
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

#[cfg(target_os = "android")]
fn log_retire_outcome(outcome: FrameRetireOutcome) {
    match outcome {
        FrameRetireOutcome::Idle => {}
        FrameRetireOutcome::Completed { session_handle, fences } => {
            eprintln!("Peanuts guest GPU frame retired for session {session_handle}: {} fence(s)", fences.len());
        }
        FrameRetireOutcome::FenceFailed { session_handle, submission_count, error } => {
            eprintln!("Peanuts guest GPU fence wait remains pending for session {session_handle} ({submission_count} submission(s)): {error}");
        }
        FrameRetireOutcome::BackendError { session_handle, error } => {
            eprintln!("Peanuts guest GPU completion acknowledgement failed for session {session_handle}; resources remain retained: {error}");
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
            active._gpu.wait_for_in_flight_frame()?;
            if let (Some(session_handle), Some(readbacks)) = (
                in_flight_session,
                active._gpu.guest_render_target_readbacks_after_fence()?,
            ) {
                write_title_guest_render_target_readbacks(session_handle, &readbacks)
                    .map_err(|_| ash::vk::Result::ERROR_VALIDATION_FAILED_EXT)?;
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
                        eprintln!("Native GPU submission {serial} fence retirement failed: {error:?}");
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
                write_title_guest_render_target_readbacks(session_handle, &readbacks)
                    .map_err(|_| ash::vk::Result::ERROR_VALIDATION_FAILED_EXT)?;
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
                        eprintln!("Native GPU submission {serial} shutdown retirement failed: {error:?}");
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
                eprintln!("Queued native GPU submission {serial} shutdown cancellation failed: {error:?}");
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
                eprintln!(
                    "Peanuts AAudio sink detach failed for title session {handle}: status {status}"
                );
            }
        }
        drop(active.audio_sink.take());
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
                                // The production guest draw path owns native vertex/index
                                // VkBuffers here. Its 1 GiB budget is bounded and populated lazily.
                                let guest_gpu_budget = 1024u64 * 1024 * 1024;
                                if let Err(error) = gpu.create_owned_tegra_gpu_memory_manager(
                                    0x4000_0000,
                                    4096,
                                    guest_gpu_budget / 4096,
                                    guest_gpu_budget,
                                ) {
                                    eprintln!("Peanuts native guest GPU memory manager unavailable: {error:?}");
                                }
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
                                let bringup_batch = match MaxwellBringupTriangleFixture::new()
                                    .decode_and_stage(&graphics_limits)
                                {
                                    Ok(batch) => Some(batch),
                                    Err(error) => {
                                        eprintln!("Peanuts Maxwell bring-up draw decode failed: {error}");
                                        None
                                    }
                                };
                                let texture_cache = match gpu.create_texture_cache() {
                                    Ok(cache) => Some(cache),
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan guest texture cache unavailable: {error:?}");
                                        None
                                    }
                                };
                                let guest_render_target_cache = Some(gpu.create_guest_render_target_cache());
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
                log_retire_outcome(retire_active_frame(active, &mut backend));
                reconcile_guest_gpu_cache_session(active, active_title_session_handle());
                let graphics_limits = active._gpu.graphics_device_limits();
                let mut need_recreate = false;
                let mut live_stage_failed = false;
                let texture_caps = active._gpu.texture_device_capabilities();
                let live_present = match active
                    .frame_coordinator
                    .prepare_next_batch_with_caps(&graphics_limits, &texture_caps, &mut backend)
                {
                    Ok(Some((live_batch, draw_resources))) => {
                        // Detach the staged payload from the coordinator borrow
                        // before updating texture/native-buffer caches or recording Vulkan.
                        let live_batch = live_batch.clone();
                        let draw_resources = draw_resources.to_vec();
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
                                            active._gpu.present_guest_render_target_draws_tracked(
                                                executor,
                                                active.texture_cache.as_mut(),
                                                active.guest_render_target_cache.as_mut()
                                                    .expect("guest render-target cache initialized with Vulkan device"),
                                                &live_batch,
                                                &draw_resources,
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
                        log_retire_outcome(retire_active_frame(active, &mut backend));
                        let result = active._gpu.create_or_resize_swapchain_with_depth(width, height, true);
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
