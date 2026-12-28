//! Rust NativeActivity runtime integrated into the single JNI/Vulkan DSO.
//!
//! Activity lifecycle, title registry access, Vulkan device, guest draw
//! coordination and presentation are linked into the same shared object.
//! JNI title creation and NativeActivity therefore share one process-local
//! Rust title-session registry.

#[cfg(target_os = "android")]
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
#[cfg(target_os = "android")]
fn inspect_external_package_on_worker(
    app: &AndroidApp,
    saf_snapshot_tx: mpsc::SyncSender<Arc<SafLibrarySnapshot>>,
) {
    let worker_app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("rust-package-intent".to_owned())
        .spawn(move || {
            match crate::android_saf::ingest_launch_tree_intent(&worker_app) {
                Ok(Some(grant)) => eprintln!(
                    "Rust SAF persisted a {} folder grant (read={}, write={})",
                    grant.role.key(), grant.read_granted, grant.write_granted
                ),
                Ok(None) => {}
                Err(error) => eprintln!("Rust SAF tree grant could not be persisted: {error}"),
            }
            match crate::android_saf::saved_tree_grants(&worker_app) {
                Ok(grants) if !grants.is_empty() => eprintln!(
                    "Rust SAF restored {} persisted folder grants",
                    grants.len()
                ),
                Ok(_) => {}
                Err(error) => eprintln!("Rust SAF persisted folder restore failed: {error}"),
            }
            match crate::android_saf::snapshot_package_library(&worker_app) {
                Ok(snapshot) => {
                    let package_count = snapshot
                        .folders
                        .iter()
                        .map(|folder| folder.package_documents.len())
                        .sum::<usize>();
                    eprintln!(
                        "Rust SAF library snapshot ready: {} package candidates across Games/Updates/DLC",
                        package_count
                    );
                    let _ = saf_snapshot_tx.send(Arc::new(snapshot));
                }
                Err(error) => eprintln!("Rust SAF library snapshot failed: {error}"),
            }
            match crate::android_package_intent::inspect_launch_package(&worker_app) {
                Ok(Some(result)) => crate::android_package_intent::log_launch_package_result(result),
                Ok(None) => {}
                Err(error) => {
                    // Never include provider URIs or filesystem paths in logs.
                    eprintln!("Rust package ingress could not open supplied content: {error}");
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("Rust package ingress worker could not start: {error}");
    }
}
#[cfg(target_os = "android")]
fn inspect_saf_package_on_worker(
    app: &AndroidApp,
    role: SafTreeRole,
    document_id: String,
) {
    let worker_app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("rust-saf-package-inspect".to_owned())
        .spawn(move || {
            match crate::android_package_intent::inspect_saf_package_document(
                &worker_app,
                role,
                &document_id,
            ) {
                Ok(result) => {
                    eprintln!("Rust SAF {} package selection:", role.key());
                    crate::android_package_intent::log_launch_package_result(result);
                }
                Err(error) => {
                    // Provider document IDs and URIs are opaque and are not logged.
                    eprintln!("Rust SAF {} package inspection could not open document: {error}", role.key());
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("Rust SAF package inspection worker could not start: {error}");
    }
}


#[cfg(target_os = "android")]
use android_activity::ndk::native_window::NativeWindow;
#[cfg(target_os = "android")]
use crate::android_title_session::{
    active_title_session_handle, AndroidTitleSessionDrawBackend,
};
#[cfg(target_os = "android")]
use crate::android_app_ui::AndroidLauncherUi;
use crate::ash_vulkan_device::{SwapchainPresentStatus, VulkanAndroidDevice};
#[cfg(target_os = "android")]
use crate::ash_vulkan_memory::AshVulkanBufferMemoryBackend;
#[cfg(target_os = "android")]
use crate::guest_gpu_memory_map::{
    GuestGpuBufferIdentity, GuestGpuUploadCacheKey, GuestGpuUploadRevisionCache,
};
#[cfg(target_os = "android")]
use crate::live_gpu_frame_coordinator::{
    FrameRetireOutcome, LiveTitleFrameCoordinator,
};
#[cfg(target_os = "android")]
use crate::maxwell_shader_spirv::emit_sm53_fadd_spirv_batched;
#[cfg(target_os = "android")]
use crate::maxwell_sm53_fadd::{
    lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions,
};
#[cfg(target_os = "android")]
use crate::maxwell_vulkan_compute_executor::PersistentSm53FaddExecutor;
#[cfg(target_os = "android")]
use crate::maxwell_vulkan_graphics_pipeline::{
    GuestBufferUploadSpec, MaxwellBringupTriangleFixture, NativeGpuBufferBinding,
    StagedGraphicsDrawBatch, StagedGraphicsDraw, VulkanGraphicsDrawExecutor,
    MAX_GRAPHICS_DRAW_UPLOAD_BYTES,
};
#[cfg(target_os = "android")]
use crate::parallel_runtime_contracts::{
    GpuAllocationIdentity, GpuWorkKind, PreparedGpuSubmission, ResourceAccess,
};
#[cfg(target_os = "android")]
use crate::tegra_gpu_memory::{
    GpuMemoryError, TegraGpuMemoryManager,
};
#[cfg(target_os = "android")]
use std::time::Duration;
#[cfg(target_os = "android")]
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc};
#[cfg(target_os = "android")]
use crate::android_saf::{SafLibrarySnapshot, SafTreeRole};

#[cfg(target_os = "android")]
static SM53_BATCH_DIAGNOSTIC_RAN: AtomicBool = AtomicBool::new(false);

/// Version of the narrow C ABI used by Android packaging smoke checks.
pub const ANDROID_NATIVE_ACTIVITY_ABI_VERSION: u32 = 1;

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_native_activity_abi_version() -> u32 {
    ANDROID_NATIVE_ACTIVITY_ABI_VERSION
}

pub fn abi_self_check() -> bool {
    peanuts_android_native_activity_abi_version() == ANDROID_NATIVE_ACTIVITY_ABI_VERSION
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
) -> Result<crate::maxwell_vulkan_compute_executor::PersistentSm53DispatchSummary, String> {
    use crate::maxwell_vulkan_compute_batch::{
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
        // A replacement can retire both the previous revision and one cache
        // eviction. Reserve both slots before allocating or publishing a native
        // resource so retirement itself cannot fail after cache mutation.
        self.retired.try_reserve(2)
            .map_err(|_| "guest GPU upload retirement metadata allocation failed".to_owned())?;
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

        let previous = match self.revisions.try_insert(key, content_revision, allocation) {
            Ok(previous) => previous,
            Err((error, unpublished)) => {
                // The revision map rejected publication. Release the fully
                // initialized but unpublished native allocation transactionally.
                if let Err(release_error) = manager.release(unpublished) {
                    eprintln!("Peanuts unpublished native GPU buffer rollback failed: {release_error:?}");
                }
                return Err(format!("guest GPU upload cache publication failed: {error:?}"));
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
        // Reserve all possible returned allocations before mutating the
        // revision cache. The map method also reserves its temporary vectors
        // before removal, so failure leaves both structures unchanged.
        self.retired.try_reserve(self.revisions.len())
            .map_err(|_| "guest GPU session-retirement metadata allocation failed".to_owned())?;
        let stale = self.revisions.try_remove_other_sessions(session_handle)
            .map_err(|error| format!("guest GPU session retirement failed: {error:?}"))?;
        self.retired.extend(stale);
        Ok(())
    }

    fn collect_retired(
        &mut self,
        manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
    ) {
        // Pop and requeue in the same Vec so the existing capacity is retained.
        // Process only the entries present at entry: a still-pinned allocation
        // is requeued for the next fence collection, not retried in a busy loop.
        let pending_count = self.retired.len();
        for _ in 0..pending_count {
            let Some(allocation) = self.retired.pop() else { break; };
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
    let upload_count = batch.draws.iter().try_fold(0usize, |total, draw| {
        total.checked_add(draw.plan.vertex_uploads.len())
            .and_then(|count| {
                if draw.plan.index_upload.is_some() {
                    count.checked_add(1)
                } else {
                    Some(count)
                }
            })
    }).ok_or_else(|| "native GPU binding count overflow".to_owned())?;
    let mut bindings = Vec::new();
    bindings.try_reserve_exact(upload_count)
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
    session_handle: u64,
    gpu: &VulkanAndroidDevice,
    upload_cache: &mut GuestGpuUploadCache,
    next_submission_serial: &mut u64,
    pending_submission_serial: &mut Option<u64>,
    pending_session_handle: &mut Option<u64>,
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
    if let Some(serial) = *pending_submission_serial {
        if *pending_session_handle != Some(session_handle) {
            manager.cancel_submission(serial)
                .map_err(|error| format!("stale queued native GPU submission cancellation failed: {error:?}"))?;
            *pending_submission_serial = None;
            *pending_session_handle = None;
        }
    }

    upload_cache.retire_other_sessions(session_handle)?;
    if batch.draws.is_empty() {
        upload_cache.collect_retired(manager);
        return Ok(Vec::new());
    }
    let bindings = native_bindings_for_batch(
        manager, upload_cache, session_handle, batch,
    )?;
    if bindings.is_empty() {
        return Err("production guest draw rejected: no native vertex/index buffers were resolved".to_owned());
    }
    if pending_submission_serial.is_none() {
        let mut resource_ids = Vec::new();
        resource_ids.try_reserve_exact(bindings.len())
            .map_err(|_| "native GPU submission resource list allocation failed".to_owned())?;
        for binding in &bindings {
            resource_ids.push(binding.allocation.resource_id);
        }
        resource_ids.sort_unstable();
        resource_ids.dedup();
        let serial = *next_submission_serial;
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
        *pending_submission_serial = Some(serial);
        *pending_session_handle = Some(session_handle);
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
        if submitted {
            active.in_flight_gpu_memory_submission_serial = Some(serial);
            active.in_flight_gpu_memory_submission_committed = false;
            active.in_flight_gpu_memory_fence_signaled = false;
        } else {
            active.pending_gpu_memory_cancel_serial = Some(serial);
        }
        return;
    };
    if submitted {
        active.in_flight_gpu_memory_submission_serial = Some(serial);
        active.in_flight_gpu_memory_submission_committed = false;
        active.in_flight_gpu_memory_fence_signaled = false;
        match manager.commit_submission(serial) {
            Ok(()) => {
                active.in_flight_gpu_memory_submission_committed = true;
                active.next_gpu_memory_submission_serial = serial.checked_add(1).unwrap_or(0);
            }
            Err(error) => {
                // Queue acceptance is already real. Keep the prepared memory
                // pins and retry commit only after this frame's fence signals.
                eprintln!("Native GPU submission {serial} commit failed after queue acceptance: {error:?}");
            }
        }
    } else if let Err(error) = manager.cancel_submission(serial) {
        eprintln!("Unsubmitted native GPU submission {serial} cancellation failed: {error:?}");
        active.pending_gpu_memory_cancel_serial = Some(serial);
    }
}

#[cfg(target_os = "android")]
fn retry_pending_native_gpu_memory_cleanup(
    active: &mut ActiveVulkanWindow,
    current_session: Option<u64>,
) -> Result<(), String> {
    let stale_prepared = active.pending_gpu_memory_submission_serial.is_some()
        && active.pending_gpu_memory_session_handle != current_session;
    if active.pending_gpu_memory_cancel_serial.is_none() && !stale_prepared {
        return Ok(());
    }
    let manager = active._gpu.tegra_gpu_memory_manager()
        .ok_or_else(|| "device-owned native GPU memory manager is unavailable during submission cleanup".to_owned())?;

    if let Some(serial) = active.pending_gpu_memory_cancel_serial {
        manager.cancel_submission(serial)
            .map_err(|error| format!("prepared native GPU submission {serial} cancellation retry failed: {error:?}"))?;
        active.pending_gpu_memory_cancel_serial = None;
    }

    if let Some(serial) = active.pending_gpu_memory_submission_serial {
        if active.pending_gpu_memory_session_handle != current_session {
            manager.cancel_submission(serial)
                .map_err(|error| format!("stale queued native GPU submission {serial} cancellation retry failed: {error:?}"))?;
            active.pending_gpu_memory_submission_serial = None;
            active.pending_gpu_memory_session_handle = None;
        }
    }
    Ok(())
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
            eprintln!("Peanuts stale native GPU cache session retirement deferred: {error}");
        }
        active.guest_buffer_upload_cache.collect_retired(manager);
    }
}

#[cfg(target_os = "android")]
fn retire_native_gpu_memory_after_fence(active: &mut ActiveVulkanWindow, context: &str) {
    if !active.in_flight_gpu_memory_fence_signaled {
        return;
    }
    let Some(serial) = active.in_flight_gpu_memory_submission_serial else {
        active.in_flight_gpu_memory_submission_committed = false;
        active.in_flight_gpu_memory_fence_signaled = false;
        return;
    };
    let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
        eprintln!("Native GPU manager unavailable while retiring {context} submission {serial}");
        return;
    };

    if !active.in_flight_gpu_memory_submission_committed {
        match manager.commit_submission(serial) {
            Ok(()) => {
                active.in_flight_gpu_memory_submission_committed = true;
                active.next_gpu_memory_submission_serial = serial.checked_add(1).unwrap_or(0);
            }
            Err(error) => {
                eprintln!("Native GPU submission {serial} deferred commit retry after fence: {error:?}");
                return;
            }
        }
    }

    match manager.complete_submission(serial) {
        Ok(_) => {
            active.in_flight_gpu_memory_submission_serial = None;
            active.in_flight_gpu_memory_submission_committed = false;
            active.in_flight_gpu_memory_fence_signaled = false;
        }
        Err(error) => {
            // The fence is already signaled. Preserve the exact serial and retry
            // manager retirement on the next app-loop pass without resubmitting.
            eprintln!("Native GPU submission {serial} fence retirement retry required: {error:?}");
        }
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
    if matches!(
        &outcome,
        FrameRetireOutcome::Completed { .. } | FrameRetireOutcome::BackendError { .. }
    ) {
        active.in_flight_gpu_memory_fence_signaled = true;
    }
    retire_native_gpu_memory_after_fence(active, "frame");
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
    if matches!(
        &outcome,
        FrameRetireOutcome::Completed { .. } | FrameRetireOutcome::BackendError { .. }
    ) {
        active.in_flight_gpu_memory_fence_signaled = true;
    }
    retire_native_gpu_memory_after_fence(active, "shutdown");

    if let Some(serial) = active.pending_gpu_memory_cancel_serial.take() {
        if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
            if let Err(error) = manager.cancel_submission(serial) {
                eprintln!("Prepared native GPU submission {serial} shutdown cancellation retry failed: {error:?}");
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
    guest_buffer_upload_cache: GuestGpuUploadCache,
    next_gpu_memory_submission_serial: u64,
    pending_gpu_memory_submission_serial: Option<u64>,
    pending_gpu_memory_session_handle: Option<u64>,
    in_flight_gpu_memory_submission_serial: Option<u64>,
    in_flight_gpu_memory_submission_committed: bool,
    in_flight_gpu_memory_fence_signaled: bool,
    pending_gpu_memory_cancel_serial: Option<u64>,
    // Drop renderer resources before the Vulkan device and render pass owner.
    launcher_ui: Option<AndroidLauncherUi>,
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
    let (saf_snapshot_tx, saf_snapshot_rx) = mpsc::sync_channel(1);
    inspect_external_package_on_worker(&app, saf_snapshot_tx);
    let mut latest_saf_snapshot = Arc::new(SafLibrarySnapshot::default());
    let mut destroy_requested = false;
    let mut native_window_available = app.native_window().is_some();
    let mut input_events_seen = 0_u64;
    let mut input_hat_tracker = crate::android_hid::HatDpadTracker::new();
    let mut input_session_handle = active_title_session_handle();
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
                                let launcher_ui = match AndroidLauncherUi::new(&gpu) {
                                    Ok(mut ui) => {
                                        ui.set_library_snapshot(Arc::clone(&latest_saf_snapshot));
                                        eprintln!("Peanuts Rust egui/Vulkan launcher initialized");
                                        Some(ui)
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts Rust launcher UI unavailable: {error}");
                                        None
                                    }
                                };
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
                                    in_flight_gpu_memory_submission_serial: None,
                                    in_flight_gpu_memory_submission_committed: false,
                                    in_flight_gpu_memory_fence_signaled: false,
                                    pending_gpu_memory_cancel_serial: None,
                                    launcher_ui,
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
                    // Touch points are window-relative and cannot survive a
                    // surface loss. Keep controller connection/session state.
                    if let Some(session) = input_session_handle {
                        let _ = crate::android_title_session::clear_title_hid_touches(session);
                    }
                    input_hat_tracker.reset();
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
                        active.launcher_ui.take();
                        let err = active
                            ._gpu
                            .create_or_resize_swapchain(width, height)
                            .err()
                            .map(|error| format!("{error:?}"));
                        if err.is_none() {
                            active.launcher_ui = match AndroidLauncherUi::new(&active._gpu) {
                                Ok(mut ui) => {
                                    ui.set_library_snapshot(Arc::clone(&latest_saf_snapshot));
                                    Some(ui)
                                }
                                Err(error) => {
                                    eprintln!("Peanuts launcher UI recreation failed: {error}");
                                    None
                                }
                            };
                        }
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
                    let session_handle = active_title_session_handle();
                    if session_handle != input_session_handle {
                        if let Some(previous) = input_session_handle {
                            let _ = crate::android_title_session::clear_title_hid_touches(previous);
                        }
                        input_hat_tracker.reset();
                        input_session_handle = session_handle;
                    }
                    let surface_size = app.native_window().map(|window| (
                        window.width().max(0) as u32,
                        window.height().max(0) as u32,
                    ));
                    if let Ok(mut input_events) = app.input_events_iter() {
                        while input_events.next(|input| {
                            input_events_seen = input_events_seen.saturating_add(1);
                            let launcher_handled = session_handle.is_none()
                                && active_vulkan_window
                                    .as_mut()
                                    .and_then(|active| active.launcher_ui.as_mut())
                                    .is_some_and(|ui| ui.handle_android_input(input, surface_size));
                            let title_status = crate::android_hid::forward_android_input_event(
                                input,
                                session_handle,
                                surface_size,
                                &mut input_hat_tracker,
                            );
                            if launcher_handled {
                                InputStatus::Handled
                            } else {
                                title_status
                            }
                        }) {}
                    }
                }
                PollEvent::Main(MainEvent::LostFocus) => {
                    if let Some(active) = active_vulkan_window.as_mut() {
                        if let Some(ui) = active.launcher_ui.as_mut() {
                            ui.reset_input();
                        }
                    }
                    if let Some(session) = input_session_handle {
                        let _ = crate::android_title_session::clear_title_hid_touches(session);
                    }
                    input_hat_tracker.reset();
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    if let Some(session) = input_session_handle {
                        let _ = crate::android_title_session::clear_title_hid_touches(session);
                    }
                    input_hat_tracker.reset();
                    shutdown_active_window(&mut active_vulkan_window);
                    destroy_requested = true;
                }
                PollEvent::Wake | PollEvent::Timeout => {}
                _ => {}
            }
        });

        while let Ok(snapshot) = saf_snapshot_rx.try_recv() {
            latest_saf_snapshot = snapshot;
            if let Some(ui) = active_vulkan_window
                .as_mut()
                .and_then(|active| active.launcher_ui.as_mut())
            {
                ui.set_library_snapshot(Arc::clone(&latest_saf_snapshot));
            }
        }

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
                let mut backend = AndroidTitleSessionDrawBackend;
                        log_retire_outcome(retire_active_frame(active, &mut backend));
                reconcile_guest_gpu_cache_session(active, active_title_session_handle());
                let graphics_limits = active._gpu.graphics_device_limits();
                let mut need_recreate = false;
                let mut live_stage_failed = false;
                if active.in_flight_gpu_memory_submission_serial.is_some()
                    || active.frame_coordinator.has_in_flight()
                {
                    live_stage_failed = true;
                }
                if !live_stage_failed {
                    if let Err(error) = retry_pending_native_gpu_memory_cleanup(
                        active, active_title_session_handle(),
                    ) {
                        eprintln!("Peanuts native GPU memory cleanup is still pending: {error}");
                        live_stage_failed = true;
                    }
                }
                let live_present = if live_stage_failed {
                    None
                } else {
                    // Split the mutable owner into disjoint fields. The batch
                    // stays borrowed from the coordinator through Vulkan
                    // recording/submission; its staging byte vector is never cloned.
                    let frame_coordinator = &mut active.frame_coordinator;
                    let gpu = &mut active._gpu;
                    let graphics_executor = &mut active.graphics_executor;
                    let upload_cache = &mut active.guest_buffer_upload_cache;
                    let next_submission_serial = &mut active.next_gpu_memory_submission_serial;
                    let pending_submission_serial = &mut active.pending_gpu_memory_submission_serial;
                    let pending_session_handle = &mut active.pending_gpu_memory_session_handle;
                    match frame_coordinator.prepare_next_batch_with_session(&graphics_limits, &mut backend) {
                        Ok(Some((session_handle, live_batch))) => {
                            match prepare_native_gpu_submission(
                                session_handle,
                                gpu,
                                upload_cache,
                                next_submission_serial,
                                pending_submission_serial,
                                pending_session_handle,
                                live_batch,
                            ) {
                                Ok(native_bindings) => {
                                    let result = match graphics_executor.as_mut() {
                                        Some(executor) => Some(
                                            gpu.present_graphics_draws_with_native_buffers_tracked(
                                                clear, executor, live_batch, &native_bindings,
                                            )
                                        ),
                                        None if live_batch.draws.is_empty() => {
                                            Some(gpu.present_clear_frame_tracked(clear))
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
                        Ok(None) => None,
                        Err(error) => {
                            eprintln!("Peanuts live Maxwell draw stage failed: {error:?}");
                            live_stage_failed = true;
                            None
                        }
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
                    let mut selected_saf_document = None;
                    let present_result = if let Some(ui) = active.launcher_ui.as_mut() {
                        let result = ui
                            .present(&mut active._gpu, clear)
                            .map(|outcome| outcome.status)
                            .map_err(|error| error.error);
                        selected_saf_document = ui.take_selected_document();
                        result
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
//! Rust NativeActivity runtime integrated into the single JNI/Vulkan DSO.
//!
//! Activity lifecycle, title registry access, Vulkan device, guest draw
//! coordination and presentation are linked into the same shared object.
//! JNI title creation and NativeActivity therefore share one process-local
//! Rust title-session registry.

#[cfg(target_os = "android")]
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
#[cfg(target_os = "android")]
fn inspect_external_package_on_worker(
    app: &AndroidApp,
    saf_snapshot_tx: mpsc::SyncSender<Arc<SafLibrarySnapshot>>,
) {
    let worker_app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("rust-package-intent".to_owned())
        .spawn(move || {
            match crate::android_saf::ingest_launch_tree_intent(&worker_app) {
                Ok(Some(grant)) => eprintln!(
                    "Rust SAF persisted a {} folder grant (read={}, write={})",
                    grant.role.key(), grant.read_granted, grant.write_granted
                ),
                Ok(None) => {}
                Err(error) => eprintln!("Rust SAF tree grant could not be persisted: {error}"),
            }
            match crate::android_saf::saved_tree_grants(&worker_app) {
                Ok(grants) if !grants.is_empty() => eprintln!(
                    "Rust SAF restored {} persisted folder grants",
                    grants.len()
                ),
                Ok(_) => {}
                Err(error) => eprintln!("Rust SAF persisted folder restore failed: {error}"),
            }
            match crate::android_saf::snapshot_package_library(&worker_app) {
                Ok(snapshot) => {
                    let package_count = snapshot
                        .folders
                        .iter()
                        .map(|folder| folder.package_documents.len())
                        .sum::<usize>();
                    eprintln!(
                        "Rust SAF library snapshot ready: {} package candidates across Games/Updates/DLC",
                        package_count
                    );
                    let _ = saf_snapshot_tx.send(Arc::new(snapshot));
                }
                Err(error) => eprintln!("Rust SAF library snapshot failed: {error}"),
            }
            match crate::android_package_intent::inspect_launch_package(&worker_app) {
                Ok(Some(result)) => crate::android_package_intent::log_launch_package_result(result),
                Ok(None) => {}
                Err(error) => {
                    // Never include provider URIs or filesystem paths in logs.
                    eprintln!("Rust package ingress could not open supplied content: {error}");
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("Rust package ingress worker could not start: {error}");
    }
}
#[cfg(target_os = "android")]
fn inspect_saf_package_on_worker(
    app: &AndroidApp,
    role: SafTreeRole,
    document_id: String,
) {
    let worker_app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("rust-saf-package-inspect".to_owned())
        .spawn(move || {
            match crate::android_package_intent::inspect_saf_package_document(
                &worker_app,
                role,
                &document_id,
            ) {
                Ok(result) => {
                    eprintln!("Rust SAF {} package selection:", role.key());
                    crate::android_package_intent::log_launch_package_result(result);
                }
                Err(error) => {
                    // Provider document IDs and URIs are opaque and are not logged.
                    eprintln!("Rust SAF {} package inspection could not open document: {error}", role.key());
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("Rust SAF package inspection worker could not start: {error}");
    }
}


#[cfg(target_os = "android")]
use android_activity::ndk::native_window::NativeWindow;
#[cfg(target_os = "android")]
use crate::android_title_session::{
    active_title_session_handle, AndroidTitleSessionDrawBackend,
};
#[cfg(target_os = "android")]
use crate::android_app_ui::AndroidLauncherUi;
use crate::ash_vulkan_device::{SwapchainPresentStatus, VulkanAndroidDevice};
#[cfg(target_os = "android")]
use crate::ash_vulkan_memory::AshVulkanBufferMemoryBackend;
#[cfg(target_os = "android")]
use crate::guest_gpu_memory_map::{
    GuestGpuBufferIdentity, GuestGpuUploadCacheKey, GuestGpuUploadRevisionCache,
};
#[cfg(target_os = "android")]
use crate::live_gpu_frame_coordinator::{
    FrameRetireOutcome, LiveTitleFrameCoordinator,
};
#[cfg(target_os = "android")]
use crate::maxwell_shader_spirv::emit_sm53_fadd_spirv_batched;
#[cfg(target_os = "android")]
use crate::maxwell_sm53_fadd::{
    lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions,
};
#[cfg(target_os = "android")]
use crate::maxwell_vulkan_compute_executor::PersistentSm53FaddExecutor;
#[cfg(target_os = "android")]
use crate::maxwell_vulkan_graphics_pipeline::{
    GuestBufferUploadSpec, MaxwellBringupTriangleFixture, NativeGpuBufferBinding,
    StagedGraphicsDrawBatch, StagedGraphicsDraw, VulkanGraphicsDrawExecutor,
    MAX_GRAPHICS_DRAW_UPLOAD_BYTES,
};
#[cfg(target_os = "android")]
use crate::parallel_runtime_contracts::{
    GpuAllocationIdentity, GpuWorkKind, PreparedGpuSubmission, ResourceAccess,
};
#[cfg(target_os = "android")]
use crate::tegra_gpu_memory::{
    GpuMemoryError, TegraGpuMemoryManager,
};
#[cfg(target_os = "android")]
use std::time::Duration;
#[cfg(target_os = "android")]
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc};
#[cfg(target_os = "android")]
use crate::android_saf::{SafLibrarySnapshot, SafTreeRole};

#[cfg(target_os = "android")]
static SM53_BATCH_DIAGNOSTIC_RAN: AtomicBool = AtomicBool::new(false);

/// Version of the narrow C ABI used by Android packaging smoke checks.
pub const ANDROID_NATIVE_ACTIVITY_ABI_VERSION: u32 = 1;

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_native_activity_abi_version() -> u32 {
    ANDROID_NATIVE_ACTIVITY_ABI_VERSION
}

pub fn abi_self_check() -> bool {
    peanuts_android_native_activity_abi_version() == ANDROID_NATIVE_ACTIVITY_ABI_VERSION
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
) -> Result<crate::maxwell_vulkan_compute_executor::PersistentSm53DispatchSummary, String> {
    use crate::maxwell_vulkan_compute_batch::{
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
        // A replacement can retire both the previous revision and one cache
        // eviction. Reserve both slots before allocating or publishing a native
        // resource so retirement itself cannot fail after cache mutation.
        self.retired.try_reserve(2)
            .map_err(|_| "guest GPU upload retirement metadata allocation failed".to_owned())?;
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

        let previous = match self.revisions.try_insert(key, content_revision, allocation) {
            Ok(previous) => previous,
            Err((error, unpublished)) => {
                // The revision map rejected publication. Release the fully
                // initialized but unpublished native allocation transactionally.
                if let Err(release_error) = manager.release(unpublished) {
                    eprintln!("Peanuts unpublished native GPU buffer rollback failed: {release_error:?}");
                }
                return Err(format!("guest GPU upload cache publication failed: {error:?}"));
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
        // Reserve all possible returned allocations before mutating the
        // revision cache. The map method also reserves its temporary vectors
        // before removal, so failure leaves both structures unchanged.
        self.retired.try_reserve(self.revisions.len())
            .map_err(|_| "guest GPU session-retirement metadata allocation failed".to_owned())?;
        let stale = self.revisions.try_remove_other_sessions(session_handle)
            .map_err(|error| format!("guest GPU session retirement failed: {error:?}"))?;
        self.retired.extend(stale);
        Ok(())
    }

    fn collect_retired(
        &mut self,
        manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
    ) {
        // Pop and requeue in the same Vec so the existing capacity is retained.
        // Process only the entries present at entry: a still-pinned allocation
        // is requeued for the next fence collection, not retried in a busy loop.
        let pending_count = self.retired.len();
        for _ in 0..pending_count {
            let Some(allocation) = self.retired.pop() else { break; };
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
    let upload_count = batch.draws.iter().try_fold(0usize, |total, draw| {
        total.checked_add(draw.plan.vertex_uploads.len())
            .and_then(|count| {
                if draw.plan.index_upload.is_some() {
                    count.checked_add(1)
                } else {
                    Some(count)
                }
            })
    }).ok_or_else(|| "native GPU binding count overflow".to_owned())?;
    let mut bindings = Vec::new();
    bindings.try_reserve_exact(upload_count)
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
    session_handle: u64,
    gpu: &VulkanAndroidDevice,
    upload_cache: &mut GuestGpuUploadCache,
    next_submission_serial: &mut u64,
    pending_submission_serial: &mut Option<u64>,
    pending_session_handle: &mut Option<u64>,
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
    if let Some(serial) = *pending_submission_serial {
        if *pending_session_handle != Some(session_handle) {
            manager.cancel_submission(serial)
                .map_err(|error| format!("stale queued native GPU submission cancellation failed: {error:?}"))?;
            *pending_submission_serial = None;
            *pending_session_handle = None;
        }
    }

    upload_cache.retire_other_sessions(session_handle)?;
    if batch.draws.is_empty() {
        upload_cache.collect_retired(manager);
        return Ok(Vec::new());
    }
    let bindings = native_bindings_for_batch(
        manager, upload_cache, session_handle, batch,
    )?;
    if bindings.is_empty() {
        return Err("production guest draw rejected: no native vertex/index buffers were resolved".to_owned());
    }
    if pending_submission_serial.is_none() {
        let mut resource_ids = Vec::new();
        resource_ids.try_reserve_exact(bindings.len())
            .map_err(|_| "native GPU submission resource list allocation failed".to_owned())?;
        for binding in &bindings {
            resource_ids.push(binding.allocation.resource_id);
        }
        resource_ids.sort_unstable();
        resource_ids.dedup();
        let serial = *next_submission_serial;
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
        *pending_submission_serial = Some(serial);
        *pending_session_handle = Some(session_handle);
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
        if submitted {
            active.in_flight_gpu_memory_submission_serial = Some(serial);
            active.in_flight_gpu_memory_submission_committed = false;
            active.in_flight_gpu_memory_fence_signaled = false;
        } else {
            active.pending_gpu_memory_cancel_serial = Some(serial);
        }
        return;
    };
    if submitted {
        active.in_flight_gpu_memory_submission_serial = Some(serial);
        active.in_flight_gpu_memory_submission_committed = false;
        active.in_flight_gpu_memory_fence_signaled = false;
        match manager.commit_submission(serial) {
            Ok(()) => {
                active.in_flight_gpu_memory_submission_committed = true;
                active.next_gpu_memory_submission_serial = serial.checked_add(1).unwrap_or(0);
            }
            Err(error) => {
                // Queue acceptance is already real. Keep the prepared memory
                // pins and retry commit only after this frame's fence signals.
                eprintln!("Native GPU submission {serial} commit failed after queue acceptance: {error:?}");
            }
        }
    } else if let Err(error) = manager.cancel_submission(serial) {
        eprintln!("Unsubmitted native GPU submission {serial} cancellation failed: {error:?}");
        active.pending_gpu_memory_cancel_serial = Some(serial);
    }
}

#[cfg(target_os = "android")]
fn retry_pending_native_gpu_memory_cleanup(
    active: &mut ActiveVulkanWindow,
    current_session: Option<u64>,
) -> Result<(), String> {
    let stale_prepared = active.pending_gpu_memory_submission_serial.is_some()
        && active.pending_gpu_memory_session_handle != current_session;
    if active.pending_gpu_memory_cancel_serial.is_none() && !stale_prepared {
        return Ok(());
    }
    let manager = active._gpu.tegra_gpu_memory_manager()
        .ok_or_else(|| "device-owned native GPU memory manager is unavailable during submission cleanup".to_owned())?;

    if let Some(serial) = active.pending_gpu_memory_cancel_serial {
        manager.cancel_submission(serial)
            .map_err(|error| format!("prepared native GPU submission {serial} cancellation retry failed: {error:?}"))?;
        active.pending_gpu_memory_cancel_serial = None;
    }

    if let Some(serial) = active.pending_gpu_memory_submission_serial {
        if active.pending_gpu_memory_session_handle != current_session {
            manager.cancel_submission(serial)
                .map_err(|error| format!("stale queued native GPU submission {serial} cancellation retry failed: {error:?}"))?;
            active.pending_gpu_memory_submission_serial = None;
            active.pending_gpu_memory_session_handle = None;
        }
    }
    Ok(())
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
            eprintln!("Peanuts stale native GPU cache session retirement deferred: {error}");
        }
        active.guest_buffer_upload_cache.collect_retired(manager);
    }
}

#[cfg(target_os = "android")]
fn retire_native_gpu_memory_after_fence(active: &mut ActiveVulkanWindow, context: &str) {
    if !active.in_flight_gpu_memory_fence_signaled {
        return;
    }
    let Some(serial) = active.in_flight_gpu_memory_submission_serial else {
        active.in_flight_gpu_memory_submission_committed = false;
        active.in_flight_gpu_memory_fence_signaled = false;
        return;
    };
    let Some(manager) = active._gpu.tegra_gpu_memory_manager() else {
        eprintln!("Native GPU manager unavailable while retiring {context} submission {serial}");
        return;
    };

    if !active.in_flight_gpu_memory_submission_committed {
        match manager.commit_submission(serial) {
            Ok(()) => {
                active.in_flight_gpu_memory_submission_committed = true;
                active.next_gpu_memory_submission_serial = serial.checked_add(1).unwrap_or(0);
            }
            Err(error) => {
                eprintln!("Native GPU submission {serial} deferred commit retry after fence: {error:?}");
                return;
            }
        }
    }

    match manager.complete_submission(serial) {
        Ok(_) => {
            active.in_flight_gpu_memory_submission_serial = None;
            active.in_flight_gpu_memory_submission_committed = false;
            active.in_flight_gpu_memory_fence_signaled = false;
        }
        Err(error) => {
            // The fence is already signaled. Preserve the exact serial and retry
            // manager retirement on the next app-loop pass without resubmitting.
            eprintln!("Native GPU submission {serial} fence retirement retry required: {error:?}");
        }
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
    if matches!(
        &outcome,
        FrameRetireOutcome::Completed { .. } | FrameRetireOutcome::BackendError { .. }
    ) {
        active.in_flight_gpu_memory_fence_signaled = true;
    }
    retire_native_gpu_memory_after_fence(active, "frame");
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
    if matches!(
        &outcome,
        FrameRetireOutcome::Completed { .. } | FrameRetireOutcome::BackendError { .. }
    ) {
        active.in_flight_gpu_memory_fence_signaled = true;
    }
    retire_native_gpu_memory_after_fence(active, "shutdown");

    if let Some(serial) = active.pending_gpu_memory_cancel_serial.take() {
        if let Some(manager) = active._gpu.tegra_gpu_memory_manager() {
            if let Err(error) = manager.cancel_submission(serial) {
                eprintln!("Prepared native GPU submission {serial} shutdown cancellation retry failed: {error:?}");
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
    guest_buffer_upload_cache: GuestGpuUploadCache,
    next_gpu_memory_submission_serial: u64,
    pending_gpu_memory_submission_serial: Option<u64>,
    pending_gpu_memory_session_handle: Option<u64>,
    in_flight_gpu_memory_submission_serial: Option<u64>,
    in_flight_gpu_memory_submission_committed: bool,
    in_flight_gpu_memory_fence_signaled: bool,
    pending_gpu_memory_cancel_serial: Option<u64>,
    // Drop renderer resources before the Vulkan device and render pass owner.
    launcher_ui: Option<AndroidLauncherUi>,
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
    let (saf_snapshot_tx, saf_snapshot_rx) = mpsc::sync_channel(1);
    inspect_external_package_on_worker(&app, saf_snapshot_tx);
    let mut latest_saf_snapshot = Arc::new(SafLibrarySnapshot::default());
    let mut destroy_requested = false;
    let mut native_window_available = app.native_window().is_some();
    let mut input_events_seen = 0_u64;
    let mut input_hat_tracker = crate::android_hid::HatDpadTracker::new();
    let mut input_session_handle = active_title_session_handle();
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
                                let launcher_ui = match AndroidLauncherUi::new(&gpu) {
                                    Ok(mut ui) => {
                                        ui.set_library_snapshot(Arc::clone(&latest_saf_snapshot));
                                        eprintln!("Peanuts Rust egui/Vulkan launcher initialized");
                                        Some(ui)
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts Rust launcher UI unavailable: {error}");
                                        None
                                    }
                                };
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
                                    in_flight_gpu_memory_submission_serial: None,
                                    in_flight_gpu_memory_submission_committed: false,
                                    in_flight_gpu_memory_fence_signaled: false,
                                    pending_gpu_memory_cancel_serial: None,
                                    launcher_ui,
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
                    // Touch points are window-relative and cannot survive a
                    // surface loss. Keep controller connection/session state.
                    if let Some(session) = input_session_handle {
                        let _ = crate::android_title_session::clear_title_hid_touches(session);
                    }
                    input_hat_tracker.reset();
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
                        active.launcher_ui.take();
                        let err = active
                            ._gpu
                            .create_or_resize_swapchain(width, height)
                            .err()
                            .map(|error| format!("{error:?}"));
                        if err.is_none() {
                            active.launcher_ui = match AndroidLauncherUi::new(&active._gpu) {
                                Ok(mut ui) => {
                                    ui.set_library_snapshot(Arc::clone(&latest_saf_snapshot));
                                    Some(ui)
                                }
                                Err(error) => {
                                    eprintln!("Peanuts launcher UI recreation failed: {error}");
                                    None
                                }
                            };
                        }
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
                    let session_handle = active_title_session_handle();
                    if session_handle != input_session_handle {
                        if let Some(previous) = input_session_handle {
                            let _ = crate::android_title_session::clear_title_hid_touches(previous);
                        }
                        input_hat_tracker.reset();
                        input_session_handle = session_handle;
                    }
                    let surface_size = app.native_window().map(|window| (
                        window.width().max(0) as u32,
                        window.height().max(0) as u32,
                    ));
                    if let Ok(mut input_events) = app.input_events_iter() {
                        while input_events.next(|input| {
                            input_events_seen = input_events_seen.saturating_add(1);
                            let launcher_handled = session_handle.is_none()
                                && active_vulkan_window
                                    .as_mut()
                                    .and_then(|active| active.launcher_ui.as_mut())
                                    .is_some_and(|ui| ui.handle_android_input(input, surface_size));
                            let title_status = crate::android_hid::forward_android_input_event(
                                input,
                                session_handle,
                                surface_size,
                                &mut input_hat_tracker,
                            );
                            if launcher_handled {
                                InputStatus::Handled
                            } else {
                                title_status
                            }
                        }) {}
                    }
                }
                PollEvent::Main(MainEvent::LostFocus) => {
                    if let Some(active) = active_vulkan_window.as_mut() {
                        if let Some(ui) = active.launcher_ui.as_mut() {
                            ui.reset_input();
                        }
                    }
                    if let Some(session) = input_session_handle {
                        let _ = crate::android_title_session::clear_title_hid_touches(session);
                    }
                    input_hat_tracker.reset();
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    if let Some(session) = input_session_handle {
                        let _ = crate::android_title_session::clear_title_hid_touches(session);
                    }
                    input_hat_tracker.reset();
                    shutdown_active_window(&mut active_vulkan_window);
                    destroy_requested = true;
                }
                PollEvent::Wake | PollEvent::Timeout => {}
                _ => {}
            }
        });

        while let Ok(snapshot) = saf_snapshot_rx.try_recv() {
            latest_saf_snapshot = snapshot;
            if let Some(ui) = active_vulkan_window
                .as_mut()
                .and_then(|active| active.launcher_ui.as_mut())
            {
                ui.set_library_snapshot(Arc::clone(&latest_saf_snapshot));
            }
        }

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
                let mut backend = AndroidTitleSessionDrawBackend;
                        log_retire_outcome(retire_active_frame(active, &mut backend));
                reconcile_guest_gpu_cache_session(active, active_title_session_handle());
                let graphics_limits = active._gpu.graphics_device_limits();
                let mut need_recreate = false;
                let mut live_stage_failed = false;
                if active.in_flight_gpu_memory_submission_serial.is_some()
                    || active.frame_coordinator.has_in_flight()
                {
                    live_stage_failed = true;
                }
                if !live_stage_failed {
                    if let Err(error) = retry_pending_native_gpu_memory_cleanup(
                        active, active_title_session_handle(),
                    ) {
                        eprintln!("Peanuts native GPU memory cleanup is still pending: {error}");
                        live_stage_failed = true;
                    }
                }
                let live_present = if live_stage_failed {
                    None
                } else {
                    // Split the mutable owner into disjoint fields. The batch
                    // stays borrowed from the coordinator through Vulkan
                    // recording/submission; its staging byte vector is never cloned.
                    let frame_coordinator = &mut active.frame_coordinator;
                    let gpu = &mut active._gpu;
                    let graphics_executor = &mut active.graphics_executor;
                    let upload_cache = &mut active.guest_buffer_upload_cache;
                    let next_submission_serial = &mut active.next_gpu_memory_submission_serial;
                    let pending_submission_serial = &mut active.pending_gpu_memory_submission_serial;
                    let pending_session_handle = &mut active.pending_gpu_memory_session_handle;
                    match frame_coordinator.prepare_next_batch_with_session(&graphics_limits, &mut backend) {
                        Ok(Some((session_handle, live_batch))) => {
                            match prepare_native_gpu_submission(
                                session_handle,
                                gpu,
                                upload_cache,
                                next_submission_serial,
                                pending_submission_serial,
                                pending_session_handle,
                                live_batch,
                            ) {
                                Ok(native_bindings) => {
                                    let result = match graphics_executor.as_mut() {
                                        Some(executor) => Some(
                                            gpu.present_graphics_draws_with_native_buffers_tracked(
                                                clear, executor, live_batch, &native_bindings,
                                            )
                                        ),
                                        None if live_batch.draws.is_empty() => {
                                            Some(gpu.present_clear_frame_tracked(clear))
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
                        Ok(None) => None,
                        Err(error) => {
                            eprintln!("Peanuts live Maxwell draw stage failed: {error:?}");
                            live_stage_failed = true;
                            None
                        }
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
                    let mut selected_saf_document = None;
                    let present_result = if let Some(ui) = active.launcher_ui.as_mut() {
                        let result = ui
                            .present(&mut active._gpu, clear)
                            .map(|outcome| outcome.status)
                            .map_err(|error| error.error);
                        selected_saf_document = ui.take_selected_document();
                        result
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
                    if let Some(selection) = selected_saf_document {
                        inspect_saf_package_on_worker(
                            &app,
                            selection.role,
                            selection.document_id,
                        );
                    }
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
                        active.launcher_ui.take();
                        let result = active._gpu.create_or_resize_swapchain(width, height);
                        if result.is_ok() {
                            active.launcher_ui = match AndroidLauncherUi::new(&active._gpu) {
                                Ok(mut ui) => {
                                    ui.set_library_snapshot(Arc::clone(&latest_saf_snapshot));
                                    Some(ui)
                                }
                                Err(error) => {
                                    eprintln!("Peanuts launcher UI recreation failed: {error}");
                                    None
                                }
                            };
                        }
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
        assert_eq!(peanuts_android_native_activity_abi_version(), 1);
    }
}
