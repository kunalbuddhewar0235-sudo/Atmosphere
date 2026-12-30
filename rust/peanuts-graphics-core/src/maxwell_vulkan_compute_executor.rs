//! Persistent, fence-retired executor for the bounded SM53 FADD compute slice.
//!
//! Two reusable slots each own guest GPR/predicate/CBUF buffers, a descriptor
//! set, command buffer and fence. Per-slot constant buffers cannot be modified
//! while another in-flight dispatch consumes its own slot. Command buffers are
//! recorded once; the Rust completion watermark,
//! not a single fence signal, determines when a slot can be reused.

use crate::ash_vulkan_device::{VulkanAndroidDevice, VulkanAndroidGpuMemoryManager};
use crate::maxwell_shader_spirv::{emit_sm53_fadd_spirv_batched, SpirvShaderModule};
use crate::maxwell_shader_execution_context::{
    MaxwellShaderExecutionContext, MAXIMUM_MAXWELL_CONSTANT_BUFFER_BYTES,
};
use crate::maxwell_sm53_fadd::{lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions};
use crate::maxwell_vulkan_compute_pipeline::OwnedVulkanComputePipeline;
use crate::parallel_runtime_contracts::{
    GpuAllocationIdentity, GpuWorkKind, PreparedGpuSubmission, ResourceAccess,
};
use ash::{vk, vk::Handle, Device};

const GPU_VA_BASE: u64 = 0x5000_0000;
const GPU_VA_PAGE_SIZE: u32 = 4096;
const GPU_VA_PAGE_COUNT: u64 = 4096; // 16 MiB for both GPR/predicate slots and CBUF.
const GPU_MEMORY_BUDGET_BYTES: u64 = 256 * 1024 * 1024;
const SLOT_COUNT: usize = 2;
const GPR_COUNT: u64 = 256;
const PREDICATE_COUNT: u64 = 7;
const GPR_REGISTER_BYTES: u64 = GPR_COUNT * core::mem::size_of::<u32>() as u64;
const PREDICATE_REGISTER_BYTES: u64 = PREDICATE_COUNT * core::mem::size_of::<u32>() as u64;
const CBUF_DIAGNOSTIC_BYTES: u64 = MAXIMUM_MAXWELL_CONSTANT_BUFFER_BYTES as u64;
const FENCE_TIMEOUT_NS: u64 = 5_000_000_000;
pub const SM53_PERSISTENT_MAX_BATCHES_PER_RUN: u32 = 64;

struct SubmissionSlot {
    gprs: GpuAllocationIdentity,
    predicates: GpuAllocationIdentity,
    constant_buffers: GpuAllocationIdentity,
    descriptor_set: vk::DescriptorSet,
    command_buffer: vk::CommandBuffer,
    fence: vk::Fence,
    serial: Option<u64>,
}

struct PreparedSubmissionGuard<'a, 'device> {
    manager: &'a VulkanAndroidGpuMemoryManager<'device>,
    serial: u64,
    armed: bool,
}

impl<'a, 'device> PreparedSubmissionGuard<'a, 'device> {
    fn new(manager: &'a VulkanAndroidGpuMemoryManager<'device>, serial: u64) -> Self {
        Self { manager, serial, armed: true }
    }

    fn disarm(&mut self) { self.armed = false; }
}

impl Drop for PreparedSubmissionGuard<'_, '_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.manager.cancel_submission(self.serial);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PersistentSm53DispatchSummary {
    pub batches_submitted: u32,
    pub lane_count: u32,
    pub local_size_x: u32,
    pub workgroup_count_x: u32,
    pub peak_in_flight: u32,
    pub first_lane_r3_bits: u32,
    pub last_lane_r3_bits: u32,
}

/// Owns reusable compute resources for the lifetime of a Vulkan device borrow.
/// Field order ensures the pipeline is dropped before manager buffer backings.
pub struct PersistentSm53FaddExecutor<'device> {
    gpu: &'device VulkanAndroidDevice,
    device: &'device Device,
    pipeline: Option<OwnedVulkanComputePipeline<'device>>,
    manager: Option<VulkanAndroidGpuMemoryManager<'device>>,
    descriptor_pool: Option<vk::DescriptorPool>,
    command_pool: Option<vk::CommandPool>,
    slots: Vec<SubmissionSlot>,
    expected_program_digest: Option<[u8; 32]>,
    lane_count: u32,
    local_size_x: u32,
    workgroup_count_x: u32,
    next_serial: u64,
    retain_after_device_loss: bool,
}

impl<'device> PersistentSm53FaddExecutor<'device> {
    pub fn create(
        gpu: &'device VulkanAndroidDevice,
        spirv: &SpirvShaderModule,
        lane_count: u32,
        local_size_x: u32,
    ) -> Result<Self, String> {
        if lane_count == 0
            || lane_count > crate::maxwell_vulkan_compute_batch::SM53_BATCH_LANE_COUNT
            || local_size_x == 0
            || local_size_x > 128
            || !local_size_x.is_power_of_two()
            || lane_count % local_size_x != 0
        {
            return Err("invalid persistent SM53 executor geometry".to_owned());
        }
        let pipeline = OwnedVulkanComputePipeline::create(gpu.device(), spirv)
            .map_err(|error| format!("persistent SM53 compute pipeline: {error:?}"))?;
        if pipeline.descriptor_binding_count() != 3
            || pipeline.local_size_x() != local_size_x
            || pipeline.batch_lane_count() != Some(lane_count)
        {
            return Err("persistent executor pipeline ABI/geometry mismatch".to_owned());
        }
        let manager = gpu
            .create_tegra_gpu_memory_manager(
                GPU_VA_BASE,
                GPU_VA_PAGE_SIZE,
                GPU_VA_PAGE_COUNT,
                GPU_MEMORY_BUDGET_BYTES,
            )
            .map_err(|error| format!("persistent Tegra GPU memory-manager creation: {error:?}"))?;
        let device = gpu.device().as_ref();
        let mut slots = Vec::new();
        slots.try_reserve_exact(SLOT_COUNT)
            .map_err(|_| "persistent slot metadata allocation failed".to_owned())?;
        let mut executor = Self {
            gpu,
            device,
            pipeline: Some(pipeline),
            manager: Some(manager),
            descriptor_pool: None,
            command_pool: None,
            slots,
            expected_program_digest: None,
            lane_count,
            local_size_x,
            workgroup_count_x: lane_count / local_size_x,
            next_serial: 1,
            retain_after_device_loss: false,
        };
        executor.initialize_resources()?;
        Ok(executor)
    }

    /// Compile the supported SM53 FADD/FADD32I subset from a process-owned
    /// Maxwell compute context. Other stages/resources/opcodes fail closed.
    pub fn create_for_shader_context(
        gpu: &'device VulkanAndroidDevice,
        context: &MaxwellShaderExecutionContext,
        local_size_x: u32,
    ) -> Result<Self, String> {
        if context.stage() != crate::maxwell_shader_ir::ShaderStage::Compute
            || !context.resources().is_empty()
        {
            return Err("current SM53 executor accepts compute contexts without external resource bindings".to_owned());
        }
        let semantic_ir = lower_sm53_fadd_compute_program(
            context.program_image(),
            MaxwellSm53FAddOptions::default(),
        ).map_err(|error| format!("live Maxwell FADD lowering: {error:?}"))?;
        let spirv = emit_sm53_fadd_spirv_batched(
            &semantic_ir,
            local_size_x,
            context.invocation_count(),
        ).map_err(|error| format!("live Maxwell FADD SPIR-V emission: {error:?}"))?;
        let mut executor = Self::create(
            gpu,
            &spirv,
            context.invocation_count(),
            local_size_x,
        )?;
        executor.expected_program_digest = Some(context.program_digest());
        Ok(executor)
    }

    fn manager(&self) -> Result<&VulkanAndroidGpuMemoryManager<'device>, String> {
        self.manager.as_ref()
            .ok_or_else(|| "persistent executor manager is unavailable".to_owned())
    }

    fn write_gpr_plane(
        manager: &VulkanAndroidGpuMemoryManager<'device>,
        identity: GpuAllocationIdentity,
        lane_count: u32,
    ) -> Result<(), String> {
        let bytes = u64::from(lane_count)
            .checked_mul(GPR_REGISTER_BYTES)
            .ok_or_else(|| "persistent GPR plane byte length overflow".to_owned())?;
        manager
            .write_cpu_with(identity, 0, bytes, |mapped| {
                let lanes = lane_count as usize;
                let total_words = mapped.len() / core::mem::size_of::<u32>();
                if total_words != GPR_COUNT as usize * lanes {
                    return Err(-1);
                }
                let workers = std::thread::available_parallelism()
                    .map(|count| count.get())
                    .unwrap_or(1)
                    .min(4)
                    .min(total_words.max(1));
                let words_per_chunk = (total_words + workers - 1) / workers;
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    handles.try_reserve_exact(workers).map_err(|_| -3)?;
                    for (chunk_index, chunk) in mapped
                        .chunks_mut(words_per_chunk * core::mem::size_of::<u32>())
                        .enumerate()
                    {
                        let first_word = chunk_index * words_per_chunk;
                        handles.push(scope.spawn(move || {
                            for (local_word, word_bytes) in chunk
                                .chunks_exact_mut(core::mem::size_of::<u32>())
                                .enumerate()
                            {
                                let word_index = first_word + local_word;
                                let register = word_index / lanes;
                                let lane = word_index % lanes;
                                let bits = match register {
                                    1 => (lane as f32 + 1.25_f32).to_bits(),
                                    2 => 2.75_f32.to_bits(),
                                    4..=254 => 0.25_f32.to_bits(),
                                    _ => 0,
                                };
                                word_bytes.copy_from_slice(&bits.to_le_bytes());
                            }
                        }));
                    }
                    for handle in handles {
                        if handle.join().is_err() {
                            return Err(-2);
                        }
                    }
                    Ok(())
                })
            })
            .map_err(|error| format!("persistent direct GPR initialization: {error:?}"))?
            .map_err(|status| format!("persistent GPR initializer failed with status {status}"))?;
        Ok(())
    }

    fn native_buffer(
        manager: &VulkanAndroidGpuMemoryManager<'device>,
        identity: GpuAllocationIdentity,
    ) -> Result<vk::Buffer, String> {
        let (raw, reserved) = manager
            .native_resource_info(identity)
            .map_err(|error| format!("persistent Vulkan buffer lookup: {error:?}"))?
            .ok_or_else(|| "persistent manager returned no native VkBuffer".to_owned())?;
        if raw == 0 || reserved < identity.byte_len {
            return Err("persistent VkBuffer is smaller than its logical allocation".to_owned());
        }
        Ok(vk::Buffer::from_raw(raw))
    }

    fn initialize_resources(&mut self) -> Result<(), String> {
        let manager = self.manager.as_ref()
            .ok_or_else(|| "persistent manager is unavailable during initialization".to_owned())?;
        let gpr_bytes = u64::from(self.lane_count) * GPR_REGISTER_BYTES;
        let predicate_bytes = u64::from(self.lane_count) * PREDICATE_REGISTER_BYTES;

        for _ in 0..SLOT_COUNT {
            let gprs = manager
                .allocate(gpr_bytes, GPU_VA_PAGE_SIZE as u64, ResourceAccess::ReadWrite)
                .map_err(|error| format!("persistent GPR slot allocation: {error:?}"))?;
            let predicates = manager
                .allocate(predicate_bytes, GPU_VA_PAGE_SIZE as u64, ResourceAccess::ReadOnly)
                .map_err(|error| format!("persistent predicate slot allocation: {error:?}"))?;
            let constant_buffers = manager
                .allocate(CBUF_DIAGNOSTIC_BYTES, GPU_VA_PAGE_SIZE as u64, ResourceAccess::ReadOnly)
                .map_err(|error| format!("persistent slot-local CBUF allocation: {error:?}"))?;
            Self::write_gpr_plane(manager, gprs, self.lane_count)?;
            manager
                .write_cpu_with(predicates, 0, predicate_bytes, |mapped| {
                    mapped.fill(0);
                    Ok(())
                })
                .map_err(|error| format!("persistent predicate plane initialization: {error:?}"))?
                .map_err(|status| format!("persistent predicate initializer failed with status {status}"))?;
            manager
                .write_cpu_with(constant_buffers, 0, CBUF_DIAGNOSTIC_BYTES, |mapped| {
                    mapped.fill(0);
                    Ok(())
                })
                .map_err(|error| format!("persistent CBUF initialization: {error:?}"))?
                .map_err(|status| format!("persistent CBUF initializer failed with status {status}"))?;
            self.slots.push(SubmissionSlot {
                gprs,
                predicates,
                constant_buffers,
                descriptor_set: vk::DescriptorSet::null(),
                command_buffer: vk::CommandBuffer::null(),
                fence: vk::Fence::null(),
                serial: None,
            });
        }

        let descriptor_pool_sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count((SLOT_COUNT * 3) as u32)];
        let descriptor_pool_info = vk::DescriptorPoolCreateInfo::default()
            .pool_sizes(&descriptor_pool_sizes)
            .max_sets(SLOT_COUNT as u32);
        self.descriptor_pool = Some(unsafe {
            self.device
                .create_descriptor_pool(&descriptor_pool_info, None)
                .map_err(|error| format!("persistent descriptor-pool creation: {error:?}"))?
        });
        let layout = self.pipeline.as_ref()
            .ok_or_else(|| "persistent pipeline missing during descriptor allocation".to_owned())?
            .descriptor_set_layout();
        let mut layouts = Vec::new();
        layouts.try_reserve_exact(SLOT_COUNT)
            .map_err(|_| "persistent descriptor layout metadata allocation failed".to_owned())?;
        layouts.resize(SLOT_COUNT, layout);
        let set_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.descriptor_pool
                .ok_or_else(|| "persistent descriptor pool missing after successful creation".to_owned())?)
            .set_layouts(&layouts);
        let descriptor_sets = unsafe {
            self.device
                .allocate_descriptor_sets(&set_info)
                .map_err(|error| format!("persistent descriptor-set allocation: {error:?}"))?
        };
        if descriptor_sets.len() != SLOT_COUNT {
            return Err("persistent descriptor allocation returned an unexpected set count".to_owned());
        }

        for index in 0..SLOT_COUNT {
            let descriptor_set = descriptor_sets.get(index).copied()
                .ok_or_else(|| "persistent descriptor set index is missing".to_owned())?;
            let slot = self.slots.get_mut(index)
                .ok_or_else(|| "persistent submission slot index is missing".to_owned())?;
            slot.descriptor_set = descriptor_set;
            let gprs = slot.gprs;
            let predicates = slot.predicates;
            let constant_buffers = slot.constant_buffers;
            let constant_buffer_bytes = slot.constant_buffers.byte_len;
            let gpr_buffer = Self::native_buffer(manager, gprs)?;
            let predicate_buffer = Self::native_buffer(manager, predicates)?;
            let cbuf_buffer = Self::native_buffer(manager, constant_buffers)?;
            let buffers = [
                vk::DescriptorBufferInfo::default().buffer(gpr_buffer).offset(0).range(gpr_bytes),
                vk::DescriptorBufferInfo::default().buffer(predicate_buffer).offset(0).range(predicate_bytes),
                vk::DescriptorBufferInfo::default().buffer(cbuf_buffer).offset(0).range(constant_buffer_bytes),
            ];
            let writes = [
                vk::WriteDescriptorSet::default().dst_set(descriptor_set).dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&buffers[0..1]),
                vk::WriteDescriptorSet::default().dst_set(descriptor_set).dst_binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&buffers[1..2]),
                vk::WriteDescriptorSet::default().dst_set(descriptor_set).dst_binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&buffers[2..3]),
            ];
            unsafe { self.device.update_descriptor_sets(&writes, &[]) };
        }

        let command_pool_info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(self.gpu.graphics_queue_family());
        self.command_pool = Some(unsafe {
            self.device
                .create_command_pool(&command_pool_info, None)
                .map_err(|error| format!("persistent command-pool creation: {error:?}"))?
        });
        let command_allocate_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.command_pool
                .ok_or_else(|| "persistent command pool missing after successful creation".to_owned())?)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(SLOT_COUNT as u32);
        let command_buffers = unsafe {
            self.device
                .allocate_command_buffers(&command_allocate_info)
                .map_err(|error| format!("persistent command-buffer allocation: {error:?}"))?
        };
        if command_buffers.len() != SLOT_COUNT {
            return Err("persistent command allocation returned an unexpected buffer count".to_owned());
        }
        for index in 0..SLOT_COUNT {
            let command_buffer = command_buffers.get(index).copied()
                .ok_or_else(|| "persistent command buffer index is missing".to_owned())?;
            let slot = self.slots.get_mut(index)
                .ok_or_else(|| "persistent submission slot index is missing".to_owned())?;
            slot.command_buffer = command_buffer;
            self.record_slot(index)?;
            let fence_info = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
            self.slots[index].fence = unsafe {
                self.device
                    .create_fence(&fence_info, None)
                    .map_err(|error| format!("persistent fence creation: {error:?}"))?
            };
        }
        Ok(())
    }

    fn record_slot(&mut self, index: usize) -> Result<(), String> {
        let slot = self.slots.get(index)
            .ok_or_else(|| "persistent command slot out of range".to_owned())?;
        let manager = self.manager.as_ref()
            .ok_or_else(|| "persistent manager missing during command recording".to_owned())?;
        let gpr_buffer = Self::native_buffer(manager, slot.gprs)?;
        let predicate_buffer = Self::native_buffer(manager, slot.predicates)?;
        let cbuf_buffer = Self::native_buffer(manager, slot.constant_buffers)?;
        let gpr_bytes = u64::from(self.lane_count) * GPR_REGISTER_BYTES;
        let predicate_bytes = u64::from(self.lane_count) * PREDICATE_REGISTER_BYTES;
        let cbuf_bytes = slot.constant_buffers.byte_len;
        let begin = vk::CommandBufferBeginInfo::default();
        unsafe {
            self.device
                .begin_command_buffer(slot.command_buffer, &begin)
                .map_err(|error| format!("persistent command-buffer begin: {error:?}"))?;
        }
        let input_barriers = [
            vk::BufferMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::HOST_WRITE | vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(gpr_buffer).offset(0).size(gpr_bytes),
            vk::BufferMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::HOST_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(predicate_buffer).offset(0).size(predicate_bytes),
            vk::BufferMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::HOST_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(cbuf_buffer).offset(0).size(cbuf_bytes),
        ];
        unsafe {
            self.device.cmd_pipeline_barrier(
                slot.command_buffer,
                vk::PipelineStageFlags::HOST | vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &input_barriers,
                &[],
            );
            let pipeline = self.pipeline.as_ref()
                .ok_or_else(|| "persistent pipeline missing during command recording".to_owned())?;
            self.device.cmd_bind_pipeline(
                slot.command_buffer,
                vk::PipelineBindPoint::COMPUTE,
                pipeline.pipeline(),
            );
            self.device.cmd_bind_descriptor_sets(
                slot.command_buffer,
                vk::PipelineBindPoint::COMPUTE,
                pipeline.pipeline_layout(),
                0,
                &[slot.descriptor_set],
                &[],
            );
            self.device.cmd_dispatch(slot.command_buffer, self.workgroup_count_x, 1, 1);
            let output_barrier = [vk::BufferMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(gpr_buffer).offset(0).size(gpr_bytes)];
            self.device.cmd_pipeline_barrier(
                slot.command_buffer,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[],
                &output_barrier,
                &[],
            );
            self.device
                .end_command_buffer(slot.command_buffer)
                .map_err(|error| format!("persistent command-buffer end: {error:?}"))?;
        }
        Ok(())
    }

    fn collect_ready(&mut self) -> Result<(), String> {
        // Fence signals may arrive out of order. The manager's contiguous
        // completion watermark is authoritative and must be re-read before
        // processing each slot; otherwise a watermark jump could make an
        // already-retired later serial get completed a second time.
        for index in 0..self.slots.len() {
            let (serial, fence) = {
                let slot = &self.slots[index];
                (slot.serial, slot.fence)
            };
            let Some(serial) = serial else { continue };
            let watermark = self.manager()?.stats().completed_submission_serial;
            if serial <= watermark {
                self.slots[index].serial = None;
                continue;
            }
            match unsafe { self.device.get_fence_status(fence) } {
                Ok(true) => {
                    // A nonblocking host fence wait establishes the host-side
                    // memory dependency before mapped readback is allowed.
                    unsafe { self.device.wait_for_fences(&[fence], true, 0) }
                        .map_err(|error| format!("host wait for persistent GPU fence {serial}: {error:?}"))?;
                    self.manager()?
                        .complete_submission(serial)
                        .map_err(|error| format!("complete persistent GPU fence {serial}: {error:?}"))?;
                }
                Ok(false) => {}
                Err(error) => return Err(format!("query persistent GPU fence {serial}: {error:?}")),
            }
        }
        let watermark = self.manager()?.stats().completed_submission_serial;
        for slot in &mut self.slots {
            if slot.serial.map_or(false, |serial| serial <= watermark) {
                slot.serial = None;
            }
        }
        Ok(())
    }

    fn wait_for_oldest(&mut self) -> Result<(), String> {
        let (index, serial, fence) = self.slots.iter()
            .enumerate()
            .filter_map(|(index, slot)| slot.serial.map(|serial| (index, serial, slot.fence)))
            .min_by_key(|(_, serial, _)| *serial)
            .ok_or_else(|| "persistent executor has no outstanding slot to wait for".to_owned())?;
        match unsafe { self.device.wait_for_fences(&[fence], true, FENCE_TIMEOUT_NS) } {
            Ok(()) => {
                self.manager()?
                    .complete_submission(serial)
                    .map_err(|error| format!("complete persistent GPU fence {serial}: {error:?}"))?;
                self.collect_ready()
            }
            Err(wait_error) => match unsafe { self.device.device_wait_idle() } {
                Ok(()) => {
                    self.manager()?
                        .complete_all_after_device_idle()
                        .map_err(|error| format!("complete persistent submissions after idle: {error:?}"))?;
                    for slot in &mut self.slots { slot.serial = None; }
                    Ok(())
                }
                Err(idle_error) => {
                    self.retain_after_device_loss = true;
                    Err(format!(
                        "persistent fence wait failed at slot {index}/serial {serial} ({wait_error:?});                          device-idle recovery failed ({idle_error:?})"
                    ))
                }
            }
        }
    }

    fn restore_signaled_fence(&mut self, slot_index: usize) -> Result<(), String> {
        let slot = self.slots.get_mut(slot_index)
            .ok_or_else(|| "persistent fence slot out of range".to_owned())?;
        let old_fence = core::mem::replace(&mut slot.fence, vk::Fence::null());
        if old_fence != vk::Fence::null() {
            // Caller has already proved the queue/device idle. Queue submission
            // failed after reset, so this fence may remain unsignaled forever.
            unsafe { self.device.destroy_fence(old_fence, None) };
        }
        let fence_info = vk::FenceCreateInfo::default()
            .flags(vk::FenceCreateFlags::SIGNALED);
        slot.fence = unsafe {
            self.device.create_fence(&fence_info, None)
                .map_err(|error| format!("recreate signaled persistent fence: {error:?}"))?
        };
        Ok(())
    }

    fn submit_one(&mut self) -> Result<u64, String> {
        if self.retain_after_device_loss || self.next_serial == 0 {
            return Err("persistent executor is in a terminal state".to_owned());
        }
        self.collect_ready()?;
        if !self.slots.iter().any(|slot| slot.serial.is_none()) {
            self.wait_for_oldest()?;
        }
        let slot_index = self.slots.iter().position(|slot| slot.serial.is_none())
            .ok_or_else(|| "no completed persistent executor slot became reusable".to_owned())?;
        self.submit_one_in_slot(slot_index)
    }

    /// Submit into the exact slot whose host state was just uploaded. Do not
    /// re-run slot selection here: another fence may signal between upload and
    /// queue submit, but that must never redirect the command to another slot.
    fn submit_one_in_slot(&mut self, slot_index: usize) -> Result<u64, String> {
        if self.retain_after_device_loss || self.next_serial == 0 {
            return Err("persistent executor is in a terminal state".to_owned());
        }
        let selected = self.slots.get(slot_index)
            .ok_or_else(|| "persistent submission slot is out of range".to_owned())?;
        if selected.serial.is_some() {
            return Err("persistent submission slot is still in flight".to_owned());
        }
        let serial = self.next_serial;
        let (gprs, predicates, command_buffer, fence) = {
            let slot = &self.slots[slot_index];
            (slot.gprs, slot.predicates, slot.command_buffer, slot.fence)
        };
        let constant_buffers = self.slots[slot_index].constant_buffers;
        let mut resource_ids = Vec::new();
        resource_ids.try_reserve_exact(3)
            .map_err(|_| "persistent submission resource-list allocation failed".to_owned())?;
        resource_ids.extend_from_slice(&[
            gprs.resource_id, predicates.resource_id, constant_buffers.resource_id,
        ]);
        let submission = PreparedGpuSubmission {
            serial,
            frame_sequence: serial,
            kind: GpuWorkKind::Dispatch,
            command_count: 1,
            resource_ids,
        };
        let manager = self.manager.as_ref()
            .ok_or_else(|| "persistent manager is unavailable during submit".to_owned())?;
        manager.prepare_submission(&submission, &[gprs.resource_id])
            .map_err(|error| format!("prepare persistent compute submission {serial}: {error:?}"))?;
        let mut guard = PreparedSubmissionGuard::new(manager, serial);
        if let Err(error) = unsafe { self.device.reset_fences(&[fence]) } {
            let cancel = manager.cancel_submission(serial);
            guard.disarm();
            cancel.map_err(|cancel_error| format!("reset persistent fence failed ({error:?}); cancel failed ({cancel_error:?})"))?;
            drop(guard);
            match unsafe { self.device.device_wait_idle() } {
                Ok(()) => self.restore_signaled_fence(slot_index)?,
                Err(idle_error) => {
                    self.retain_after_device_loss = true;
                    return Err(format!(
                        "reset persistent fence failed ({error:?}); device-idle recovery failed ({idle_error:?})"
                    ));
                }
            }
            return Err(format!("reset persistent fence for serial {serial}: {error:?}"));
        }
        let command_buffers = [command_buffer];
        let submit_infos = [vk::SubmitInfo::default().command_buffers(&command_buffers)];
        if let Err(submit_error) = unsafe {
            self.device.queue_submit(self.gpu.graphics_queue(), &submit_infos, fence)
        } {
            match unsafe { self.device.device_wait_idle() } {
                Ok(()) => {
                    manager.cancel_submission(serial)
                        .map_err(|error| format!("cancel persistent submission after idle: {error:?}"))?;
                    guard.disarm();
                    drop(guard);
                    self.restore_signaled_fence(slot_index)?;
                    return Err(format!("persistent compute queue submission failed: {submit_error:?}"));
                }
                Err(idle_error) => {
                    guard.disarm();
                    drop(guard);
                    self.retain_after_device_loss = true;
                    return Err(format!(
                        "persistent queue submission failed ({submit_error:?});                          device-idle recovery failed ({idle_error:?}); retained backing and pipeline"
                    ));
                }
            }
        }
        guard.disarm();
        if let Err(commit_error) = manager.commit_submission(serial) {
            match unsafe { self.device.device_wait_idle() } {
                Ok(()) => {
                    manager.cancel_submission(serial)
                        .map_err(|error| format!("rollback persistent prepared submission after idle: {error:?}"))?;
                    return Err(format!("persistent queue accepted submission but commit failed: {commit_error:?}"));
                }
                Err(idle_error) => {
                    self.retain_after_device_loss = true;
                    return Err(format!(
                        "persistent queue accepted submission but commit failed ({commit_error:?});                          device-idle recovery failed ({idle_error:?}); retained resources"
                    ));
                }
            }
        }
        self.slots[slot_index].serial = Some(serial);
        self.next_serial = serial.checked_add(1).unwrap_or(0);
        Ok(serial)
    }

    fn readback_and_validate(&self) -> Result<(u32, u32), String> {
        let mut first = None;
        let mut last = None;
        let plane_start = usize::try_from(
            3_u64.checked_mul(u64::from(self.lane_count))
                .and_then(|words| words.checked_mul(4))
                .ok_or_else(|| "persistent R3 plane offset overflow".to_owned())?
        ).map_err(|_| "persistent R3 plane offset exceeds host address space".to_owned())?;
        for slot in &self.slots {
            let bytes = self.manager()?
                .read_cpu(
                    slot.gprs,
                    0,
                    usize::try_from(u64::from(self.lane_count) * GPR_REGISTER_BYTES)
                        .map_err(|_| "persistent GPR readback exceeds host address space".to_owned())?,
                )
                .map_err(|error| format!("persistent GPR readback/invalidate: {error:?}"))?;
            for lane in 0..self.lane_count {
                let offset = plane_start + lane as usize * core::mem::size_of::<u32>();
                let bits = u32::from_le_bytes(
                    bytes.get(offset..offset + 4)
                        .ok_or_else(|| "persistent R3 readback range is incomplete".to_owned())?
                        .try_into()
                        .map_err(|_| "persistent R3 readback width is invalid".to_owned())?,
                );
                let expected = (lane as f32 + 67.5_f32).to_bits();
                if bits != expected {
                    return Err(format!(
                        "persistent FADD slot verification failed at lane {lane}: got 0x{bits:08x}, expected 0x{expected:08x}"
                    ));
                }
                if lane == 0 { first = Some(bits); }
                if lane + 1 == self.lane_count { last = Some(bits); }
            }
        }
        Ok((
            first.ok_or_else(|| "persistent R3 readback had no first lane".to_owned())?,
            last.ok_or_else(|| "persistent R3 readback had no last lane".to_owned())?,
        ))
    }

    /// Upload a generation-validated Maxwell compute snapshot to a reusable
    /// slot, dispatch it through the normal submission lease/fence path, and
    /// read back the resulting SoA GPR plane. This is deliberately limited to
    /// the verified FADD/FADD32I lowering subset and has no external resources.
    pub fn dispatch_shader_context(
        &mut self,
        context: &MaxwellShaderExecutionContext,
    ) -> Result<Vec<u32>, String> {
        if self.expected_program_digest != Some(context.program_digest())
            || context.stage() != crate::maxwell_shader_ir::ShaderStage::Compute
            || context.invocation_count() != self.lane_count
            || !context.resources().is_empty()
        {
            return Err("live Maxwell context does not match this bounded compute pipeline ABI".to_owned());
        }
        let expected_gpr_words = usize::try_from(
            u64::from(self.lane_count) * GPR_COUNT
        ).map_err(|_| "live GPR plane exceeds host address space".to_owned())?;
        let expected_predicate_words = usize::try_from(
            u64::from(self.lane_count) * PREDICATE_COUNT
        ).map_err(|_| "live predicate plane exceeds host address space".to_owned())?;
        if context.gpr_soa().len() != expected_gpr_words
            || context.predicate_soa().len() != expected_predicate_words
            || context.constant_buffer().len() > CBUF_DIAGNOSTIC_BYTES as usize
        {
            return Err("live Maxwell register/constant-buffer extent mismatch".to_owned());
        }

        self.collect_ready()?;
        if !self.slots.iter().any(|slot| slot.serial.is_none()) {
            self.wait_for_oldest()?;
        }
        let slot_index = self.slots.iter().position(|slot| slot.serial.is_none())
            .ok_or_else(|| "no completed slot available for live Maxwell state".to_owned())?;
        let gprs = self.slots[slot_index].gprs;
        let predicates = self.slots[slot_index].predicates;
        let constant_buffers = self.slots[slot_index].constant_buffers;

        {
            let manager = self.manager()?;
            manager.write_cpu_with(gprs, 0, gprs.byte_len, |mapped| {
                if mapped.len() != context.gpr_soa().len() * 4 { return Err(-1); }
                for (destination, word) in mapped.chunks_exact_mut(4).zip(context.gpr_soa()) {
                    destination.copy_from_slice(&word.to_le_bytes());
                }
                Ok(())
            }).map_err(|error| format!("live GPR upload: {error:?}"))?
              .map_err(|status| format!("live GPR upload rejected: {status}"))?;

            manager.write_cpu_with(predicates, 0, predicates.byte_len, |mapped| {
                if mapped.len() != context.predicate_soa().len() * 4 { return Err(-1); }
                for (destination, word) in mapped.chunks_exact_mut(4).zip(context.predicate_soa()) {
                    destination.copy_from_slice(&word.to_le_bytes());
                }
                Ok(())
            }).map_err(|error| format!("live predicate upload: {error:?}"))?
              .map_err(|status| format!("live predicate upload rejected: {status}"))?;

            manager.write_cpu_with(constant_buffers, 0, constant_buffers.byte_len, |mapped| {
                if context.constant_buffer().len() > mapped.len() { return Err(-1); }
                mapped.fill(0);
                mapped[..context.constant_buffer().len()].copy_from_slice(context.constant_buffer());
                Ok(())
            }).map_err(|error| format!("live CBUF upload: {error:?}"))?
              .map_err(|status| format!("live CBUF upload rejected: {status}"))?;
        }

        let serial = self.submit_one_in_slot(slot_index)?;
        let submitted_slot = self.slots.iter()
            .position(|slot| slot.serial == Some(serial))
            .ok_or_else(|| "submitted Maxwell slot lost its completion serial".to_owned())?;
        let output_identity = self.slots[submitted_slot].gprs;
        self.finish()?;
        let bytes = self.manager()?.read_cpu(
            output_identity,
            0,
            usize::try_from(output_identity.byte_len)
                .map_err(|_| "live GPR readback exceeds host address space".to_owned())?,
        ).map_err(|error| format!("live GPR readback/invalidate: {error:?}"))?;
        if bytes.len() % 4 != 0 {
            return Err("live GPR readback is not word aligned".to_owned());
        }
        let mut words = Vec::new();
        words.try_reserve_exact(bytes.len() / 4)
            .map_err(|_| "live GPR readback allocation failed".to_owned())?;
        for chunk in bytes.chunks_exact(4) {
            words.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        Ok(words)
    }

    /// Reuse the same pipeline, descriptor sets, command buffers, fences and
    /// mapped guest state across repeated submits. Back-pressure only when both
    /// slots remain in flight.
    pub fn run_batches(&mut self, batch_count: u32) -> Result<PersistentSm53DispatchSummary, String> {
        if batch_count == 0 || batch_count > SM53_PERSISTENT_MAX_BATCHES_PER_RUN {
            return Err("persistent batch count is outside the bounded executor range".to_owned());
        }
        let mut peak_in_flight = 0_u32;
        for _ in 0..batch_count {
            self.submit_one()?;
            let active = self.slots.iter().filter(|slot| slot.serial.is_some()).count() as u32;
            peak_in_flight = peak_in_flight.max(active);
        }
        self.finish()?;
        let (first_lane_r3_bits, last_lane_r3_bits) = self.readback_and_validate()?;
        Ok(PersistentSm53DispatchSummary {
            batches_submitted: batch_count,
            lane_count: self.lane_count,
            local_size_x: self.local_size_x,
            workgroup_count_x: self.workgroup_count_x,
            peak_in_flight,
            first_lane_r3_bits,
            last_lane_r3_bits,
        })
    }

    /// Wait only for the outstanding fence chain, not for the whole device.
    pub fn finish(&mut self) -> Result<(), String> {
        while self.slots.iter().any(|slot| slot.serial.is_some()) {
            self.collect_ready()?;
            if self.slots.iter().any(|slot| slot.serial.is_some()) {
                self.wait_for_oldest()?;
            }
        }
        Ok(())
    }
}

impl Drop for PersistentSm53FaddExecutor<'_> {
    fn drop(&mut self) {
        if unsafe { self.device.device_wait_idle() }.is_err() {
            self.retain_after_device_loss = true;
        }
        if self.retain_after_device_loss {
            if let Some(pipeline) = self.pipeline.take() { core::mem::forget(pipeline); }
            if let Some(manager) = self.manager.take() { core::mem::forget(manager); }
            self.descriptor_pool.take();
            self.command_pool.take();
            return;
        }
        let completion_failed = self.manager.as_ref()
            .map_or(false, |manager| manager.complete_all_after_device_idle().is_err());
        if completion_failed {
            if let Some(pipeline) = self.pipeline.take() { core::mem::forget(pipeline); }
            if let Some(manager) = self.manager.take() { core::mem::forget(manager); }
            self.descriptor_pool.take();
            self.command_pool.take();
            return;
        }
        unsafe {
            for slot in &self.slots {
                if slot.fence != vk::Fence::null() {
                    self.device.destroy_fence(slot.fence, None);
                }
            }
            if let Some(pool) = self.command_pool.take() {
                self.device.destroy_command_pool(pool, None);
            }
            if let Some(pool) = self.descriptor_pool.take() {
                self.device.destroy_descriptor_pool(pool, None);
            }
        }
    }
}
