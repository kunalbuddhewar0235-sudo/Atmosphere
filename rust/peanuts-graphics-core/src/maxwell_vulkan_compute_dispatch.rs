//! One-shot Vulkan dispatch and fence-backed readback for the bounded SM53 FADD slice.
//!
//! This is a real device execution path, not a pipeline-creation check. It binds
//! the three shader ABI buffers to the Rust-owned Tegra allocator, submits one
//! invocation, retires the allocation leases only after a fence/idle guarantee,
//! and validates the destination GPR through the allocator's invalidate/readback
//! path. It deliberately avoids a host staging copy.
//!
//! The register-form fixture does not read a constant buffer. Binding 2 therefore
//! uses one 4 KiB page for this diagnostic; CBUF instructions must bind the full
//! 32 x 16,384-word backing range before they are admitted to this path.

use crate::ash_vulkan_device::{
    VulkanAndroidDevice, VulkanAndroidGpuMemoryManager,
};
use crate::maxwell_vulkan_compute_pipeline::OwnedVulkanComputePipeline;
use crate::parallel_runtime_contracts::{
    GpuWorkKind, PreparedGpuSubmission, ResourceAccess,
};
use ash::{vk, vk::Handle, Device};

const GPU_VA_BASE: u64 = 0x4000_0000;
const GPU_VA_PAGE_SIZE: u32 = 4096;
const GPU_VA_PAGE_COUNT: u64 = 1024;
/// This budget reserves one 4 MiB shared Vulkan block under Phase 3.38's
/// 1/32 reserve policy, while keeping the diagnostic's live footprint tiny.
const GPU_MEMORY_BUDGET_BYTES: u64 = 128 * 1024 * 1024;
const GPR_COUNT: usize = 256;
const PREDICATE_COUNT: usize = 7;
const GPR_BYTES: u64 = (GPR_COUNT * core::mem::size_of::<u32>()) as u64;
const PREDICATE_BYTES: u64 =
    (PREDICATE_COUNT * core::mem::size_of::<u32>()) as u64;
const CBUF_DIAGNOSTIC_BYTES: u64 = 4096;
const SUBMISSION_SERIAL: u64 = 1;
const FENCE_TIMEOUT_NS: u64 = 5_000_000_000;
const EXPECTED_R3_BITS: u32 = 0x4080_0000;

struct DispatchObjects<'device> {
    device: &'device Device,
    descriptor_pool: Option<vk::DescriptorPool>,
    command_pool: Option<vk::CommandPool>,
    fence: Option<vk::Fence>,
}

impl<'device> DispatchObjects<'device> {
    fn new(device: &'device Device) -> Self {
        Self {
            device,
            descriptor_pool: None,
            command_pool: None,
            fence: None,
        }
    }
}

impl Drop for DispatchObjects<'_> {
    fn drop(&mut self) {
        unsafe {
            if let Some(fence) = self.fence.take() {
                self.device.destroy_fence(fence, None);
            }
            if let Some(command_pool) = self.command_pool.take() {
                self.device.destroy_command_pool(command_pool, None);
            }
            if let Some(descriptor_pool) = self.descriptor_pool.take() {
                self.device.destroy_descriptor_pool(descriptor_pool, None);
            }
        }
    }
}

/// Cancels a prepared lease only while queue submission has not been accepted.
/// Once queue_submit succeeds this guard is disarmed and only fence/device-idle
/// completion may retire the pinned resources.
struct PreparedSubmissionGuard<'a, 'device> {
    manager: &'a VulkanAndroidGpuMemoryManager<'device>,
    serial: u64,
    armed: bool,
}

impl<'a, 'device> PreparedSubmissionGuard<'a, 'device> {
    fn new(
        manager: &'a VulkanAndroidGpuMemoryManager<'device>,
        serial: u64,
    ) -> Self {
        Self {
            manager,
            serial,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PreparedSubmissionGuard<'_, '_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.manager.cancel_submission(self.serial);
        }
    }
}

fn native_storage_buffer(
    manager: &VulkanAndroidGpuMemoryManager<'_>,
    identity: crate::parallel_runtime_contracts::GpuAllocationIdentity,
) -> Result<vk::Buffer, String> {
    let (raw_handle, reserved_bytes) = manager
        .native_resource_info(identity)
        .map_err(|error| format!("native GPU buffer lookup: {error:?}"))?
        .ok_or_else(|| "GPU memory backend did not expose a native VkBuffer".to_owned())?;
    if raw_handle == 0 || reserved_bytes < identity.byte_len {
        return Err("native VkBuffer range is smaller than its live logical allocation".to_owned());
    }
    Ok(vk::Buffer::from_raw(raw_handle))
}

/// Execute R3 = R1 + R2 using the live Rust GPU-memory manager and a real Vulkan
/// queue submission. Returns the destination register's little-endian bit pattern.
pub fn dispatch_sm53_fadd_once(
    gpu: &VulkanAndroidDevice,
    pipeline: &OwnedVulkanComputePipeline<'_>,
) -> Result<u32, String> {
    if pipeline.descriptor_binding_count() != 3 {
        return Err("SM53 FADD pipeline does not expose its three-buffer ABI".to_owned());
    }

    let manager = gpu
        .create_tegra_gpu_memory_manager(
            GPU_VA_BASE,
            GPU_VA_PAGE_SIZE,
            GPU_VA_PAGE_COUNT,
            GPU_MEMORY_BUDGET_BYTES,
        )
        .map_err(|error| format!("Tegra GPU memory-manager creation: {error:?}"))?;

    let gprs = manager
        .allocate(GPR_BYTES, GPU_VA_PAGE_SIZE as u64, ResourceAccess::ReadWrite)
        .map_err(|error| format!("GPR backing allocation: {error:?}"))?;
    let predicates = manager
        .allocate(PREDICATE_BYTES, GPU_VA_PAGE_SIZE as u64, ResourceAccess::ReadOnly)
        .map_err(|error| format!("predicate backing allocation: {error:?}"))?;
    let constant_buffers = manager
        .allocate(CBUF_DIAGNOSTIC_BYTES, GPU_VA_PAGE_SIZE as u64, ResourceAccess::ReadOnly)
        .map_err(|error| format!("diagnostic CBUF backing allocation: {error:?}"))?;

    // Write straight into the persistently mapped Vulkan backing. This avoids a
    // temporary register Vec and keeps the input path to one direct CPU fill.
    manager
        .write_cpu_with(gprs, 0, GPR_BYTES, |bytes| {
            bytes.fill(0);
            bytes[4..8].copy_from_slice(&1.25_f32.to_bits().to_le_bytes());
            bytes[8..12].copy_from_slice(&2.75_f32.to_bits().to_le_bytes());
            Ok(())
        })
        .map_err(|error| format!("direct GPR backing write: {error:?}"))?
        .map_err(|status| format!("GPR backing writer failed with status {status}"))?;

    manager
        .write_cpu_with(predicates, 0, PREDICATE_BYTES, |bytes| {
            bytes.fill(0);
            Ok(())
        })
        .map_err(|error| format!("direct predicate backing write: {error:?}"))?
        .map_err(|status| format!("predicate backing writer failed with status {status}"))?;

    let gpr_buffer = native_storage_buffer(&manager, gprs)?;
    let predicate_buffer = native_storage_buffer(&manager, predicates)?;
    let cbuf_buffer = native_storage_buffer(&manager, constant_buffers)?;

    let device = gpu.device().as_ref();
    let mut objects = DispatchObjects::new(device);

    let pool_sizes = [vk::DescriptorPoolSize::default()
        .ty(vk::DescriptorType::STORAGE_BUFFER)
        .descriptor_count(3)];
    let descriptor_pool_info = vk::DescriptorPoolCreateInfo::default()
        .pool_sizes(&pool_sizes)
        .max_sets(1);
    objects.descriptor_pool = Some(unsafe {
        device
            .create_descriptor_pool(&descriptor_pool_info, None)
            .map_err(|error| format!("compute descriptor-pool creation: {error:?}"))?
    });
    let descriptor_pool = objects.descriptor_pool
        .ok_or_else(|| "compute descriptor pool missing after successful creation".to_owned())?;
    let set_layouts = [pipeline.descriptor_set_layout()];
    let set_allocate_info = vk::DescriptorSetAllocateInfo::default()
        .descriptor_pool(descriptor_pool)
        .set_layouts(&set_layouts);
    let descriptor_sets = unsafe {
        device
            .allocate_descriptor_sets(&set_allocate_info)
            .map_err(|error| format!("compute descriptor-set allocation: {error:?}"))?
    };
    let descriptor_set = *descriptor_sets
        .first()
        .ok_or_else(|| "Vulkan returned no compute descriptor set".to_owned())?;

    // Descriptor ranges are the logical VkBuffer sizes, never the padded
    // VkDeviceMemory pool-reservation sizes returned for memory accounting.
    let gpr_info = [vk::DescriptorBufferInfo::default()
        .buffer(gpr_buffer)
        .offset(0)
        .range(gprs.byte_len)];
    let predicate_info = [vk::DescriptorBufferInfo::default()
        .buffer(predicate_buffer)
        .offset(0)
        .range(predicates.byte_len)];
    let cbuf_info = [vk::DescriptorBufferInfo::default()
        .buffer(cbuf_buffer)
        .offset(0)
        .range(constant_buffers.byte_len)];
    let descriptor_writes = [
        vk::WriteDescriptorSet::default()
            .dst_set(descriptor_set)
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(&gpr_info),
        vk::WriteDescriptorSet::default()
            .dst_set(descriptor_set)
            .dst_binding(1)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(&predicate_info),
        vk::WriteDescriptorSet::default()
            .dst_set(descriptor_set)
            .dst_binding(2)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(&cbuf_info),
    ];
    unsafe { device.update_descriptor_sets(&descriptor_writes, &[]) };

    let command_pool_info = vk::CommandPoolCreateInfo::default()
        .flags(vk::CommandPoolCreateFlags::TRANSIENT)
        .queue_family_index(gpu.graphics_queue_family());
    objects.command_pool = Some(unsafe {
        device
            .create_command_pool(&command_pool_info, None)
            .map_err(|error| format!("compute command-pool creation: {error:?}"))?
    });
    let command_pool = objects.command_pool
        .ok_or_else(|| "compute command pool missing after successful creation".to_owned())?;
    let command_allocate_info = vk::CommandBufferAllocateInfo::default()
        .command_pool(command_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    let command_buffers = unsafe {
        device
            .allocate_command_buffers(&command_allocate_info)
            .map_err(|error| format!("compute command-buffer allocation: {error:?}"))?
    };
    let command_buffer = *command_buffers
        .first()
        .ok_or_else(|| "Vulkan returned no compute command buffer".to_owned())?;
    let begin_info = vk::CommandBufferBeginInfo::default()
        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
    unsafe {
        device
            .begin_command_buffer(command_buffer, &begin_info)
            .map_err(|error| format!("compute command-buffer begin: {error:?}"))?;
    }

    // Flushes are completed by prepare_submission. These barriers then publish
    // host writes to the compute stage and make the result visible to CPU reads.
    let host_to_compute = [
        vk::BufferMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::HOST_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(gpr_buffer)
            .offset(0)
            .size(gprs.byte_len),
        vk::BufferMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::HOST_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(predicate_buffer)
            .offset(0)
            .size(predicates.byte_len),
    ];
    unsafe {
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::HOST,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &host_to_compute,
            &[],
        );
        device.cmd_bind_pipeline(
            command_buffer,
            vk::PipelineBindPoint::COMPUTE,
            pipeline.pipeline(),
        );
        device.cmd_bind_descriptor_sets(
            command_buffer,
            vk::PipelineBindPoint::COMPUTE,
            pipeline.pipeline_layout(),
            0,
            &[descriptor_set],
            &[],
        );
        device.cmd_dispatch(command_buffer, 1, 1, 1);
        let compute_to_host = [vk::BufferMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::SHADER_WRITE)
            .dst_access_mask(vk::AccessFlags::HOST_READ)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(gpr_buffer)
            .offset(0)
            .size(gprs.byte_len)];
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::HOST,
            vk::DependencyFlags::empty(),
            &[],
            &compute_to_host,
            &[],
        );
        device
            .end_command_buffer(command_buffer)
            .map_err(|error| format!("compute command-buffer end: {error:?}"))?;
    }

    let mut resource_ids = Vec::new();
    resource_ids.try_reserve_exact(3)
        .map_err(|_| "compute submission resource-list allocation failed".to_owned())?;
    resource_ids.extend_from_slice(&[
        gprs.resource_id, predicates.resource_id, constant_buffers.resource_id,
    ]);
    let submission = PreparedGpuSubmission {
        serial: SUBMISSION_SERIAL,
        frame_sequence: 1,
        kind: GpuWorkKind::Dispatch,
        command_count: 1,
        resource_ids,
    };
    manager
        .prepare_submission(&submission, &[gprs.resource_id])
        .map_err(|error| format!("prepare/pin Vulkan compute resources: {error:?}"))?;
    let mut prepared_guard = PreparedSubmissionGuard::new(&manager, SUBMISSION_SERIAL);

    let fence_info = vk::FenceCreateInfo::default();
    objects.fence = Some(unsafe {
        device
            .create_fence(&fence_info, None)
            .map_err(|error| format!("compute fence creation: {error:?}"))?
    });
    let fence = objects.fence
        .ok_or_else(|| "compute fence missing after successful creation".to_owned())?;
    let command_buffers = [command_buffer];
    let submit_infos = [vk::SubmitInfo::default().command_buffers(&command_buffers)];
    if let Err(submit_error) = unsafe {
        device.queue_submit(gpu.graphics_queue(), &submit_infos, fence)
    } {
        // A failed queue_submit can include VK_ERROR_DEVICE_LOST, for which
        // the driver may not provide a useful completion state. Cancel only
        // after a successful device-idle proof; otherwise retain every object
        // and backing that a partially accepted submission could still touch.
        match unsafe { device.device_wait_idle() } {
            Ok(()) => {
                let _ = manager.cancel_submission(SUBMISSION_SERIAL);
                prepared_guard.disarm();
            }
            Err(idle_error) => {
                prepared_guard.disarm();
                core::mem::forget(objects);
                return Err(format!(
                    "compute queue submission failed ({submit_error:?}); \
                     device-idle recovery failed ({idle_error:?}); retained GPU resources until device teardown"
                ));
            }
        }
        return Err(format!("compute queue submission failed: {submit_error:?}"));
    }
    // From this point on, queue ownership is real. The guard must not cancel
    // the lease merely because a later host operation returns an error.
    prepared_guard.disarm();

    if let Err(commit_error) = manager.commit_submission(SUBMISSION_SERIAL) {
        match unsafe { device.device_wait_idle() } {
            Ok(()) => {
                // The queue completed even though the manager commit failed;
                // rollback its still-prepared lease only after device-idle proof.
                let _ = manager.cancel_submission(SUBMISSION_SERIAL);
            }
            Err(idle_error) => {
                // Keep descriptor/command objects and backing memory alive until
                // VkDevice teardown; freeing anything here could race the queue.
                core::mem::forget(objects);
                return Err(format!(
                    "GPU accepted dispatch but submission commit failed ({commit_error:?});                      device-idle recovery also failed ({idle_error:?})"
                ));
            }
        }
        return Err(format!("GPU accepted dispatch but Rust submission commit failed: {commit_error:?}"));
    }

    let fence_wait = unsafe {
        device.wait_for_fences(&[fence], true, FENCE_TIMEOUT_NS)
    };
    let completion_watermark = match fence_wait {
        Ok(()) => manager
            .complete_submission(SUBMISSION_SERIAL)
            .map_err(|error| format!("complete fence-backed GPU submission: {error:?}"))?,
        Err(wait_error) => {
            match unsafe { device.device_wait_idle() } {
                Ok(()) => manager
                    .complete_all_after_device_idle()
                    .map_err(|error| format!("complete submissions after device idle: {error:?}"))?,
                Err(idle_error) => {
                    // Device lost or still busy: both native allocations and
                    // command/descriptor objects must survive this stack frame.
                    core::mem::forget(objects);
                    return Err(format!(
                        "compute fence wait failed ({wait_error:?});                          device-idle recovery failed ({idle_error:?})"
                    ));
                }
            }
        }
    };
    if completion_watermark < SUBMISSION_SERIAL {
        return Err("GPU completion watermark did not cover the FADD dispatch".to_owned());
    }

    let readback = manager
        .read_cpu(gprs, 12, core::mem::size_of::<u32>())
        .map_err(|error| format!("GPU GPR readback/invalidate: {error:?}"))?;
    let result_bits = u32::from_le_bytes(
        readback
            .as_slice()
            .try_into()
            .map_err(|_| "GPR readback returned an invalid byte count".to_owned())?,
    );

    // The descriptor pool and command pool reference the buffers, so destroy
    // those objects before releasing the manager's live VkBuffer allocations.
    drop(objects);
    manager
        .release(constant_buffers)
        .map_err(|error| format!("release CBUF backing: {error:?}"))?;
    manager
        .release(predicates)
        .map_err(|error| format!("release predicate backing: {error:?}"))?;
    manager
        .release(gprs)
        .map_err(|error| format!("release GPR backing: {error:?}"))?;

    let stats = manager.stats();
    if stats.allocation_count != 0 || stats.used_bytes != 0 {
        return Err(format!(
            "GPU allocation accounting did not return to zero: {} allocations, {} bytes",
            stats.allocation_count, stats.used_bytes
        ));
    }
    if result_bits != EXPECTED_R3_BITS {
        return Err(format!(
            "SM53 FADD dispatch returned R3=0x{result_bits:08x}, expected 0x{EXPECTED_R3_BITS:08x}"
        ));
    }
    Ok(result_bits)
}
