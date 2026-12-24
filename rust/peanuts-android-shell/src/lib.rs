//! Experimental Rust-only Android NativeActivity entry point.
//!
//! This shell owns Activity lifecycle, the native window and the Vulkan
//! instance/surface/device. Swapchain creation, UI, rendering and SAF remain
//! separate integration stages.

#[cfg(target_os = "android")]
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
#[cfg(target_os = "android")]
use android_activity::ndk::native_window::NativeWindow;
#[cfg(target_os = "android")]
use peanuts_graphics_core::android_title_session::{
    active_title_session_handle, write_back_title_guest_render_target_memory,
    AndroidTitleSessionDrawBackend,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_render_target::{
    GuestColorTargetMemorySnapshot, GuestDepthTargetMemorySnapshot,
    GuestRenderTargetMemorySnapshot,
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
use peanuts_graphics_core::live_gpu_frame_coordinator::{
    FrameRetireOutcome, LiveTitleFrameCoordinator,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_texture_upload::VulkanTextureCache;
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_shader_spirv::emit_sm53_fadd_spirv_batched;
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_sm53_fadd::{
    lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_vulkan_compute_executor::PersistentSm53FaddExecutor;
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
#[cfg(target_os = "android")]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "android")]
static SM53_BATCH_DIAGNOSTIC_RAN: AtomicBool = AtomicBool::new(false);

/// Version of the narrow C ABI used by Android packaging smoke checks.
pub const ANDROID_SHELL_ABI_VERSION: u32 = 1;

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_abi_version() -> u32 {
    ANDROID_SHELL_ABI_VERSION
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
    if active.texture_cache_session_handle != current_session {
        // Cache ownership is per title session. Draw batches already queued or
        // in-flight retain their own image/sampler leases, so clearing here
        // cannot destroy descriptors still referenced by the submitted frame.
        if let Some(cache) = active.texture_cache.as_mut() {
            cache.clear();
        }
        active._gpu.clear_guest_render_target_cache();
        active.texture_cache_session_handle = current_session;
    }
    if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
        active.guest_buffer_upload_cache.retire_other_sessions(current_session.unwrap_or(0));
        active.guest_buffer_upload_cache.collect_retired(manager);
    }
}

#[cfg(target_os = "android")]
fn retire_guest_render_target_before_syncpoints(
    active: &mut ActiveVulkanWindow,
) -> Option<Result<(), String>> {
    let snapshots = active.in_flight_render_target_snapshots.take()?;
    let session_handle = active.in_flight_render_target_session_handle.take();
    let result = (|| {
        let session_handle = session_handle
            .ok_or_else(|| "guest render-target session handle was not retained".to_owned())?;
        active._gpu.wait_for_in_flight_frame()
            .map_err(|error| format!("guest render-target fence wait failed: {error:?}"))?;
        let readbacks = active._gpu.take_completed_guest_target_readbacks()
            .map_err(|error| format!("guest render-target readback failed: {error:?}"))?
            .ok_or_else(|| "guest render-target readbacks were missing after submission".to_owned())?;
        if readbacks.len() != snapshots.len() {
            return Err("guest render-target readback/snapshot count mismatch".to_owned());
        }
        write_back_title_guest_render_target_memory(
            session_handle,
            &snapshots,
            &readbacks,
        ).map_err(|_| "guest render-target memory writeback rejected stale or invalid backing".to_owned())
    })();
    if let Err(error) = &result {
        eprintln!("Guest render-target readback/writeback failed before syncpoint retirement: {error:?}");
    }
    Some(result)
}

#[cfg(target_os = "android")]
fn metadata_only_render_target_snapshot(
    snapshot: &GuestRenderTargetMemorySnapshot,
) -> GuestRenderTargetMemorySnapshot {
    GuestRenderTargetMemorySnapshot {
        colors: snapshot.colors.iter().map(|color| GuestColorTargetMemorySnapshot {
            target: color.target,
            identity: color.identity,
            content_revision: color.content_revision,
            linear_bytes: Vec::new(),
        }).collect(),
        depth: snapshot.depth.as_ref().map(|depth| GuestDepthTargetMemorySnapshot {
            target: depth.target,
            identity: depth.identity,
            content_revision: depth.content_revision,
            linear_bytes: Vec::new(),
        }),
    }
}

#[cfg(target_os = "android")]
fn retain_guest_render_target_for_submission(
    active: &mut ActiveVulkanWindow,
    batch: &StagedGraphicsDrawBatch,
) {
    let mut snapshots = Vec::<std::sync::Arc<GuestRenderTargetMemorySnapshot>>::new();
    for draw in &batch.draws {
        let Some(snapshot) = draw.render_target_memory.as_ref() else {
            continue;
        };
        if !snapshots.iter().any(|existing| std::sync::Arc::ptr_eq(existing, snapshot)) {
            snapshots.push(std::sync::Arc::clone(snapshot));
        }
    }
    if !snapshots.is_empty() {
        active.in_flight_render_target_session_handle =
            active.frame_coordinator.queued_session_handle()
                .or(active.pending_gpu_memory_session_handle);
        active.in_flight_render_target_snapshots =
            snapshots.iter().map(|snapshot| metadata_only_render_target_snapshot(snapshot)).collect();
    }
}

#[cfg(target_os = "android")]
fn retire_active_frame(
    active: &mut ActiveVulkanWindow,
    backend: &mut AndroidTitleSessionDrawBackend<'_>,
) -> FrameRetireOutcome {
    let guest_retirement = retire_guest_render_target_before_syncpoints(active);
    let outcome = active.frame_coordinator.retire_in_flight(
        || match guest_retirement {
            Some(result) => result,
            None => active._gpu.wait_for_in_flight_frame()
                .map_err(|error| format!("Vulkan frame fence wait failed: {error:?}")),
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
    let descriptors_are_safe_to_reset = match &outcome {
        FrameRetireOutcome::Completed { .. } | FrameRetireOutcome::BackendError { .. } => true,
        FrameRetireOutcome::Idle => !active.frame_coordinator.has_in_flight(),
        FrameRetireOutcome::FenceFailed { .. } => false,
    };
    if descriptors_are_safe_to_reset {
        if let Some(executor) = active.graphics_executor.as_mut() {
            if let Err(error) = executor.reset_frame_descriptors() {
                eprintln!("Peanuts Vulkan descriptor retirement failed: {error:?}");
            }
        }
    }
    outcome
}

#[cfg(target_os = "android")]
fn finish_active_frame(
    active: &mut ActiveVulkanWindow,
    backend: &mut AndroidTitleSessionDrawBackend<'_>,
) -> FrameRetireOutcome {
    let guest_retirement = retire_guest_render_target_before_syncpoints(active);
    let outcome = active.frame_coordinator.finish_and_cancel_all(
        || match guest_retirement {
            Some(result) => result,
            None => active._gpu.wait_for_in_flight_frame()
                .map_err(|error| format!("Vulkan frame fence wait failed: {error:?}")),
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
struct ActiveVulkanWindow {
    // Field drop order matters: destroy pipelines/shaders/upload buffer
    // before VulkanAndroidDevice destroys VkDevice and releases NativeWindow.
    frame_coordinator: LiveTitleFrameCoordinator,
    graphics_executor: Option<VulkanGraphicsDrawExecutor>,
    bringup_batch: Option<StagedGraphicsDrawBatch>,
    // Dropped before _gpu: cache-owned command pools/images/samplers are
    // children of this window's VkDevice.
    texture_cache: Option<VulkanTextureCache>,
    texture_cache_session_handle: Option<u64>,
    guest_buffer_upload_cache: GuestGpuUploadCache,
    next_gpu_memory_submission_serial: u64,
    pending_gpu_memory_submission_serial: Option<u64>,
    pending_gpu_memory_session_handle: Option<u64>,
    in_flight_gpu_memory_submission_serial: Option<u64>,
    in_flight_render_target_session_handle: Option<u64>,
    in_flight_render_target_snapshots: Option<Vec<GuestRenderTargetMemorySnapshot>>,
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
        let mut backend = AndroidTitleSessionDrawBackend { texture_cache: None };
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

    while !destroy_requested {
        app.poll_events(Some(Duration::from_millis(8)), |event| {
            match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    shutdown_active_window(&mut active_vulkan_window);
                    native_window_available = app.native_window().is_some();
                    if let Some(window) = app.native_window() {
                        // SAFETY: window is an acquired NativeWindow retained in ActiveVulkanWindow.
                        match unsafe { VulkanAndroidDevice::create(window.ptr().cast()) } {
                            Ok(mut gpu) => {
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
                                    Ok(cache) => {
                                        eprintln!("Peanuts Vulkan guest texture cache initialized with device-reported format/filter capabilities");
                                        Some(cache)
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan guest texture cache unavailable; textured guest draws remain rejected: {error:?}");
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
                                // Keep the device/window pair alive even when initial
                                // swapchain negotiation fails; a later resize may retry.
                                active_vulkan_window = Some(ActiveVulkanWindow {
                                    frame_coordinator: LiveTitleFrameCoordinator::new(),
                                    graphics_executor,
                                    bringup_batch,
                                    texture_cache,
                                    texture_cache_session_handle: None,
                                    guest_buffer_upload_cache: GuestGpuUploadCache::default(),
                                    next_gpu_memory_submission_serial: 1,
                                    pending_gpu_memory_submission_serial: None,
                                    pending_gpu_memory_session_handle: None,
                                    in_flight_gpu_memory_submission_serial: None,
                                    in_flight_render_target_session_handle: None,
                                    in_flight_render_target_snapshots: None,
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
                        let mut backend = AndroidTitleSessionDrawBackend { texture_cache: None };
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
                    if let Ok(mut input_events) = app.input_events_iter() {
                        while input_events.next(|_input| {
                            input_events_seen = input_events_seen.saturating_add(1);
                            InputStatus::Unhandled
                        }) {}
                    }
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    shutdown_active_window(&mut active_vulkan_window);
                    destroy_requested = true;
                }
                PollEvent::Wake | PollEvent::Timeout => {}
                _ => {}
            }
        });

        // FIFO presentation remains controlled by the Android surface; the
        // short event-pump wait is only input/lifecycle responsiveness, not a
        // guest FPS override. When an authenticated title session queues
        // Maxwell draws, they execute through the tracked Vulkan path and
        // advance nvdrv syncpoints only after vkWaitForFences succeeds. When
        // idle, draws the bootstrap Maxwell-decoded indexed triangle (or clear
        // fallback) without touching any title syncpoints.
        if let Some(active) = active_vulkan_window.as_mut() {
            if active._gpu.swapchain_info().is_some() {
                let clear = [0.012, 0.020, 0.035, 1.0];
                let mut retirement_backend = AndroidTitleSessionDrawBackend { texture_cache: None };
                log_retire_outcome(retire_active_frame(active, &mut retirement_backend));
                reconcile_guest_gpu_cache_session(active, active_title_session_handle());
                let graphics_limits = active._gpu.graphics_device_limits();
                let mut need_recreate = false;
                let mut live_stage_failed = false;
                // Resolve guest TIC/TSC descriptors while draining the title
                // queue. The texture-cache borrow ends before native buffer
                // pinning and Vulkan submission.
                let prepared_batch = {
                    let (frame_coordinator, texture_cache) =
                        (&mut active.frame_coordinator, active.texture_cache.as_mut());
                    let mut stage_backend = AndroidTitleSessionDrawBackend { texture_cache };
                    frame_coordinator
                        .prepare_next_batch(&graphics_limits, &mut stage_backend)
                        .map(|batch| batch.cloned())
                };
                let mut submitted_live_batch = None;
                let live_present = match prepared_batch {
                    Ok(Some(live_batch)) => {
                        submitted_live_batch = Some(live_batch.clone());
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
                            if outcome.submitted {
                                if let Some(batch) = submitted_live_batch.as_ref() {
                                    retain_guest_render_target_for_submission(active, batch);
                                }
                            }
                            let retry = !outcome.submitted
                                && matches!(
                                    outcome.status,
                                    SwapchainPresentStatus::OutOfDate
                                        | SwapchainPresentStatus::Suboptimal
                                );
                            settle_native_gpu_submission(active, outcome.submitted, retry);
                            if let Err(error) = active
                                .frame_coordinator
                                .record_present_result(outcome.submitted, retry, &mut retirement_backend)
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
                            if error.submitted {
                                if let Some(batch) = submitted_live_batch.as_ref() {
                                    retain_guest_render_target_for_submission(active, batch);
                                }
                            }
                            settle_native_gpu_submission(active, error.submitted, false);
                            if let Err(coord_err) = active
                                .frame_coordinator
                                .record_present_result(error.submitted, false, &mut retirement_backend)
                            {
                                eprintln!("Peanuts frame coordinator error: {coord_err:?}");
                            }
                        }
                        None => {
                            eprintln!("Peanuts Vulkan graphics executor unavailable or native GPU resources could not be prepared");
                            settle_native_gpu_submission(active, false, false);
                            if let Err(coord_err) = active
                                .frame_coordinator
                                .record_present_result(false, false, &mut retirement_backend)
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
                        log_retire_outcome(retire_active_frame(active, &mut retirement_backend));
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

    shutdown_active_window(&mut active_vulkan_window);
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
}
