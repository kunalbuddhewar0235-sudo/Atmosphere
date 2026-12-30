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
    active_title_session_handle, AndroidTitleSessionDrawBackend,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_device::{
    SwapchainPresentStatus, VulkanAndroidDevice, VulkanDeviceIdleError,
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
use std::time::{Duration, Instant};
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

/// Retry a resource-manager retirement only after the Vulkan fence has already
/// proved that the GPU no longer uses the submission. Keep the serial on every
/// error so a transient accounting/metadata failure cannot strand its pins.
fn retry_confirmed_gpu_memory_retirement<E>(
    serial: &mut Option<u64>,
    complete: impl FnOnce(u64) -> Result<(), E>,
) -> Result<(), E> {
    let Some(value) = *serial else {
        return Ok(());
    };
    complete(value)?;
    *serial = None;
    Ok(())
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
    let word_capacity = (SM53_BATCH_FADD_INSTRUCTION_COUNT / 3)
        .checked_mul(4)
        .ok_or_else(|| "batched SM53 program word count overflow".to_owned())?;
    let mut program_words = Vec::new();
    program_words.try_reserve_exact(word_capacity)
        .map_err(|_| "batched SM53 program word allocation failed".to_owned())?;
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
    let image_bytes = program_words.len()
        .checked_mul(core::mem::size_of::<u64>())
        .ok_or_else(|| "batched SM53 program image size overflow".to_owned())?;
    let mut program_image = Vec::new();
    program_image.try_reserve_exact(image_bytes)
        .map_err(|_| "batched SM53 program image allocation failed".to_owned())?;
    for word in &program_words {
        program_image.extend_from_slice(&word.to_le_bytes());
    }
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
    fn release_or_defer(
        &mut self,
        manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
        allocation: GpuAllocationIdentity,
        context: &str,
    ) {
        if let Err(error) = manager.release(allocation) {
            eprintln!("Peanuts {context} allocation release deferred: {error:?}");
            self.retired.push(allocation);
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
                || resolved.native_handle == 0
                || resolved.native_byte_len < byte_len
            {
                return Err("cached native guest buffer no longer covers the exact uploaded range".to_owned());
            }
            return Ok(existing);
        }

        // Replacing one cache key and evicting one entry can retire at most
        // two allocations. Reserve their slots before creating a native backing.
        self.retired.try_reserve(2)
            .map_err(|_| "native guest upload retirement metadata allocation failed".to_owned())?;

        let allocation = manager.allocate(byte_len, 16, ResourceAccess::ReadOnly)
            .map_err(|error| format!("native guest buffer allocation failed: {error:?}"))?;
        if let Err(error) = manager.write_cpu(allocation, 0, bytes) {
            self.release_or_defer(manager, allocation, "partially uploaded guest buffer");
            return Err(format!("native guest buffer upload failed: {error:?}"));
        }
        let resolved = match manager.resolve_native_gpu_address(
            allocation.gpu_virtual_address,
            byte_len,
            ResourceAccess::ReadOnly,
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                self.release_or_defer(manager, allocation, "unvalidated guest buffer");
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
            self.release_or_defer(manager, allocation, "invalid guest buffer");
            return Err("new native guest buffer does not cover the exact guest upload".to_owned());
        }

        let previous = match self.revisions.try_insert(key, content_revision, allocation) {
            Ok(previous) => previous,
            Err((error, unpublished)) => {
                self.release_or_defer(manager, unpublished, "unpublished guest buffer");
                return Err(format!("native guest upload cache publication failed: {error:?}"));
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
            .map_err(|_| "stale-session GPU retirement metadata allocation failed".to_owned())?;
        let removed = self.revisions.try_remove_other_sessions(session_handle)
            .map_err(|error| format!("stale-session GPU cache removal failed: {error:?}"))?;
        self.retired.extend(removed);
        Ok(())
    }

    fn collect_retired(
        &mut self,
        manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
    ) {
        let mut index = 0;
        while index < self.retired.len() {
            let allocation = self.retired[index];
            match manager.release(allocation) {
                Ok(()) | Err(GpuMemoryError::StaleAllocation) => {
                    self.retired.swap_remove(index);
                }
                Err(GpuMemoryError::AllocationInUse) => index += 1,
                Err(error) => {
                    eprintln!("Peanuts deferred native GPU buffer release failed: {error:?}");
                    index += 1;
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
    session_handle: u64,
    gpu: &VulkanAndroidDevice,
    guest_buffer_upload_cache: &mut GuestGpuUploadCache,
    next_gpu_memory_submission_serial: &mut u64,
    pending_gpu_memory_submission_serial: &mut Option<u64>,
    pending_gpu_memory_session_handle: &mut Option<u64>,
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

    if let Err(error) = guest_buffer_upload_cache.retire_other_sessions(session_handle) {
        // Session-scoped keys cannot alias the current title. Keep old cache
        // entries and retry retirement rather than aborting this guest batch.
        eprintln!("Peanuts stale-session GPU cache retirement deferred: {error}");
    }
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
        let mut resource_ids = Vec::new();
        resource_ids.try_reserve_exact(bindings.len())
            .map_err(|_| "native GPU resource-ID list allocation failed".to_owned())?;
        resource_ids.extend(bindings.iter().map(|binding| binding.allocation.resource_id));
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
        // The exact queued NvDrv batch will be retried. Keep its prepared memory
        // serial and pins instead of allocating a second submission record.
        return;
    }

    if submitted {
        let Some(serial) = active.pending_gpu_memory_submission_serial.take() else {
            active.pending_gpu_memory_session_handle = None;
            active.pending_gpu_memory_cancel_required = false;
            return;
        };
        active.pending_gpu_memory_session_handle = None;
        active.pending_gpu_memory_cancel_required = false;
        let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
            eprintln!("Native GPU manager disappeared after queue accepted submission {serial}");
            active.in_flight_gpu_memory_submission_serial = Some(serial);
            return;
        };
        match manager.commit_submission(serial) {
            Ok(()) => {
                active.in_flight_gpu_memory_submission_serial = Some(serial);
                active.next_gpu_memory_submission_serial = serial.checked_add(1).unwrap_or(0);
            }
            Err(error) => {
                // Queue acceptance is irreversible. Keep this serial in the
                // in-flight ledger; only device-idle teardown can reclaim it if
                // the manager's commit bookkeeping itself failed.
                eprintln!("Native GPU submission {serial} commit failed after queue acceptance: {error:?}");
                active.in_flight_gpu_memory_submission_serial = Some(serial);
            }
        }
        return;
    }

    let Some(serial) = active.pending_gpu_memory_submission_serial else {
        active.pending_gpu_memory_session_handle = None;
        active.pending_gpu_memory_cancel_required = false;
        return;
    };
    let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
        eprintln!("Native GPU manager disappeared with prepared submission {serial}");
        active.pending_gpu_memory_cancel_required = true;
        return;
    };
    match manager.cancel_submission(serial) {
        Ok(_) => {
            active.pending_gpu_memory_submission_serial = None;
            active.pending_gpu_memory_session_handle = None;
            active.pending_gpu_memory_cancel_required = false;
        }
        Err(error) => {
            // Do not relabel an unsubmitted reservation as in-flight GPU work.
            // Keep it separately marked so cancellation is retried before a
            // subsequent guest batch can reuse or replace this serial.
            active.pending_gpu_memory_cancel_required = true;
            eprintln!("Unsubmitted native GPU submission {serial} cancellation failed; prepared pins retained for retry: {error:?}");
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
                        active.pending_gpu_memory_cancel_required = true;
                        eprintln!("Stale queued native GPU submission {serial} remains pinned: {error:?}");
                    }
                }
            } else {
                active.pending_gpu_memory_cancel_required = true;
                eprintln!("Native GPU manager disappeared with stale prepared submission {serial}");
            }
        }
    }
    if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
        if let Err(error) = active.guest_buffer_upload_cache.retire_other_sessions(current_session.unwrap_or(0)) {
            eprintln!("Peanuts stale-session GPU cache retirement deferred: {error}");
        }
        active.guest_buffer_upload_cache.collect_retired(manager);
    }
}

#[cfg(target_os = "android")]
fn retry_cancelled_prepared_gpu_submission(active: &mut ActiveVulkanWindow) {
    if !active.pending_gpu_memory_cancel_required {
        return;
    }
    let Some(serial) = active.pending_gpu_memory_submission_serial else {
        active.pending_gpu_memory_session_handle = None;
        active.pending_gpu_memory_cancel_required = false;
        return;
    };
    let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
        eprintln!("Native GPU manager unavailable while retrying cancellation of prepared submission {serial}");
        return;
    };
    match manager.cancel_submission(serial) {
        Ok(_) => {
            active.pending_gpu_memory_submission_serial = None;
            active.pending_gpu_memory_session_handle = None;
            active.pending_gpu_memory_cancel_required = false;
        }
        Err(error) => {
            eprintln!("Prepared native GPU submission {serial} cancellation retry failed; pins retained: {error:?}");
        }
    }
}

#[cfg(target_os = "android")]
fn retry_fence_confirmed_gpu_memory_submission(
    active: &mut ActiveVulkanWindow,
    fence_signaled_now: bool,
    context: &str,
) {
    if fence_signaled_now && active.fence_completed_gpu_memory_submission_serial.is_none() {
        active.fence_completed_gpu_memory_submission_serial =
            active.in_flight_gpu_memory_submission_serial.take();
    }
    let Some(serial) = active.fence_completed_gpu_memory_submission_serial else {
        return;
    };
    let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
        eprintln!("Native GPU manager disappeared while retiring fence-confirmed submission {serial}");
        return;
    };
    if let Err(error) = retry_confirmed_gpu_memory_retirement(
        &mut active.fence_completed_gpu_memory_submission_serial,
        |value| manager.complete_submission(value).map(|_| ()),
    ) {
        eprintln!("Native GPU submission {serial} {context} retirement failed; pin retained for retry: {error:?}");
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
    let fence_signaled = matches!(
        &outcome,
        FrameRetireOutcome::Completed { .. } | FrameRetireOutcome::BackendError { .. }
    );
    retry_fence_confirmed_gpu_memory_submission(active, fence_signaled, "frame");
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
    let fence_signaled = matches!(
        &outcome,
        FrameRetireOutcome::Completed { .. } | FrameRetireOutcome::BackendError { .. }
    );
    retry_fence_confirmed_gpu_memory_submission(active, fence_signaled, "shutdown");
    if let Some(serial) = active.pending_gpu_memory_submission_serial {
        match active._gpu.tegra_gpu_memory_manager() {
            Some(manager) => match manager.cancel_submission(serial) {
                Ok(_) => {
                    active.pending_gpu_memory_submission_serial = None;
                    active.pending_gpu_memory_session_handle = None;
                    active.pending_gpu_memory_cancel_required = false;
                }
                Err(error) => {
                    active.pending_gpu_memory_cancel_required = true;
                    eprintln!("Queued native GPU submission {serial} shutdown cancellation failed; retaining it: {error:?}");
                }
            },
            None => {
                active.pending_gpu_memory_cancel_required = true;
                eprintln!("Native GPU manager disappeared with prepared shutdown submission {serial}");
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
    // Drop::drop waits for device idle before any child field is destroyed.
    // Keep Vulkan children before _gpu so they are dropped before VkDevice.
    frame_coordinator: LiveTitleFrameCoordinator,
    graphics_executor: Option<VulkanGraphicsDrawExecutor>,
    bringup_batch: Option<StagedGraphicsDrawBatch>,
    guest_buffer_upload_cache: GuestGpuUploadCache,
    next_gpu_memory_submission_serial: u64,
    pending_gpu_memory_submission_serial: Option<u64>,
    pending_gpu_memory_session_handle: Option<u64>,
    /// Prepared but not submitted; cancellation has failed and must be retried.
    pending_gpu_memory_cancel_required: bool,
    in_flight_gpu_memory_submission_serial: Option<u64>,
    /// Queue fence has signaled, but manager-side pin retirement must be retried.
    fence_completed_gpu_memory_submission_serial: Option<u64>,
    /// Backoff prevents an 8 ms event-loop retry storm when surface creation
    /// fails transiently or the platform is still resizing the native window.
    next_swapchain_retry_at: Option<Instant>,
    swapchain_recreation_pending: bool,
    _gpu: VulkanAndroidDevice,
    _window: NativeWindow,
}

#[cfg(target_os = "android")]
impl Drop for ActiveVulkanWindow {
    fn drop(&mut self) {
        // A failed per-frame fence wait does not prove commands stopped using
        // pipelines, shader modules, upload buffers, or guest allocations.
        // VK_ERROR_DEVICE_LOST is the exception: Vulkan defines it as equivalent
        // to success for determining whether submitted work is still in use.
        match self._gpu.wait_for_device_idle() {
            Ok(()) | Err(VulkanDeviceIdleError::DeviceLost) => {
                // Child objects, including pipelines and shader modules, remain
                // valid Vulkan objects on a lost device and must be destroyed
                // explicitly before the parent VkDevice is destroyed.
            }
            Err(error) => {
                eprintln!(
                    "Peanuts Vulkan shutdown could not prove device quiescence; \
                     preserving all native handles: {error:?}"
                );
                // The executor is a child owner and would otherwise run Vulkan
                // destroy calls before VulkanAndroidDevice::drop. Keep it alive
                // and tell the device owner to preserve the rest of the graph.
                if let Some(executor) = self.graphics_executor.take() {
                    core::mem::forget(executor);
                }
                self._gpu.preserve_device_graph_after_failed_idle();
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
                "Peanuts Vulkan fence wait failed for session {session_handle} ({submission_count} submissions retained in flight; syncpoints unchanged): {error}"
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
        FrameRetireOutcome::CancellationFailed {
            session_handle,
            error,
        } => {
            eprintln!(
                "Peanuts queued draw cancellation failed for session {session_handle}; IDs and staged data retained: {error}"
            );
        }
    }
}

#[cfg(target_os = "android")]
fn shutdown_active_window(active_vulkan_window: &mut Option<ActiveVulkanWindow>) {
    let Some(active) = active_vulkan_window.as_mut() else {
        return;
    };
    let mut backend = AndroidTitleSessionDrawBackend;
    let outcome = finish_active_frame(active, &mut backend);
    log_retire_outcome(outcome);

    // Never destroy the device graph or forget guest NvDrv IDs while there is
    // still an in-flight fence, an unacknowledged queued batch, or a prepared
    // resource reservation whose cancellation failed. This is a deliberate
    // fail-safe leak on shutdown; reclaiming these objects without proof would
    // risk freeing buffers still referenced by the GPU or losing syncpoints.
    let unresolved = active.frame_coordinator.has_queued()
        || active.frame_coordinator.has_in_flight()
        || active.pending_gpu_memory_submission_serial.is_some()
        || active.in_flight_gpu_memory_submission_serial.is_some()
        || active.fence_completed_gpu_memory_submission_serial.is_some();
    if unresolved {
        eprintln!("Peanuts Vulkan shutdown retained unresolved guest submissions and the complete native device graph");
        if let Some(orphaned) = active_vulkan_window.take() {
            core::mem::forget(orphaned);
        }
        return;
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
                                let swapchain_ready = match gpu.create_or_resize_swapchain(width, height) {
                                    Ok(swapchain) => {
                                        eprintln!(
                                            "Peanuts Vulkan initialized: {}; swapchain {}x{} with {} images",
                                            gpu.physical_device_name(),
                                            swapchain.extent.width,
                                            swapchain.extent.height,
                                            swapchain.image_count
                                        );
                                        true
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan swapchain initialization failed: {error:?}");
                                        false
                                    }
                                };
                                let graphics_limits = gpu.graphics_device_limits();
                                let bringup_batch = match MaxwellBringupTriangleFixture::try_new() {
                                    Ok(fixture) => match fixture.decode_and_stage(&graphics_limits) {
                                        Ok(batch) => Some(batch),
                                        Err(error) => {
                                            eprintln!("Peanuts Maxwell bring-up draw decode failed: {error}");
                                            None
                                        }
                                    },
                                    Err(error) => {
                                        eprintln!("Peanuts Maxwell bring-up fixture allocation failed: {error:?}");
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
                                    guest_buffer_upload_cache: GuestGpuUploadCache::default(),
                                    next_gpu_memory_submission_serial: 1,
                                    pending_gpu_memory_submission_serial: None,
                                    pending_gpu_memory_session_handle: None,
                                    pending_gpu_memory_cancel_required: false,
                                    in_flight_gpu_memory_submission_serial: None,
                                    fence_completed_gpu_memory_submission_serial: None,
                                    next_swapchain_retry_at: if swapchain_ready {
                                        None
                                    } else {
                                        Some(Instant::now() + Duration::from_millis(250))
                                    },
                                    swapchain_recreation_pending: !swapchain_ready,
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
                            .create_or_resize_swapchain(width, height)
                            .err()
                            .map(|error| format!("{error:?}"));
                        active.swapchain_recreation_pending = err.is_some();
                        active.next_swapchain_retry_at = err.as_ref().map(|_| {
                            Instant::now() + Duration::from_millis(250)
                        });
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
            // Swapchain construction may fail after the old swapchain is
            // retired. Keep the window/device alive and retry with backoff
            // instead of waiting forever for another Android resize event.
            if (active.swapchain_recreation_pending || active._gpu.swapchain_info().is_none())
                && active.next_swapchain_retry_at
                    .map_or(true, |deadline| Instant::now() >= deadline)
            {
                active.next_swapchain_retry_at =
                    Some(Instant::now() + Duration::from_millis(250));
                let width = active._window.width().max(0) as u32;
                let height = active._window.height().max(0) as u32;
                if width > 0 && height > 0 {
                    match active._gpu.create_or_resize_swapchain(width, height) {
                        Ok(info) => {
                            eprintln!(
                                "Peanuts Vulkan swapchain recovered: {}x{} with {} images",
                                info.extent.width, info.extent.height, info.image_count
                            );
                            active.next_swapchain_retry_at = None;
                            active.swapchain_recreation_pending = false;
                            if let Some(executor) = active.graphics_executor.as_mut() {
                                executor.clear_pipelines();
                            }
                        }
                        Err(error) => {
                            eprintln!("Peanuts Vulkan swapchain retry failed: {error:?}");
                        }
                    }
                }
            }
            if active._gpu.swapchain_info().is_some() && !active.swapchain_recreation_pending {
                let clear = [0.012, 0.020, 0.035, 1.0];
                let mut backend = AndroidTitleSessionDrawBackend;
                        log_retire_outcome(retire_active_frame(active, &mut backend));
                retry_cancelled_prepared_gpu_submission(active);
                reconcile_guest_gpu_cache_session(active, active_title_session_handle());
                let graphics_limits = active._gpu.graphics_device_limits();
                let mut need_recreate = false;
                let mut live_stage_failed = false;
                // Read coordinator flags before borrowing its staged batch mutably.
                let previous_frame_unretired = active.pending_gpu_memory_cancel_required
                    || active.in_flight_gpu_memory_submission_serial.is_some()
                    || active.fence_completed_gpu_memory_submission_serial.is_some()
                    || active.frame_coordinator.has_in_flight();
                let live_present = match active
                    .frame_coordinator
                    .prepare_next_batch(&graphics_limits, &mut backend)
                {
                    Ok(Some((session_handle, live_batch))) => {
                        if previous_frame_unretired
                        {
                            // Keep this already-staged batch queued. A previous
                            // frame's fence/manager retirement must not turn a
                            // transient pause into guest submission cancellation.
                            eprintln!("Peanuts guest GPU submission remains pinned after an unretired fence; live draws are paused");
                            live_stage_failed = true;
                            None
                        } else {
                            match prepare_native_gpu_submission(
                                session_handle,
                                &active._gpu,
                                &mut active.guest_buffer_upload_cache,
                                &mut active.next_gpu_memory_submission_serial,
                                &mut active.pending_gpu_memory_submission_serial,
                                &mut active.pending_gpu_memory_session_handle,
                                live_batch,
                            ) {
                                Ok(native_bindings) => {
                                    let result = match active.graphics_executor.as_mut() {
                                        Some(executor) => Some(
                                            active._gpu.present_graphics_draws_with_native_buffers_tracked(
                                                clear, executor, live_batch, &native_bindings,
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
                            if error.recreate_swapchain {
                                need_recreate = true;
                            }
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
                    active.swapchain_recreation_pending = true;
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
                        match result {
                            Ok(_) => {
                                active.next_swapchain_retry_at = None;
                                active.swapchain_recreation_pending = false;
                            }
                            Err(error) => {
                                active.swapchain_recreation_pending = true;
                                active.next_swapchain_retry_at =
                                    Some(Instant::now() + Duration::from_millis(250));
                                eprintln!("Peanuts Vulkan swapchain recreation failed: {error:?}");
                            }
                        }
                    } else {
                        // The window is currently minimized; do not present to
                        // the retired/out-of-date swapchain. Retry after backoff
                        // until Android reports a nonzero extent.
                        active.next_swapchain_retry_at =
                            Some(Instant::now() + Duration::from_millis(250));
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
    fn failed_fence_confirmed_memory_retirement_preserves_serial_for_retry() {
        let mut serial = Some(17_u64);
        let failed = retry_confirmed_gpu_memory_retirement(&mut serial, |_| {
            Err("injected retirement metadata failure")
        });
        assert_eq!(failed, Err("injected retirement metadata failure"));
        assert_eq!(serial, Some(17));

        let retried = retry_confirmed_gpu_memory_retirement(&mut serial, |value| {
            assert_eq!(value, 17);
            Ok::<(), &str>(())
        });
        assert_eq!(retried, Ok(()));
        assert_eq!(serial, None);
    }

    #[test]
    fn empty_fence_confirmed_memory_retirement_is_a_noop() {
        let mut serial = None;
        let result = retry_confirmed_gpu_memory_retirement(&mut serial, |_| {
            Err("must not be called")
        });
        assert_eq!(result, Ok(()));
        assert_eq!(serial, None);
    }

    #[test]
    fn shell_abi_version_is_stable() {
        assert_eq!(peanuts_android_shell_abi_version(), 1);
    }
}
