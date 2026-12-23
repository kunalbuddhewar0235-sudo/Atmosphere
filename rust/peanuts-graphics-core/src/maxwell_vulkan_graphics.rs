//! First bounded Rust guest-graphics execution bridge.
//!
//! This module uploads draw-time guest vertex/index snapshots into Rust-owned
//! Vulkan buffers, tracks them with the process-safe Tegra GPU memory manager,
//! and records real Vulkan draw commands into an active render pass. Pipeline
//! creation/shader translation remains an explicit caller-supplied dependency;
//! no guest draw is recorded unless its supplied pipeline and vertex ABI match.

use ash::{vk, vk::Handle, Device};
use std::sync::Arc;

use crate::ash_vulkan_memory::{AshVulkanBufferMemoryBackend, AshVulkanMemoryError};
use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use crate::maxwell_vulkan_draw_description::{
    GuestGpuMemoryReader, MaxwellVulkanDrawDescription,
    MaxwellVulkanIndexBinding, MaxwellVulkanVertexAttribute,
    MaxwellVulkanVertexBinding,
};
use crate::maxwell_vertex_format::{BackendTopology, BackendVertexFormat};
use crate::ash_vulkan_device::VulkanFrameResources;
use crate::parallel_runtime_contracts::{
    GpuAllocationIdentity, GpuWorkKind, ResourceAccess,
};
use crate::tegra_gpu_memory::{GpuMemoryError, TegraGpuMemoryManager};

pub const MAX_GPU_DRAW_BUFFER_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_GPU_DRAW_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_GPU_DRAW_RESOURCES: usize = 17;

#[derive(Debug)]
pub enum GuestVulkanDrawUploadError<E> {
    EmptyRange,
    ResourceLimit,
    BufferTooLarge,
    TotalBytesExceeded,
    UnsupportedTopology,
    UnsupportedVertexFormat(u8),
    UnsupportedIndexElementSize(u8),
    InvalidGuestBufferIdentity,
    GuestMemory(E),
    GuestMemoryRevisionChanged,
    GuestMemoryReadFailed(i32),
    AllocationFailure,
    MissingNativeBuffer,
    VulkanMemory(GpuMemoryError<AshVulkanMemoryError>),
    InvalidSubmissionSerial,
    SubmissionPreparationFailed(GpuMemoryError<AshVulkanMemoryError>),
    Vulkan(vk::Result),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UploadedVertexBinding {
    pub buffer_id: u8,
    pub stride_bytes: u32,
    pub buffer: vk::Buffer,
    pub allocation: GpuAllocationIdentity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UploadedVertexAttribute {
    pub attribute_index: u8,
    pub buffer_id: u8,
    pub format: vk::Format,
    pub offset_bytes: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UploadedIndexBinding {
    pub buffer: vk::Buffer,
    pub allocation: GpuAllocationIdentity,
    pub index_type: vk::IndexType,
    pub element_bytes: u8,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UploadedMaxwellDraw {
    pub compatibility_key: u64,
    pub topology: vk::PrimitiveTopology,
    pub first_vertex_or_index: u32,
    pub element_count: u32,
    pub indexed: bool,
    pub vertex_bindings: Vec<UploadedVertexBinding>,
    pub vertex_attributes: Vec<UploadedVertexAttribute>,
    pub index: Option<UploadedIndexBinding>,
}

/// Owns all uploaded buffers for one draw submission. Once the queue accepts
/// the command buffer, this object is held by AndroidFrameSync and only dropped
/// after its real Vulkan fence signals.
pub struct GuestDrawFrameResources {
    manager: Arc<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>>,
    serial: u64,
    allocations: Vec<GpuAllocationIdentity>,
    prepared: bool,
    queue_accepted: bool,
    committed: bool,
    cleanup_handled: bool,
}

impl GuestDrawFrameResources {
    pub fn submission_serial(&self) -> u64 {
        self.serial
    }

    pub fn allocation_count(&self) -> usize {
        self.allocations.len()
    }

    /// Exposes read-only allocation identities for diagnostics and resource
    /// binding. The returned identities do not transfer ownership.
    pub fn allocations(&self) -> &[GpuAllocationIdentity] {
        &self.allocations
    }
}

impl crate::ash_vulkan_device::VulkanFrameResources for GuestDrawFrameResources {
    fn on_queue_submit_accepted(&mut self) -> Result<(), vk::Result> {
        if !self.prepared || self.queue_accepted || self.committed {
            return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
        }
        // Set this before commit: a failed bookkeeping commit after successful
        // vkQueueSubmit must never make Drop cancel/free buffers still in use.
        self.queue_accepted = true;
        self.manager
            .commit_submission(self.serial)
            .map_err(|_| vk::Result::ERROR_DEVICE_LOST)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for GuestDrawFrameResources {
    fn drop(&mut self) {
        if self.cleanup_handled {
            return;
        }
        if self.queue_accepted {
            // This object is retained until a successful frame-fence wait (or
            // device-idle teardown), so completion is now a genuine GPU fact.
            // On any accounting error, preserve the backing rather than risk a
            // use-after-free on the graphics queue.
            if !self.committed || self.manager.complete_submission(self.serial).is_err() {
                return;
            }
        } else if self.prepared {
            // Queue submission never accepted this prepared work.
            if self.manager.cancel_submission(self.serial).is_err() {
                return;
            }
        }

        for identity in &self.allocations {
            // A failed release remains owned by the memory manager. Do not
            // attempt an unsafe second release with a stale generation.
            let _ = self.manager.release(*identity);
        }
    }
}

/// A group of per-draw leases belonging to one recorded frame. All submissions
/// are committed after the single queue submit, then retired after the same
/// frame fence. The callback attempts every commit even when one fails so no
/// accepted resource set is accidentally treated as unsubmitted.
pub struct GuestDrawFrameResourceBatch {
    resources: Vec<GuestDrawFrameResources>,
}

impl GuestDrawFrameResourceBatch {
    pub fn empty() -> Self {
        Self { resources: Vec::new() }
    }

    pub fn draw_count(&self) -> usize {
        self.resources.len()
    }
}

impl crate::ash_vulkan_device::VulkanFrameResources for GuestDrawFrameResourceBatch {
    fn on_queue_submit_accepted(&mut self) -> Result<(), vk::Result> {
        let mut first_error = None;
        for resources in &mut self.resources {
            if let Err(error) = resources.on_queue_submit_accepted() {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Drop for GuestDrawFrameResourceBatch {
    fn drop(&mut self) {
        if self.resources.is_empty() {
            return;
        }

        let all_accepted = self.resources.iter().all(|resource| resource.queue_accepted);
        let none_accepted = self.resources.iter().all(|resource| !resource.queue_accepted);
        if all_accepted {
            if self.resources.iter().any(|resource| !resource.committed) {
                // Queue work was accepted but one or more manager commits
                // failed. Preserve every backing; freeing any of them would
                // risk a GPU use-after-free or a broken completion watermark.
                for resource in &mut self.resources {
                    resource.cleanup_handled = true;
                }
                return;
            }

            // Complete all frame submissions before releasing any of their
            // allocations. This advances the manager's contiguous watermark
            // across the whole batch before the first unmap/release.
            let mut completed = true;
            for resource in &self.resources {
                match resource.manager.complete_submission(resource.serial) {
                    Ok(watermark) if watermark >= resource.serial => {}
                    _ => {
                        completed = false;
                        break;
                    }
                }
            }
            if !completed {
                for resource in &mut self.resources {
                    resource.cleanup_handled = true;
                }
                return;
            }
            for resource in &self.resources {
                for allocation in &resource.allocations {
                    let _ = resource.manager.release(*allocation);
                }
            }
            for resource in &mut self.resources {
                resource.cleanup_handled = true;
            }
        } else if none_accepted {
            let mut cancelled = true;
            for resource in &self.resources {
                if resource.manager.cancel_submission(resource.serial).is_err() {
                    cancelled = false;
                    break;
                }
            }
            if !cancelled {
                for resource in &mut self.resources {
                    resource.cleanup_handled = true;
                }
                return;
            }
            for resource in &self.resources {
                for allocation in &resource.allocations {
                    let _ = resource.manager.release(*allocation);
                }
            }
            for resource in &mut self.resources {
                resource.cleanup_handled = true;
            }
        } else {
            // A partially accepted batch is an invariant failure. Retain all
            // resources rather than guessing which command buffers can use them.
            for resource in &mut self.resources {
                resource.cleanup_handled = true;
            }
        }
    }
}

/// Provides a graphics pipeline compatible with a validated draw snapshot.
/// A production implementation should use the captured guest shader identity,
/// render state, vertex ABI and render-pass compatibility in its cache key.
pub trait GuestVulkanGraphicsPipelineProvider {
    fn resolve_pipeline(
        &mut self,
        device: &Device,
        render_pass: vk::RenderPass,
        guest_draw: &MaxwellVulkanDrawDescription,
        uploaded_draw: &UploadedMaxwellDraw,
    ) -> Result<vk::Pipeline, vk::Result>;

    /// Bind descriptor sets, push constants and any other pipeline-layout
    /// resources required by this draw. A diagnostic pipeline with no
    /// descriptors must explicitly return Ok(()) here.
    fn bind_resources(
        &mut self,
        device: &Device,
        command_buffer: vk::CommandBuffer,
        pipeline: vk::Pipeline,
        guest_draw: &MaxwellVulkanDrawDescription,
        uploaded_draw: &UploadedMaxwellDraw,
    ) -> Result<(), vk::Result>;
}

fn topology_to_vk(topology: BackendTopology) -> Option<vk::PrimitiveTopology> {
    Some(match topology {
        BackendTopology::PointList => vk::PrimitiveTopology::POINT_LIST,
        BackendTopology::LineList => vk::PrimitiveTopology::LINE_LIST,
        BackendTopology::LineStrip => vk::PrimitiveTopology::LINE_STRIP,
        BackendTopology::TriangleList => vk::PrimitiveTopology::TRIANGLE_LIST,
        BackendTopology::TriangleStrip => vk::PrimitiveTopology::TRIANGLE_STRIP,
        BackendTopology::TriangleFan => vk::PrimitiveTopology::TRIANGLE_FAN,
        BackendTopology::Unsupported => return None,
    })
}

pub fn vertex_format_to_vk(format: BackendVertexFormat) -> Option<vk::Format> {
    use BackendVertexFormat as F;
    Some(match format {
        F::R32G32B32A32_SFLOAT => vk::Format::R32G32B32A32_SFLOAT,
        F::R32G32B32A32_SINT => vk::Format::R32G32B32A32_SINT,
        F::R32G32B32A32_UINT => vk::Format::R32G32B32A32_UINT,
        F::R32G32B32_SFLOAT => vk::Format::R32G32B32_SFLOAT,
        F::R32G32B32_SINT => vk::Format::R32G32B32_SINT,
        F::R32G32B32_UINT => vk::Format::R32G32B32_UINT,
        F::R16G16B16A16_SFLOAT => vk::Format::R16G16B16A16_SFLOAT,
        F::R16G16B16A16_SNORM => vk::Format::R16G16B16A16_SNORM,
        F::R16G16B16A16_UNORM => vk::Format::R16G16B16A16_UNORM,
        F::R16G16B16A16_SINT => vk::Format::R16G16B16A16_SINT,
        F::R16G16B16A16_UINT => vk::Format::R16G16B16A16_UINT,
        F::R32G32_SFLOAT => vk::Format::R32G32_SFLOAT,
        F::R32G32_SINT => vk::Format::R32G32_SINT,
        F::R32G32_UINT => vk::Format::R32G32_UINT,
        F::R16G16B16_SFLOAT => vk::Format::R16G16B16_SFLOAT,
        F::R16G16B16_SNORM => vk::Format::R16G16B16_SNORM,
        F::R16G16B16_UNORM => vk::Format::R16G16B16_UNORM,
        F::R16G16B16_SINT => vk::Format::R16G16B16_SINT,
        F::R16G16B16_UINT => vk::Format::R16G16B16_UINT,
        F::R16G16B16A16_USCALED => vk::Format::R16G16B16A16_USCALED,
        F::R16G16B16A16_SSCALED => vk::Format::R16G16B16A16_SSCALED,
        F::R8G8B8A8_UNORM => vk::Format::R8G8B8A8_UNORM,
        F::R8G8B8A8_SNORM => vk::Format::R8G8B8A8_SNORM,
        F::R8G8B8A8_UINT => vk::Format::R8G8B8A8_UINT,
        F::R8G8B8A8_SINT => vk::Format::R8G8B8A8_SINT,
        F::R16G16_SFLOAT => vk::Format::R16G16_SFLOAT,
        F::R16G16_SNORM => vk::Format::R16G16_SNORM,
        F::R16G16_UNORM => vk::Format::R16G16_UNORM,
        F::R16G16_SINT => vk::Format::R16G16_SINT,
        F::R16G16_UINT => vk::Format::R16G16_UINT,
        F::R32_SFLOAT => vk::Format::R32_SFLOAT,
        F::R32_SINT => vk::Format::R32_SINT,
        F::R32_UINT => vk::Format::R32_UINT,
        F::R8G8B8_UNORM => vk::Format::R8G8B8_UNORM,
        F::R8G8B8_SNORM => vk::Format::R8G8B8_SNORM,
        F::R8G8B8_UINT => vk::Format::R8G8B8_UINT,
        F::R8G8B8_SINT => vk::Format::R8G8B8_SINT,
        F::R8G8_UNORM => vk::Format::R8G8_UNORM,
        F::R8G8_SNORM => vk::Format::R8G8_SNORM,
        F::R8G8_UINT => vk::Format::R8G8_UINT,
        F::R8G8_SINT => vk::Format::R8G8_SINT,
        F::R16_SFLOAT => vk::Format::R16_SFLOAT,
        F::R16_SNORM => vk::Format::R16_SNORM,
        F::R16_UNORM => vk::Format::R16_UNORM,
        F::R16_SINT => vk::Format::R16_SINT,
        F::R16_UINT => vk::Format::R16_UINT,
        F::R8_UNORM => vk::Format::R8_UNORM,
        F::R8_SNORM => vk::Format::R8_SNORM,
        F::R8_UINT => vk::Format::R8_UINT,
        F::R8_SINT => vk::Format::R8_SINT,
        F::Unsupported => return None,
    })
}

fn upload_guest_range<R: GuestGpuMemoryReader>(
    manager: &Arc<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>>,
    reader: &R,
    gpu_address: u64,
    byte_len: u64,
    expected_identity: GuestGpuBufferIdentity,
    expected_revision: u64,
    allocations: &mut Vec<GpuAllocationIdentity>,
    total_uploaded: &mut u64,
) -> Result<(vk::Buffer, GpuAllocationIdentity), GuestVulkanDrawUploadError<R::Error>> {
    if byte_len == 0 {
        return Err(GuestVulkanDrawUploadError::EmptyRange);
    }
    if byte_len > MAX_GPU_DRAW_BUFFER_BYTES {
        return Err(GuestVulkanDrawUploadError::BufferTooLarge);
    }
    let next_total = total_uploaded
        .checked_add(byte_len)
        .ok_or(GuestVulkanDrawUploadError::TotalBytesExceeded)?;
    if next_total > MAX_GPU_DRAW_TOTAL_BYTES {
        return Err(GuestVulkanDrawUploadError::TotalBytesExceeded);
    }
    let host_len = usize::try_from(byte_len)
        .map_err(|_| GuestVulkanDrawUploadError::BufferTooLarge)?;

    let (before_identity, before_revision) = reader
        .identity_and_revision(gpu_address, host_len)
        .map_err(GuestVulkanDrawUploadError::GuestMemory)?;
    if before_identity != expected_identity || before_revision != expected_revision {
        return Err(GuestVulkanDrawUploadError::GuestMemoryRevisionChanged);
    }

    let allocation = manager
        .allocate(byte_len, 16, ResourceAccess::ReadOnly)
        .map_err(GuestVulkanDrawUploadError::VulkanMemory)?;
    allocations.push(allocation);
    *total_uploaded = next_total;

    let mut copy_result: Option<Result<u64, R::Error>> = None;
    let write_result = manager
        .write_cpu_with(allocation, 0, byte_len, |destination| {
            match reader.read_with_identity_and_revision(
                gpu_address,
                expected_identity,
                destination,
            ) {
                Ok(revision) => {
                    copy_result = Some(Ok(revision));
                    Ok(())
                }
                Err(error) => {
                    copy_result = Some(Err(error));
                    Err(-1)
                }
            }
        })
        .map_err(GuestVulkanDrawUploadError::VulkanMemory)?;

    match write_result {
        Ok(()) => {}
        Err(code) => match copy_result.take() {
            Some(Err(error)) => return Err(GuestVulkanDrawUploadError::GuestMemory(error)),
            _ => return Err(GuestVulkanDrawUploadError::GuestMemoryReadFailed(code)),
        },
    }
    let copied_revision = match copy_result {
        Some(Ok(revision)) => revision,
        Some(Err(error)) => return Err(GuestVulkanDrawUploadError::GuestMemory(error)),
        None => return Err(GuestVulkanDrawUploadError::GuestMemoryReadFailed(-1)),
    };
    if copied_revision != expected_revision {
        return Err(GuestVulkanDrawUploadError::GuestMemoryRevisionChanged);
    }

    // Revalidate after the copy; the copied GPU snapshot is accepted only when
    // the exact source mapping generation and content revision still match.
    let (after_identity, after_revision) = reader
        .identity_and_revision(gpu_address, host_len)
        .map_err(GuestVulkanDrawUploadError::GuestMemory)?;
    if after_identity != expected_identity || after_revision != expected_revision {
        return Err(GuestVulkanDrawUploadError::GuestMemoryRevisionChanged);
    }

    let (raw_buffer, backing_size) = manager
        .native_resource_info(allocation)
        .map_err(GuestVulkanDrawUploadError::VulkanMemory)?
        .ok_or(GuestVulkanDrawUploadError::MissingNativeBuffer)?;
    let buffer = vk::Buffer::from_raw(raw_buffer);
    if buffer == vk::Buffer::null() || backing_size < byte_len {
        return Err(GuestVulkanDrawUploadError::MissingNativeBuffer);
    }
    Ok((buffer, allocation))
}

/// Copies a validated draw's exact vertex and optional index ranges into
/// generation-safe Vulkan buffers, then prepares a resource-pinned submission.
/// The returned frame-resource lease must be passed to
/// VulkanAndroidDevice::present_frame_with_recording and retained by its fence.
pub fn upload_maxwell_draw<R: GuestGpuMemoryReader>(
    manager: Arc<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>>,
    reader: &R,
    draw: &MaxwellVulkanDrawDescription,
    frame_sequence: u64,
) -> Result<(UploadedMaxwellDraw, GuestDrawFrameResources), GuestVulkanDrawUploadError<R::Error>> {
    if draw.bindings.is_empty() || draw.attributes.is_empty() || draw.element_count == 0 {
        return Err(GuestVulkanDrawUploadError::EmptyRange);
    }
    if draw.bindings.len() + usize::from(draw.index.is_some()) > MAX_GPU_DRAW_RESOURCES {
        return Err(GuestVulkanDrawUploadError::ResourceLimit);
    }
    let topology = topology_to_vk(draw.topology)
        .ok_or(GuestVulkanDrawUploadError::UnsupportedTopology)?;

    let mut allocations = Vec::new();
    allocations.try_reserve_exact(draw.bindings.len() + usize::from(draw.index.is_some()))
        .map_err(|_| GuestVulkanDrawUploadError::AllocationFailure)?;
    let mut uploaded_bytes = 0_u64;

    let build_result = (|| {
        let mut vertex_bindings = Vec::new();
        vertex_bindings.try_reserve_exact(draw.bindings.len())
            .map_err(|_| GuestVulkanDrawUploadError::AllocationFailure)?;
        for binding in &draw.bindings {
            let (buffer, allocation) = upload_guest_range(
                &manager,
                reader,
                binding.gpu_address,
                binding.required_bytes,
                binding.identity,
                binding.content_revision,
                &mut allocations,
                &mut uploaded_bytes,
            )?;
            vertex_bindings.push(UploadedVertexBinding {
                buffer_id: binding.buffer_id,
                stride_bytes: binding.stride_bytes,
                buffer,
                allocation,
            });
        }

        let mut vertex_attributes = Vec::new();
        vertex_attributes.try_reserve_exact(draw.attributes.len())
            .map_err(|_| GuestVulkanDrawUploadError::AllocationFailure)?;
        for attribute in &draw.attributes {
            let format = vertex_format_to_vk(attribute.backend_format)
                .ok_or(GuestVulkanDrawUploadError::UnsupportedVertexFormat(attribute.attribute_index))?;
            vertex_attributes.push(UploadedVertexAttribute {
                attribute_index: attribute.attribute_index,
                buffer_id: attribute.buffer_id,
                format,
                offset_bytes: u32::from(attribute.offset_bytes),
            });
        }

        let index = match draw.index {
            None => None,
            Some(index) => {
                let (buffer, allocation) = upload_guest_range(
                    &manager,
                    reader,
                    index.gpu_address,
                    index.required_bytes,
                    index.identity,
                    index.content_revision,
                    &mut allocations,
                    &mut uploaded_bytes,
                )?;
                let index_type = match index.element_bytes {
                    2 => vk::IndexType::UINT16,
                    4 => vk::IndexType::UINT32,
                    other => return Err(GuestVulkanDrawUploadError::UnsupportedIndexElementSize(other)),
                };
                Some(UploadedIndexBinding {
                    buffer,
                    allocation,
                    index_type,
                    element_bytes: index.element_bytes,
                })
            }
        };

        let mut resource_ids: Vec<u64> = allocations.iter().map(|identity| identity.resource_id).collect();
        resource_ids.sort_unstable();
        resource_ids.dedup();
        if resource_ids.len() != allocations.len() {
            return Err(GuestVulkanDrawUploadError::ResourceLimit);
        }
        let submission = manager.prepare_next_submission(
            frame_sequence.max(1),
            GpuWorkKind::Draw,
            1,
            resource_ids,
            &[],
        ).map_err(GuestVulkanDrawUploadError::SubmissionPreparationFailed)?;
        let serial = submission.serial;

        Ok((
            UploadedMaxwellDraw {
                compatibility_key: draw.compatibility_key,
                topology,
                first_vertex_or_index: draw.first_vertex_or_index,
                element_count: draw.element_count,
                indexed: draw.indexed,
                vertex_bindings,
                vertex_attributes,
                index,
            },
            GuestDrawFrameResources {
                manager: Arc::clone(&manager),
                serial,
                allocations: allocations.clone(),
                prepared: true,
                queue_accepted: false,
                committed: false,
                cleanup_handled: false,
            },
        ))
    })();

    match build_result {
        Ok(result) => Ok(result),
        Err(error) => {
            // No queue can reference these buffers yet. Release all allocations
            // transactionally; if an allocator failure prevents cleanup, its
            // exact identity remains owned by the memory manager.
            for allocation in &allocations {
                let _ = manager.release(*allocation);
            }
            Err(error)
        }
    }
}

/// Uploads and records a complete decoded guest draw batch into an active
/// render pass. On any failure, already-created unsubmitted leases are dropped,
/// cancel their prepared submissions, and release their buffers. The returned
/// batch lease must be returned from the frame recorder so it survives until
/// the actual graphics fence signals.
pub fn record_guest_maxwell_draw_batch<R, P>(
    device: &Device,
    command_buffer: vk::CommandBuffer,
    render_pass: vk::RenderPass,
    extent: vk::Extent2D,
    manager: Arc<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>>,
    reader: &R,
    draws: &[MaxwellVulkanDrawDescription],
    frame_sequence: u64,
    pipeline_provider: &mut P,
) -> Result<GuestDrawFrameResourceBatch, GuestVulkanDrawUploadError<R::Error>>
where
    R: GuestGpuMemoryReader,
    P: GuestVulkanGraphicsPipelineProvider,
{
    if extent.width == 0 || extent.height == 0 {
        return Err(GuestVulkanDrawUploadError::Vulkan(
            vk::Result::ERROR_VALIDATION_FAILED_EXT,
        ));
    }
    if draws.is_empty() || draws.len() > u32::MAX as usize {
        return Err(GuestVulkanDrawUploadError::EmptyRange);
    }
    let mut resources = Vec::new();
    resources.try_reserve_exact(draws.len())
        .map_err(|_| GuestVulkanDrawUploadError::AllocationFailure)?;

    for (index, draw) in draws.iter().enumerate() {
        let frame_id = frame_sequence
            .checked_add(index as u64)
            .ok_or(GuestVulkanDrawUploadError::InvalidSubmissionSerial)?;
        let (uploaded, lease) = upload_maxwell_draw(
            Arc::clone(&manager),
            reader,
            draw,
            frame_id,
        )?;
        let pipeline = match pipeline_provider.resolve_pipeline(
            device,
            render_pass,
            draw,
            &uploaded,
        ) {
            Ok(pipeline) if pipeline != vk::Pipeline::null() => pipeline,
            Ok(_) => return Err(GuestVulkanDrawUploadError::Vulkan(
                vk::Result::ERROR_VALIDATION_FAILED_EXT,
            )),
            Err(error) => return Err(GuestVulkanDrawUploadError::Vulkan(error)),
        };
        pipeline_provider.bind_resources(
            device,
            command_buffer,
            pipeline,
            draw,
            &uploaded,
        ).map_err(GuestVulkanDrawUploadError::Vulkan)?;
        unsafe {
            record_uploaded_maxwell_draw(
                device,
                command_buffer,
                pipeline,
                extent,
                &uploaded,
            )
        }.map_err(GuestVulkanDrawUploadError::Vulkan)?;
        resources.push(lease);
    }

    Ok(GuestDrawFrameResourceBatch { resources })
}

/// Produces the vertex input descriptions required when creating a compatible
/// Vulkan graphics pipeline. Unsupported formats were rejected during upload.
pub fn vertex_input_descriptions(
    draw: &UploadedMaxwellDraw,
) -> (Vec<vk::VertexInputBindingDescription>, Vec<vk::VertexInputAttributeDescription>) {
    let bindings = draw.vertex_bindings.iter().map(|binding| {
        vk::VertexInputBindingDescription::default()
            .binding(u32::from(binding.buffer_id))
            .stride(binding.stride_bytes)
            .input_rate(vk::VertexInputRate::VERTEX)
    }).collect();
    let attributes = draw.vertex_attributes.iter().map(|attribute| {
        vk::VertexInputAttributeDescription::default()
            .location(u32::from(attribute.attribute_index))
            .binding(u32::from(attribute.buffer_id))
            .format(attribute.format)
            .offset(attribute.offset_bytes)
    }).collect();
    (bindings, attributes)
}

/// Records one already-validated draw into an active render pass. The pipeline
/// must have been built for vertex_input_descriptions(draw), the draw topology
/// and the guest program's translated shader ABI. Pipeline ownership stays
/// with the caller's cache and must outlive the submitted frame.
pub unsafe fn record_uploaded_maxwell_draw(
    device: &Device,
    command_buffer: vk::CommandBuffer,
    pipeline: vk::Pipeline,
    extent: vk::Extent2D,
    draw: &UploadedMaxwellDraw,
) -> Result<(), vk::Result> {
    if pipeline == vk::Pipeline::null()
        || extent.width == 0
        || extent.height == 0
        || draw.element_count == 0
        || draw.vertex_bindings.is_empty()
    {
        return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
    }
    if draw.indexed != draw.index.is_some() {
        return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
    }

    unsafe {
        device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline);
        let viewport = [vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: extent.width as f32,
            height: extent.height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }];
        let scissor = [vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent,
        }];
        device.cmd_set_viewport(command_buffer, 0, &viewport);
        device.cmd_set_scissor(command_buffer, 0, &scissor);

        for binding in &draw.vertex_bindings {
            let buffers = [binding.buffer];
            let offsets = [0_u64];
            device.cmd_bind_vertex_buffers(
                command_buffer,
                u32::from(binding.buffer_id),
                &buffers,
                &offsets,
            );
        }

        if let Some(index) = draw.index {
            device.cmd_bind_index_buffer(command_buffer, index.buffer, 0, index.index_type);
            device.cmd_draw_indexed(
                command_buffer,
                draw.element_count,
                1,
                draw.first_vertex_or_index,
                0,
                0,
            );
        } else {
            device.cmd_draw(
                command_buffer,
                draw.element_count,
                1,
                draw.first_vertex_or_index,
                0,
            );
        }
    }
    Ok(())
}

pub const fn abi_self_check() -> bool {
    MAX_GPU_DRAW_BUFFER_BYTES == 16 * 1024 * 1024
        && MAX_GPU_DRAW_TOTAL_BYTES == 64 * 1024 * 1024
        && MAX_GPU_DRAW_RESOURCES == 17
}
