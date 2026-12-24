//! Rust-owned Maxwell-to-Vulkan graphics draw planning, bounded staging,
//! pipeline caching, and command recording.
//!
//! Host-testable planning and validation accept `MaxwellVulkanDrawDescription`
//! instances emitted by `maxwell_vulkan_draw_description.rs` and produce exact
//! Vulkan vertex/index bindings, device-limit checks, and generation-verified
//! upload specs.
//!
//! On Vulkan devices (including Android ARM64 / Adreno 810),
//! `VulkanGraphicsDrawExecutor` compiles and caches validated SPIR-V 1.3
//! `VkShaderModule`s for translated Switch GM20B graphics shaders (bounded at
//! `MAX_CACHED_GUEST_SHADER_MODULES`) and falls back to the bootstrap
//! passthrough pair ONLY when the caller calls `record_draws` with no guest
//! shaders attached. Failed guest shader translation never silently falls back
//! to bootstrap shaders. Pipelines are cached with dynamic viewport/scissor to
//! avoid resize rebuilds on TBDR.
//!
//! SCOPE BOUNDARY:
//! Straight-line GM20B Vertex/Fragment programs without descriptor bindings
//! execute end-to-end here; UBO descriptor-set updates, control flow, textures,
//! samplers, and depth/stencil render targets remain upcoming Step 4b work.

use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use crate::maxwell_command_processor::MaxwellCommandProcessorState;
use crate::maxwell_gm20b_graphics::{
    decode_and_lower_gm20b_graphics_program, validate_vertex_fragment_linkage, Gm20bDecodeError,
};
use crate::maxwell_graphics_spirv::{
    emit_bootstrap_graphics_shader_pair, emit_gm20b_graphics_spirv,
};
use crate::maxwell_pushbuffer::{PACKET_IMMEDIATE, PACKET_INCREMENTING};
use crate::maxwell_shader_ir::ShaderStage;
use crate::maxwell_shader_spirv::{SpirvEmitError, SpirvShaderModule};
use crate::maxwell_vertex_format::{BackendTopology, BackendVertexFormat};
use crate::maxwell_vulkan_draw_description::{
    GuestGpuMemoryReader, MaxwellVulkanDrawDescription,
};
use crate::maxwell_render_state::{
    MaxwellRenderStateSnapshot, MaxwellRenderTargetState, RawBlendEquationState,
    RawColorBlendState, RawMethodValue,
};
use crate::maxwell_texture_upload::{GuestTextureImageLease, GuestTextureSamplerLease};
use crate::maxwell_render_target::{GuestRenderTargetDescription, GuestRenderTargetMemorySnapshot};
use crate::parallel_runtime_contracts::GpuAllocationIdentity;
use crate::sha256::Sha256;
use ash::{vk, vk::Handle, Device};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Hard upper bound for transient vertex/index staging per draw batch (16 MiB)
/// to preserve Nothing Phone 3a (A059) memory headroom under the 4 GiB ceiling.
pub const MAX_GRAPHICS_DRAW_UPLOAD_BYTES: u64 = 16 * 1024 * 1024;
/// Minimum buffer-offset alignment inside the shared staging buffer.
pub const DRAW_STAGING_ALIGNMENT_BYTES: u64 = 16;
/// Upper bound on cached graphics pipelines per device to keep Adreno driver
/// memory bounded.
pub const MAX_CACHED_GRAPHICS_PIPELINES: usize = 64;
/// Upper bound on cached translated guest `VkShaderModule`s per device.
pub const MAX_CACHED_GUEST_SHADER_MODULES: usize = 128;
pub const MAX_CACHED_DESCRIPTOR_SET_LAYOUTS: usize = 64;
pub const MAX_DESCRIPTOR_POOL_SETS: u32 = 128;
pub const MAX_DESCRIPTOR_POOL_UNIFORM_BUFFERS: u32 = 512;
pub const MAX_DESCRIPTOR_POOL_SAMPLED_IMAGES: u32 = 512;

const PIPELINE_CACHE_KEY_SCHEMA: u32 = 5;

/// Guest Maxwell depth/stencil state baked into the compatible graphics pipeline.
#[derive(Clone, Copy, Debug)]
pub struct GraphicsPipelineDepthState {
    pub depth_test_enable: bool,
    pub depth_write_enable: bool,
    pub compare_op: vk::CompareOp,
    pub stencil_test_enable: bool,
    pub front: vk::StencilOpState,
    pub back: vk::StencilOpState,
}

/// Complete per-location blend state after applying Maxwell's common/per-target
/// selectors, SPH output mask, and guest component write mask.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphicsPipelineColorBlendState {
    pub blend_enable: bool,
    /// Maxwell's logic operation is global to the color-blend state, but is
    /// carried on each attachment so a pipeline key cannot omit it.
    pub logic_op_enable: bool,
    pub logic_op: vk::LogicOp,
    pub color_write_mask: vk::ColorComponentFlags,
    pub src_color_blend_factor: vk::BlendFactor,
    pub dst_color_blend_factor: vk::BlendFactor,
    pub color_blend_op: vk::BlendOp,
    pub src_alpha_blend_factor: vk::BlendFactor,
    pub dst_alpha_blend_factor: vk::BlendFactor,
    pub alpha_blend_op: vk::BlendOp,
}

impl GraphicsPipelineColorBlendState {
    fn default_for_active_target() -> Self {
        Self {
            blend_enable: false,
            logic_op_enable: false,
            logic_op: vk::LogicOp::COPY,
            color_write_mask: vk::ColorComponentFlags::RGBA,
            src_color_blend_factor: vk::BlendFactor::ONE,
            dst_color_blend_factor: vk::BlendFactor::ZERO,
            color_blend_op: vk::BlendOp::ADD,
            src_alpha_blend_factor: vk::BlendFactor::ONE,
            dst_alpha_blend_factor: vk::BlendFactor::ZERO,
            alpha_blend_op: vk::BlendOp::ADD,
        }
    }

    fn unused() -> Self {
        Self {
            color_write_mask: vk::ColorComponentFlags::empty(),
            ..Self::default_for_active_target()
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphicsDeviceLimits {
    pub max_vertex_input_attributes: u32,
    pub max_vertex_input_bindings: u32,
    pub max_vertex_input_binding_stride: u32,
    pub max_vertex_input_attribute_offset: u32,
    pub max_framebuffer_width: u32,
    pub max_framebuffer_height: u32,
    pub min_uniform_buffer_offset_alignment: u64,
    pub max_uniform_buffer_range: u32,
    pub non_coherent_atom_size: u64,
    pub supports_uint8_index: bool,
    pub supports_triangle_fan: bool,
}

impl GraphicsDeviceLimits {
    /// Conservative Vulkan 1.1 baseline limits (guaranteed minimum values per
    /// Vulkan 1.1 Table 43) for deterministic host validation tests.
    pub const fn vulkan_1_1_minimum() -> Self {
        Self {
            max_vertex_input_attributes: 16,
            max_vertex_input_bindings: 16,
            max_vertex_input_binding_stride: 2048,
            max_vertex_input_attribute_offset: 2047,
            max_framebuffer_width: 4096,
            max_framebuffer_height: 4096,
            min_uniform_buffer_offset_alignment: 256,
            max_uniform_buffer_range: 16_384,
            non_coherent_atom_size: 256,
            supports_uint8_index: false,
            supports_triangle_fan: true,
        }
    }

    pub fn from_physical_device_properties(
        properties: &vk::PhysicalDeviceProperties,
        supports_uint8_index: bool,
        supports_triangle_fan: bool,
    ) -> Self {
        let limits = &properties.limits;
        Self {
            max_vertex_input_attributes: limits.max_vertex_input_attributes,
            max_vertex_input_bindings: limits.max_vertex_input_bindings,
            max_vertex_input_binding_stride: limits.max_vertex_input_binding_stride,
            max_vertex_input_attribute_offset: limits.max_vertex_input_attribute_offset,
            max_framebuffer_width: limits.max_framebuffer_width,
            max_framebuffer_height: limits.max_framebuffer_height,
            min_uniform_buffer_offset_alignment: limits.min_uniform_buffer_offset_alignment.max(1),
            max_uniform_buffer_range: limits.max_uniform_buffer_range,
            non_coherent_atom_size: limits.non_coherent_atom_size.max(1),
            supports_uint8_index,
            supports_triangle_fan,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VulkanGraphicsPlanError {
    UnsupportedTopology(BackendTopology),
    UnsupportedVertexFormat(BackendVertexFormat),
    UnsupportedIndexElementBytes(u8),
    EmptyDraw,
    MissingVertexBindings,
    MissingVertexAttributes,
    MissingIndexBinding,
    UnexpectedIndexBinding,
    DuplicateVertexBinding(u8),
    DuplicateVertexAttribute(u8),
    UnknownVertexAttributeBinding { attribute: u8, binding: u8 },
    DeviceLimitExceeded(&'static str),
    UploadBudgetExceeded,
    ArithmeticOverflow,
    IncompatibleBootstrapShaderInput,
    IncompatibleGuestShaderInput,
    UnsupportedDescriptorBindings,
    GuestMemoryChanged,
    StagingBufferTooSmall,
}

/// Exact generation-qualified slice of guest memory copied into the shared
/// Vulkan staging buffer before command recording.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestBufferUploadSpec {
    pub binding_id: Option<u8>,
    pub gpu_address: u64,
    pub byte_len: u64,
    pub staging_offset: u64,
    pub identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
}

/// Backend-ready, device-limit-validated Vulkan draw command description.
#[derive(Clone, Debug)]
pub struct VulkanDrawCommandPlan {
    pub compatibility_key: u64,
    pub topology: vk::PrimitiveTopology,
    pub indexed: bool,
    pub index_type: Option<vk::IndexType>,
    pub first_vertex_or_index: u32,
    pub element_count: u32,
    pub bindings: Vec<vk::VertexInputBindingDescription>,
    pub attributes: Vec<vk::VertexInputAttributeDescription>,
    pub vertex_uploads: Vec<GuestBufferUploadSpec>,
    pub index_upload: Option<GuestBufferUploadSpec>,
    pub total_staging_bytes: u64,
}

/// One uniform-buffer range in the shared upload buffer, aligned to the
/// active device's minUniformBufferOffsetAlignment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StagedUniformBufferBinding {
    pub binding: u8,
    pub offset: u64,
    pub range: u64,
}

/// One sampled texture selected by the shader's non-bindless texture slot.
/// The image and sampler leases are kept on the queued/in-flight draw batch so
/// cache eviction cannot destroy either Vulkan object before fence retirement.
#[derive(Clone, Debug)]
pub struct StagedSampledTextureBinding {
    pub slot: u16,
    pub image: GuestTextureImageLease,
    pub sampler: GuestTextureSamplerLease,
}

/// Staging plan paired with the exact uploaded bytes for one draw.
#[derive(Clone, Debug)]
pub struct StagedGraphicsDraw {
    pub plan: VulkanDrawCommandPlan,
    pub upload_offset: u64,
    /// Exact guest shader pair captured for this draw. None is reserved for
    /// explicit bootstrap/bring-up draws with no guest shaders attached.
    pub guest_shaders: Option<Arc<CompiledGuestGraphicsShaderPair>>,
    /// Per-draw UBO descriptors backed by guest bytes staged after the draw's
    /// vertex/index ranges in the same bounded frame upload.
    pub uniform_buffers: Vec<StagedUniformBufferBinding>,
    /// Frame-owned set=1 sampled image/sampler leases indexed by the decoded
    /// shader's texture slot. Must survive until the queue submission fence.
    pub sampled_textures: Vec<StagedSampledTextureBinding>,
    /// Draw-time render state and Zeta target snapshot; these are deliberately
    /// carried separately from the stable C ABI capture structure.
    pub render_state: MaxwellRenderStateSnapshot,
    pub render_target_state: MaxwellRenderTargetState,
    /// Validated B197 attachment descriptors captured at the draw boundary.
    pub render_target: Option<GuestRenderTargetDescription>,
    /// Revision-qualified guest attachment contents captured before GPU execution.
    pub render_target_memory: Option<Arc<GuestRenderTargetMemorySnapshot>>,
}

#[derive(Clone, Debug)]
pub struct StagedGraphicsDrawBatch {
    pub draws: Vec<StagedGraphicsDraw>,
    pub staging_bytes: Vec<u8>,
}

/// Zero-copy view used to record a contiguous render-target segment while
/// keeping all draws' UBO bytes in the parent batch's shared upload buffer.
#[derive(Clone, Copy)]
struct StagedGraphicsDrawBatchView<'a> {
    draws: &'a [StagedGraphicsDraw],
    staging_bytes: &'a [u8],
}

impl<'a> From<&'a StagedGraphicsDrawBatch> for StagedGraphicsDrawBatchView<'a> {
    fn from(batch: &'a StagedGraphicsDrawBatch) -> Self {
        Self {
            draws: &batch.draws,
            staging_bytes: &batch.staging_bytes,
        }
    }
}

/// A fully generation- and revision-qualified native VkBuffer for one guest
/// vertex/index range. The handle remains valid only while the owning GPU
/// memory manager allocation is pinned by the associated submission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeGpuBufferBinding {
    /// Generation-safe native backing identity retained by the GPU memory manager.
    pub allocation: GpuAllocationIdentity,
    pub guest_identity: GuestGpuBufferIdentity,
    pub byte_len: u64,
    pub content_revision: u64,
    pub buffer: vk::Buffer,
    pub buffer_offset: u64,
    pub backing_byte_len: u64,
}

impl NativeGpuBufferBinding {
    /// Construct a binding only from a validated manager allocation and its
    /// native backend handle. The declared VkBuffer range is the logical size,
    /// not the larger VkDeviceMemory suballocation reservation.
    pub fn from_native_parts(
        allocation: GpuAllocationIdentity,
        guest_identity: GuestGpuBufferIdentity,
        byte_len: u64,
        content_revision: u64,
        native_handle: u64,
        buffer_offset: u64,
        backing_byte_len: u64,
    ) -> Option<Self> {
        let end = buffer_offset.checked_add(byte_len)?;
        if allocation.validate().is_err()
            || !allocation.access.permits(crate::parallel_runtime_contracts::ResourceAccess::ReadOnly)
            || byte_len == 0
            || byte_len > allocation.byte_len
            || native_handle == 0
            || end > backing_byte_len
        {
            return None;
        }
        let buffer = vk::Buffer::from_raw(native_handle);
        if buffer == vk::Buffer::null() {
            return None;
        }
        Some(Self {
            allocation,
            guest_identity,
            byte_len,
            content_revision,
            buffer,
            buffer_offset,
            backing_byte_len,
        })
    }
}

/// Aligns `value` up to `alignment` (must be non-zero). Returns `None` on overflow.
pub const fn align_up_u64(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 {
        return None;
    }
    let remainder = value % alignment;
    if remainder == 0 {
        Some(value)
    } else {
        value.checked_add(alignment - remainder)
    }
}

pub fn map_backend_topology_to_vk(
    topology: BackendTopology,
    supports_triangle_fan: bool,
) -> Result<vk::PrimitiveTopology, VulkanGraphicsPlanError> {
    match topology {
        BackendTopology::PointList => Ok(vk::PrimitiveTopology::POINT_LIST),
        BackendTopology::LineList => Ok(vk::PrimitiveTopology::LINE_LIST),
        BackendTopology::LineStrip => Ok(vk::PrimitiveTopology::LINE_STRIP),
        BackendTopology::TriangleList => Ok(vk::PrimitiveTopology::TRIANGLE_LIST),
        BackendTopology::TriangleStrip => Ok(vk::PrimitiveTopology::TRIANGLE_STRIP),
        BackendTopology::TriangleFan => {
            if supports_triangle_fan {
                Ok(vk::PrimitiveTopology::TRIANGLE_FAN)
            } else {
                Err(VulkanGraphicsPlanError::UnsupportedTopology(topology))
            }
        }
        BackendTopology::Unsupported => {
            Err(VulkanGraphicsPlanError::UnsupportedTopology(topology))
        }
    }
}

/// Exhaustive mapping of all 50 `BackendVertexFormat` variants to `vk::Format`.
pub fn map_backend_vertex_format_to_vk(
    format: BackendVertexFormat,
) -> Result<vk::Format, VulkanGraphicsPlanError> {
    use BackendVertexFormat as B;
    use vk::Format as V;
    match format {
        B::Unsupported => Err(VulkanGraphicsPlanError::UnsupportedVertexFormat(format)),
        B::R32G32B32A32_SFLOAT => Ok(V::R32G32B32A32_SFLOAT),
        B::R32G32B32A32_SINT => Ok(V::R32G32B32A32_SINT),
        B::R32G32B32A32_UINT => Ok(V::R32G32B32A32_UINT),
        B::R32G32B32_SFLOAT => Ok(V::R32G32B32_SFLOAT),
        B::R32G32B32_SINT => Ok(V::R32G32B32_SINT),
        B::R32G32B32_UINT => Ok(V::R32G32B32_UINT),
        B::R16G16B16A16_SFLOAT => Ok(V::R16G16B16A16_SFLOAT),
        B::R16G16B16A16_SNORM => Ok(V::R16G16B16A16_SNORM),
        B::R16G16B16A16_UNORM => Ok(V::R16G16B16A16_UNORM),
        B::R16G16B16A16_SINT => Ok(V::R16G16B16A16_SINT),
        B::R16G16B16A16_UINT => Ok(V::R16G16B16A16_UINT),
        B::R32G32_SFLOAT => Ok(V::R32G32_SFLOAT),
        B::R32G32_SINT => Ok(V::R32G32_SINT),
        B::R32G32_UINT => Ok(V::R32G32_UINT),
        B::R16G16B16_SFLOAT => Ok(V::R16G16B16_SFLOAT),
        B::R16G16B16_SNORM => Ok(V::R16G16B16_SNORM),
        B::R16G16B16_UNORM => Ok(V::R16G16B16_UNORM),
        B::R16G16B16_SINT => Ok(V::R16G16B16_SINT),
        B::R16G16B16_UINT => Ok(V::R16G16B16_UINT),
        B::R16G16B16A16_USCALED => Ok(V::R16G16B16A16_USCALED),
        B::R16G16B16A16_SSCALED => Ok(V::R16G16B16A16_SSCALED),
        B::R8G8B8A8_UNORM => Ok(V::R8G8B8A8_UNORM),
        B::R8G8B8A8_SNORM => Ok(V::R8G8B8A8_SNORM),
        B::R8G8B8A8_UINT => Ok(V::R8G8B8A8_UINT),
        B::R8G8B8A8_SINT => Ok(V::R8G8B8A8_SINT),
        B::R16G16_SFLOAT => Ok(V::R16G16_SFLOAT),
        B::R16G16_SNORM => Ok(V::R16G16_SNORM),
        B::R16G16_UNORM => Ok(V::R16G16_UNORM),
        B::R16G16_SINT => Ok(V::R16G16_SINT),
        B::R16G16_UINT => Ok(V::R16G16_UINT),
        B::R32_SFLOAT => Ok(V::R32_SFLOAT),
        B::R32_SINT => Ok(V::R32_SINT),
        B::R32_UINT => Ok(V::R32_UINT),
        B::R8G8B8_UNORM => Ok(V::R8G8B8_UNORM),
        B::R8G8B8_SNORM => Ok(V::R8G8B8_SNORM),
        B::R8G8B8_UINT => Ok(V::R8G8B8_UINT),
        B::R8G8B8_SINT => Ok(V::R8G8B8_SINT),
        B::R8G8_UNORM => Ok(V::R8G8_UNORM),
        B::R8G8_SNORM => Ok(V::R8G8_SNORM),
        B::R8G8_UINT => Ok(V::R8G8_UINT),
        B::R8G8_SINT => Ok(V::R8G8_SINT),
        B::R16_SFLOAT => Ok(V::R16_SFLOAT),
        B::R16_SNORM => Ok(V::R16_SNORM),
        B::R16_UNORM => Ok(V::R16_UNORM),
        B::R16_SINT => Ok(V::R16_SINT),
        B::R16_UINT => Ok(V::R16_UINT),
        B::R8_UNORM => Ok(V::R8_UNORM),
        B::R8_SNORM => Ok(V::R8_SNORM),
        B::R8_UINT => Ok(V::R8_UINT),
        B::R8_SINT => Ok(V::R8_SINT),
    }
}

pub fn map_index_element_bytes_to_vk(
    element_bytes: u8,
    supports_uint8_index: bool,
) -> Result<vk::IndexType, VulkanGraphicsPlanError> {
    match element_bytes {
        1 if supports_uint8_index => Ok(vk::IndexType::UINT8_EXT),
        2 => Ok(vk::IndexType::UINT16),
        4 => Ok(vk::IndexType::UINT32),
        other => Err(VulkanGraphicsPlanError::UnsupportedIndexElementBytes(other)),
    }
}

/// Validates one `MaxwellVulkanDrawDescription` against Vulkan device limits
/// and produces sorted vertex/index descriptions and bounded upload offsets.
pub fn build_vulkan_draw_command_plan(
    description: &MaxwellVulkanDrawDescription,
    limits: &GraphicsDeviceLimits,
) -> Result<VulkanDrawCommandPlan, VulkanGraphicsPlanError> {
    if description.element_count == 0 {
        return Err(VulkanGraphicsPlanError::EmptyDraw);
    }
    let topology = map_backend_topology_to_vk(description.topology, limits.supports_triangle_fan)?;

    if description.bindings.is_empty() {
        return Err(VulkanGraphicsPlanError::MissingVertexBindings);
    }
    if description.attributes.is_empty() {
        return Err(VulkanGraphicsPlanError::MissingVertexAttributes);
    }
    if description.bindings.len() > limits.max_vertex_input_bindings as usize {
        return Err(VulkanGraphicsPlanError::DeviceLimitExceeded("maxVertexInputBindings"));
    }
    if description.attributes.len() > limits.max_vertex_input_attributes as usize {
        return Err(VulkanGraphicsPlanError::DeviceLimitExceeded("maxVertexInputAttributes"));
    }

    let mut sorted_bindings = description.bindings.clone();
    sorted_bindings.sort_by_key(|b| b.buffer_id);
    let mut bindings = Vec::with_capacity(sorted_bindings.len());
    let mut vertex_uploads = Vec::with_capacity(sorted_bindings.len());
    let mut cursor = 0u64;
    let mut binding_ids = Vec::with_capacity(sorted_bindings.len());

    for binding in &sorted_bindings {
        if binding_ids.last().copied() == Some(binding.buffer_id) {
            return Err(VulkanGraphicsPlanError::DuplicateVertexBinding(binding.buffer_id));
        }
        if u32::from(binding.buffer_id) >= limits.max_vertex_input_bindings {
            return Err(VulkanGraphicsPlanError::DeviceLimitExceeded("vertexBindingIndex"));
        }
        if binding.stride_bytes > limits.max_vertex_input_binding_stride {
            return Err(VulkanGraphicsPlanError::DeviceLimitExceeded("maxVertexInputBindingStride"));
        }
        if binding.required_bytes == 0 || binding.required_bytes > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
            return Err(VulkanGraphicsPlanError::UploadBudgetExceeded);
        }
        let aligned = align_up_u64(cursor, DRAW_STAGING_ALIGNMENT_BYTES)
            .ok_or(VulkanGraphicsPlanError::ArithmeticOverflow)?;
        let next_cursor = aligned
            .checked_add(binding.required_bytes)
            .ok_or(VulkanGraphicsPlanError::ArithmeticOverflow)?;
        if next_cursor > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
            return Err(VulkanGraphicsPlanError::UploadBudgetExceeded);
        }
        bindings.push(vk::VertexInputBindingDescription {
            binding: u32::from(binding.buffer_id),
            stride: binding.stride_bytes,
            input_rate: if binding.instanced {
                vk::VertexInputRate::INSTANCE
            } else {
                vk::VertexInputRate::VERTEX
            },
        });
        vertex_uploads.push(GuestBufferUploadSpec {
            binding_id: Some(binding.buffer_id),
            gpu_address: binding.gpu_address,
            byte_len: binding.required_bytes,
            staging_offset: aligned,
            identity: binding.identity,
            content_revision: binding.content_revision,
        });
        binding_ids.push(binding.buffer_id);
        cursor = next_cursor;
    }

    let mut sorted_attributes = description.attributes.clone();
    sorted_attributes.sort_by_key(|a| a.attribute_index);
    let mut attributes = Vec::with_capacity(sorted_attributes.len());
    let mut last_location: Option<u8> = None;
    for attr in &sorted_attributes {
        if last_location == Some(attr.attribute_index) {
            return Err(VulkanGraphicsPlanError::DuplicateVertexAttribute(attr.attribute_index));
        }
        if u32::from(attr.attribute_index) >= limits.max_vertex_input_attributes {
            return Err(VulkanGraphicsPlanError::DeviceLimitExceeded("vertexAttributeLocation"));
        }
        if u32::from(attr.offset_bytes) > limits.max_vertex_input_attribute_offset {
            return Err(VulkanGraphicsPlanError::DeviceLimitExceeded("maxVertexInputAttributeOffset"));
        }
        if binding_ids.binary_search(&attr.buffer_id).is_err() {
            return Err(VulkanGraphicsPlanError::UnknownVertexAttributeBinding {
                attribute: attr.attribute_index,
                binding: attr.buffer_id,
            });
        }
        let format = map_backend_vertex_format_to_vk(attr.backend_format)?;
        attributes.push(vk::VertexInputAttributeDescription {
            location: u32::from(attr.attribute_index),
            binding: u32::from(attr.buffer_id),
            format,
            offset: u32::from(attr.offset_bytes),
        });
        last_location = Some(attr.attribute_index);
    }

    let (index_type, index_upload) = match (description.indexed, description.index) {
        (true, Some(idx)) => {
            let vk_index_type = map_index_element_bytes_to_vk(
                idx.element_bytes,
                limits.supports_uint8_index,
            )?;
            if idx.required_bytes == 0 || idx.required_bytes > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
                return Err(VulkanGraphicsPlanError::UploadBudgetExceeded);
            }
            let aligned = align_up_u64(cursor, DRAW_STAGING_ALIGNMENT_BYTES)
                .ok_or(VulkanGraphicsPlanError::ArithmeticOverflow)?;
            let next_cursor = aligned
                .checked_add(idx.required_bytes)
                .ok_or(VulkanGraphicsPlanError::ArithmeticOverflow)?;
            if next_cursor > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
                return Err(VulkanGraphicsPlanError::UploadBudgetExceeded);
            }
            cursor = next_cursor;
            (
                Some(vk_index_type),
                Some(GuestBufferUploadSpec {
                    binding_id: None,
                    gpu_address: idx.gpu_address,
                    byte_len: idx.required_bytes,
                    staging_offset: aligned,
                    identity: idx.identity,
                    content_revision: idx.content_revision,
                }),
            )
        }
        (true, None) => return Err(VulkanGraphicsPlanError::MissingIndexBinding),
        (false, Some(_)) => return Err(VulkanGraphicsPlanError::UnexpectedIndexBinding),
        (false, None) => (None, None),
    };

    Ok(VulkanDrawCommandPlan {
        compatibility_key: description.compatibility_key,
        topology,
        indexed: description.indexed,
        index_type,
        first_vertex_or_index: description.first_vertex_or_index,
        element_count: description.element_count,
        bindings,
        attributes,
        vertex_uploads,
        index_upload,
        total_staging_bytes: cursor,
    })
}

/// Ensures a draw plan matches the interface declared by
/// `maxwell_graphics_spirv.rs` (`location 0 = vec3<f32>`, `location 1 = vec4<f32>`).
pub fn validate_bootstrap_passthrough_inputs(
    plan: &VulkanDrawCommandPlan,
) -> Result<(), VulkanGraphicsPlanError> {
    if plan.attributes.len() != 2 {
        return Err(VulkanGraphicsPlanError::IncompatibleBootstrapShaderInput);
    }
    let pos = plan.attributes[0];
    let color = plan.attributes[1];
    if pos.location != 0
        || pos.format != vk::Format::R32G32B32_SFLOAT
        || color.location != 1
        || color.format != vk::Format::R32G32B32A32_SFLOAT
    {
        return Err(VulkanGraphicsPlanError::IncompatibleBootstrapShaderInput);
    }
    if plan.bindings.iter().any(|b| b.input_rate != vk::VertexInputRate::VERTEX) {
        return Err(VulkanGraphicsPlanError::IncompatibleBootstrapShaderInput);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bShaderCompileError {
    VertexDecode(Gm20bDecodeError),
    FragmentDecode(Gm20bDecodeError),
    Linkage(Gm20bDecodeError),
    VertexSpirv(SpirvEmitError),
    FragmentSpirv(SpirvEmitError),
}

/// Validated, linked, SPIR-V 1.3 vertex/fragment shader pair translated from raw
/// Switch GM20B graphics program images.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledGuestGraphicsShaderPair {
    pub vertex_spirv: SpirvShaderModule,
    pub fragment_spirv: SpirvShaderModule,
    pub vertex_digest: [u8; 32],
    pub fragment_digest: [u8; 32],
    pub vertex_inputs: BTreeMap<u8, [bool; 4]>,
    pub constant_buffers: BTreeMap<u8, u64>,
    /// Reflected sampled-texture descriptor indices; true means all shader
    /// accesses to the slot use explicit LOD zero.
    pub textures: BTreeMap<u16, bool>,
    /// SPH RT0..RT7 component mask; intersected with Maxwell COLOR_MASK at draw time.
    pub fragment_color_outputs: [[bool; 4]; 8],
}

impl CompiledGuestGraphicsShaderPair {
    /// Decodes, validates linkage, and emits SPIR-V 1.3 for a raw GM20B VS/FS pair.
    /// Fails closed on any unsupported SPH field, opcode, linkage gap, or invalid SPIR-V.
    pub fn from_gm20b_programs(
        vertex_program: &[u8],
        fragment_program: &[u8],
    ) -> Result<Self, Gm20bShaderCompileError> {
        let vs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, vertex_program)
            .map_err(Gm20bShaderCompileError::VertexDecode)?;
        let fs_ir =
            decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, fragment_program)
                .map_err(Gm20bShaderCompileError::FragmentDecode)?;
        validate_vertex_fragment_linkage(&vs_ir, &fs_ir)
            .map_err(Gm20bShaderCompileError::Linkage)?;

        let vertex_spirv =
            emit_gm20b_graphics_spirv(&vs_ir).map_err(Gm20bShaderCompileError::VertexSpirv)?;
        let fragment_spirv =
            emit_gm20b_graphics_spirv(&fs_ir).map_err(Gm20bShaderCompileError::FragmentSpirv)?;
        let vertex_digest = spirv_digest(&vertex_spirv);
        let fragment_digest = spirv_digest(&fragment_spirv);

        let mut constant_buffers: BTreeMap<u8, u64> = BTreeMap::new();
        for (&idx, &info) in vs_ir
            .constant_buffers
            .iter()
            .chain(fs_ir.constant_buffers.iter())
        {
            let entry = constant_buffers.entry(idx).or_insert(0);
            *entry = (*entry).max(info.min_bytes());
        }
        let mut textures: BTreeMap<u16, bool> = BTreeMap::new();
        for (&slot, &info) in vs_ir.textures.iter().chain(fs_ir.textures.iter()) {
            let entry = textures.entry(slot).or_insert(info.explicit_lod_only);
            *entry &= info.explicit_lod_only;
        }

        Ok(Self {
            vertex_spirv,
            fragment_spirv,
            vertex_digest,
            fragment_digest,
            vertex_inputs: vs_ir.vertex_inputs,
            constant_buffers,
            textures,
            fragment_color_outputs: fs_ir.fragment_color_outputs,
        })
    }
}

fn is_float_compatible_vk_format(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::R32G32B32A32_SFLOAT
            | vk::Format::R32G32B32_SFLOAT
            | vk::Format::R32G32_SFLOAT
            | vk::Format::R32_SFLOAT
            | vk::Format::R16G16B16A16_SFLOAT
            | vk::Format::R16G16B16A16_SNORM
            | vk::Format::R16G16B16A16_UNORM
            | vk::Format::R16G16B16A16_USCALED
            | vk::Format::R16G16B16A16_SSCALED
            | vk::Format::R16G16B16_SFLOAT
            | vk::Format::R16G16B16_SNORM
            | vk::Format::R16G16B16_UNORM
            | vk::Format::R16G16_SFLOAT
            | vk::Format::R16G16_SNORM
            | vk::Format::R16G16_UNORM
            | vk::Format::R16_SFLOAT
            | vk::Format::R16_SNORM
            | vk::Format::R16_UNORM
            | vk::Format::R8G8B8A8_UNORM
            | vk::Format::R8G8B8A8_SNORM
            | vk::Format::R8G8B8_UNORM
            | vk::Format::R8G8B8_SNORM
            | vk::Format::R8G8_UNORM
            | vk::Format::R8G8_SNORM
            | vk::Format::R8_UNORM
            | vk::Format::R8_SNORM
    )
}

/// Verifies a draw plan supplies float-compatible attributes for every generic
/// input location consumed by a compiled GM20B vertex shader.
pub fn validate_draw_inputs_for_guest_shaders(
    plan: &VulkanDrawCommandPlan,
    shaders: &CompiledGuestGraphicsShaderPair,
) -> Result<(), VulkanGraphicsPlanError> {
    for &loc in shaders.vertex_inputs.keys() {
        let Some(attr) = plan.attributes.iter().find(|a| a.location == u32::from(loc)) else {
            return Err(VulkanGraphicsPlanError::IncompatibleGuestShaderInput);
        };
        if !is_float_compatible_vk_format(attr.format) {
            return Err(VulkanGraphicsPlanError::IncompatibleGuestShaderInput);
        }
    }
    Ok(())
}

fn copy_checked_slice<R: GuestGpuMemoryReader>(
    spec: &GuestBufferUploadSpec,
    reader: &R,
    staging: &mut [u8],
) -> Result<(), VulkanGraphicsPlanError> {
    let start = usize::try_from(spec.staging_offset)
        .map_err(|_| VulkanGraphicsPlanError::ArithmeticOverflow)?;
    let len = usize::try_from(spec.byte_len)
        .map_err(|_| VulkanGraphicsPlanError::ArithmeticOverflow)?;
    let end = start
        .checked_add(len)
        .ok_or(VulkanGraphicsPlanError::ArithmeticOverflow)?;
    let dest = staging
        .get_mut(start..end)
        .ok_or(VulkanGraphicsPlanError::StagingBufferTooSmall)?;

    let (identity_before, rev_before) = reader
        .identity_and_revision(spec.gpu_address, len)
        .map_err(|_| VulkanGraphicsPlanError::GuestMemoryChanged)?;
    if identity_before != spec.identity || rev_before != spec.content_revision {
        dest.fill(0);
        return Err(VulkanGraphicsPlanError::GuestMemoryChanged);
    }
    let rev_copied = reader
        .read_with_identity_and_revision(spec.gpu_address, spec.identity, dest)
        .map_err(|_| {
            dest.fill(0);
            VulkanGraphicsPlanError::GuestMemoryChanged
        })?;
    if rev_copied != spec.content_revision {
        dest.fill(0);
        return Err(VulkanGraphicsPlanError::GuestMemoryChanged);
    }
    let (identity_after, rev_after) = reader
        .identity_and_revision(spec.gpu_address, len)
        .map_err(|_| {
            dest.fill(0);
            VulkanGraphicsPlanError::GuestMemoryChanged
        })?;
    if identity_after != spec.identity || rev_after != spec.content_revision {
        dest.fill(0);
        return Err(VulkanGraphicsPlanError::GuestMemoryChanged);
    }
    Ok(())
}

/// Copies every vertex and index range in `plan` into `staging`, verifying that
/// each allocation's generation and content revision remained identical before,
/// during, and after copy. Zeroes touched destination slices on any mismatch.
pub fn stage_draw_buffers<R: GuestGpuMemoryReader>(
    plan: &VulkanDrawCommandPlan,
    reader: &R,
    staging: &mut [u8],
) -> Result<(), VulkanGraphicsPlanError> {
    if (staging.len() as u64) < plan.total_staging_bytes {
        return Err(VulkanGraphicsPlanError::StagingBufferTooSmall);
    }
    for spec in &plan.vertex_uploads {
        copy_checked_slice(spec, reader, staging)?;
    }
    if let Some(index_spec) = &plan.index_upload {
        copy_checked_slice(index_spec, reader, staging)?;
    }
    Ok(())
}

/// Builds a deterministic pipeline cache key binding draw input layout,
/// swapchain color-attachment format, and exact SPIR-V shader digests.
pub fn compute_pipeline_cache_key(
    compatibility_key: u64,
    color_format: vk::Format,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(&PIPELINE_CACHE_KEY_SCHEMA.to_le_bytes());
    hash.update(&compatibility_key.to_le_bytes());
    hash.update(&color_format.as_raw().to_le_bytes());
    hash.update(&vertex_shader_digest);
    hash.update(&fragment_shader_digest);
    hash.finalize()
}

fn compute_pipeline_cache_key_with_uniform_bindings(
    compatibility_key: u64,
    color_format: vk::Format,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(&compute_pipeline_cache_key(
        compatibility_key,
        color_format,
        vertex_shader_digest,
        fragment_shader_digest,
    ));
    hash.update(&(uniform_bindings.len() as u32).to_le_bytes());
    hash.update(uniform_bindings);
    hash.finalize()
}

fn hash_stencil_state(hash: &mut Sha256, state: vk::StencilOpState) {
    hash.update(&state.fail_op.as_raw().to_le_bytes());
    hash.update(&state.pass_op.as_raw().to_le_bytes());
    hash.update(&state.depth_fail_op.as_raw().to_le_bytes());
    hash.update(&state.compare_op.as_raw().to_le_bytes());
    hash.update(&state.compare_mask.to_le_bytes());
    hash.update(&state.write_mask.to_le_bytes());
    hash.update(&state.reference.to_le_bytes());
}

#[allow(clippy::too_many_arguments)]
pub fn compute_pipeline_cache_key_full_for_color_formats_and_blend(
    compatibility_key: u64,
    color_formats: &[vk::Format],
    depth_format: Option<vk::Format>,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
    texture_slots: &[u16],
    depth_state: Option<GraphicsPipelineDepthState>,
    color_blend_states: &[GraphicsPipelineColorBlendState],
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(&PIPELINE_CACHE_KEY_SCHEMA.to_le_bytes());
    hash.update(&compatibility_key.to_le_bytes());
    hash.update(&(color_formats.len() as u32).to_le_bytes());
    for format in color_formats {
        hash.update(&format.as_raw().to_le_bytes());
    }
    hash.update(&depth_format.unwrap_or(vk::Format::UNDEFINED).as_raw().to_le_bytes());
    hash.update(&vertex_shader_digest);
    hash.update(&fragment_shader_digest);
    hash.update(&(uniform_bindings.len() as u32).to_le_bytes());
    hash.update(uniform_bindings);
    hash.update(&(texture_slots.len() as u32).to_le_bytes());
    for slot in texture_slots { hash.update(&slot.to_le_bytes()); }
    match depth_state {
        Some(state) => {
            hash.update(&[1, u8::from(state.depth_test_enable), u8::from(state.depth_write_enable), u8::from(state.stencil_test_enable)]);
            hash.update(&state.compare_op.as_raw().to_le_bytes());
            hash_stencil_state(&mut hash, state.front);
            hash_stencil_state(&mut hash, state.back);
        }
        None => hash.update(&[0]),
    }
    hash.update(&(color_blend_states.len() as u32).to_le_bytes());
    for state in color_blend_states {
        hash.update(&[u8::from(state.blend_enable), u8::from(state.logic_op_enable)]);
        hash.update(&state.logic_op.as_raw().to_le_bytes());
        hash.update(&state.color_write_mask.as_raw().to_le_bytes());
        hash.update(&state.src_color_blend_factor.as_raw().to_le_bytes());
        hash.update(&state.dst_color_blend_factor.as_raw().to_le_bytes());
        hash.update(&state.color_blend_op.as_raw().to_le_bytes());
        hash.update(&state.src_alpha_blend_factor.as_raw().to_le_bytes());
        hash.update(&state.dst_alpha_blend_factor.as_raw().to_le_bytes());
        hash.update(&state.alpha_blend_op.as_raw().to_le_bytes());
    }
    hash.finalize()
}

#[allow(clippy::too_many_arguments)]
pub fn compute_pipeline_cache_key_full_for_color_formats(
    compatibility_key: u64,
    color_formats: &[vk::Format],
    depth_format: Option<vk::Format>,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
    texture_slots: &[u16],
    depth_state: Option<GraphicsPipelineDepthState>,
) -> [u8; 32] {
    let states: Vec<GraphicsPipelineColorBlendState> = color_formats.iter()
        .map(|format| if *format == vk::Format::UNDEFINED {
            GraphicsPipelineColorBlendState::unused()
        } else {
            GraphicsPipelineColorBlendState::default_for_active_target()
        }).collect();
    compute_pipeline_cache_key_full_for_color_formats_and_blend(
        compatibility_key, color_formats, depth_format, vertex_shader_digest,
        fragment_shader_digest, uniform_bindings, texture_slots, depth_state, &states,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compute_pipeline_cache_key_full(
    compatibility_key: u64,
    color_format: vk::Format,
    depth_format: Option<vk::Format>,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
    texture_slots: &[u16],
    depth_state: Option<GraphicsPipelineDepthState>,
) -> [u8; 32] {
    compute_pipeline_cache_key_full_for_color_formats(
        compatibility_key,
        &[color_format],
        depth_format,
        vertex_shader_digest,
        fragment_shader_digest,
        uniform_bindings,
        texture_slots,
        depth_state,
    )
}

fn map_guest_blend_operation(field: RawMethodValue) -> Result<vk::BlendOp, VulkanGraphicsExecutorError> {
    if field.valid == 0 || field.raw <= 1 || field.raw == 0x8006 {
        return Ok(vk::BlendOp::ADD);
    }
    match field.raw {
        2 | 0x800a => Ok(vk::BlendOp::SUBTRACT),
        3 | 0x800b => Ok(vk::BlendOp::REVERSE_SUBTRACT),
        4 | 0x8007 => Ok(vk::BlendOp::MIN),
        5 | 0x8008 => Ok(vk::BlendOp::MAX),
        other => Err(VulkanGraphicsExecutorError::UnsupportedGuestBlendOperation(other)),
    }
}

fn map_guest_blend_factor(field: RawMethodValue) -> Result<vk::BlendFactor, VulkanGraphicsExecutorError> {
    if field.valid == 0 {
        return Ok(vk::BlendFactor::ONE);
    }
    if field.raw & 0x4000 != 0 {
        // OpenGL enumerants are tagged by Maxwell bit 14. Do not conflate
        // GL's 0x300-series values with the D3D-style 1-based numbering.
        return match field.raw & !0x4000 {
            0 => Ok(vk::BlendFactor::ZERO),
            1 => Ok(vk::BlendFactor::ONE),
            0x300 => Ok(vk::BlendFactor::SRC_COLOR),
            0x301 => Ok(vk::BlendFactor::ONE_MINUS_SRC_COLOR),
            0x302 => Ok(vk::BlendFactor::SRC_ALPHA),
            0x303 => Ok(vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
            0x304 => Ok(vk::BlendFactor::DST_ALPHA),
            0x305 => Ok(vk::BlendFactor::ONE_MINUS_DST_ALPHA),
            0x306 => Ok(vk::BlendFactor::DST_COLOR),
            0x307 => Ok(vk::BlendFactor::ONE_MINUS_DST_COLOR),
            0x308 => Ok(vk::BlendFactor::SRC_ALPHA_SATURATE),
            // Constant factors require captured blend constants and dynamic
            // VK_DYNAMIC_STATE_BLEND_CONSTANTS.
            0x8001..=0x8004 => Err(VulkanGraphicsExecutorError::UnsupportedGuestBlendFactor(field.raw)),
            // Dual-source blending requires the device feature and secondary outputs.
            0x8900..=0x8903 | 0x88f9..=0x88fb | 0x8589 => {
                Err(VulkanGraphicsExecutorError::UnsupportedGuestBlendFactor(field.raw))
            }
            other => Err(VulkanGraphicsExecutorError::UnsupportedGuestBlendFactor(other)),
        };
    }
    match field.raw {
        0 => Ok(vk::BlendFactor::ONE),
        1 => Ok(vk::BlendFactor::ZERO),
        2 => Ok(vk::BlendFactor::ONE),
        3 => Ok(vk::BlendFactor::SRC_COLOR),
        4 => Ok(vk::BlendFactor::ONE_MINUS_SRC_COLOR),
        5 => Ok(vk::BlendFactor::SRC_ALPHA),
        6 => Ok(vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
        7 => Ok(vk::BlendFactor::DST_ALPHA),
        8 => Ok(vk::BlendFactor::ONE_MINUS_DST_ALPHA),
        9 => Ok(vk::BlendFactor::DST_COLOR),
        10 => Ok(vk::BlendFactor::ONE_MINUS_DST_COLOR),
        11 => Ok(vk::BlendFactor::SRC_ALPHA_SATURATE),
        // Constant factors require captured blend constants and dynamic state.
        14 | 15 => Err(VulkanGraphicsExecutorError::UnsupportedGuestBlendFactor(field.raw)),
        // Dual-source factors require the device feature and secondary outputs.
        16..=19 => Err(VulkanGraphicsExecutorError::UnsupportedGuestBlendFactor(field.raw)),
        other => Err(VulkanGraphicsExecutorError::UnsupportedGuestBlendFactor(other)),
    }
}

/// Maxwell exposes the same sixteen Boolean logic operations as the
/// OpenGL/Vulkan fixed-function logic-op set. Values are the GL enumerants
/// captured by the B197 method register.
fn map_guest_logic_operation(raw: u32) -> Result<vk::LogicOp, VulkanGraphicsExecutorError> {
    Ok(match raw {
        0x1500 => vk::LogicOp::CLEAR,
        0x1501 => vk::LogicOp::AND,
        0x1502 => vk::LogicOp::AND_REVERSE,
        0x1503 => vk::LogicOp::COPY,
        0x1504 => vk::LogicOp::AND_INVERTED,
        0x1505 => vk::LogicOp::NO_OP,
        0x1506 => vk::LogicOp::XOR,
        0x1507 => vk::LogicOp::OR,
        0x1508 => vk::LogicOp::NOR,
        0x1509 => vk::LogicOp::EQUIVALENT,
        0x150a => vk::LogicOp::INVERT,
        0x150b => vk::LogicOp::OR_REVERSE,
        0x150c => vk::LogicOp::COPY_INVERTED,
        0x150d => vk::LogicOp::OR_INVERTED,
        0x150e => vk::LogicOp::NAND,
        0x150f => vk::LogicOp::SET,
        other => return Err(VulkanGraphicsExecutorError::UnsupportedGuestLogicOp(other)),
    })
}

fn guest_color_mask_to_vk(raw: RawMethodValue) -> vk::ColorComponentFlags {
    let mask = if raw.valid == 0 { 0x1111 } else { raw.raw };
    let mut components = vk::ColorComponentFlags::empty();
    if mask & 0x000f != 0 { components |= vk::ColorComponentFlags::R; }
    if mask & 0x00f0 != 0 { components |= vk::ColorComponentFlags::G; }
    if mask & 0x0f00 != 0 { components |= vk::ColorComponentFlags::B; }
    if mask & 0xf000 != 0 { components |= vk::ColorComponentFlags::A; }
    components
}

/// Resolve the guest's common or per-target blend equation and intersect its
/// color mask with the actual SPH fragment output components for each RT slot.
pub fn translate_guest_color_blend_states(
    raw: RawColorBlendState,
    fragment_outputs: &[[bool; 4]; 8],
    color_formats: &[vk::Format],
) -> Result<Vec<GraphicsPipelineColorBlendState>, VulkanGraphicsExecutorError> {
    if color_formats.is_empty() || color_formats.len() > 8 {
        return Err(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget);
    }
    let logic_op_enable = raw.logic_op_enable.valid != 0 && raw.logic_op_enable.raw & 1 != 0;
    // Disabled logic operations do not consume the operation register. When
    // enabled, a never-written register has the Maxwell COPY default.
    let logic_op = if logic_op_enable {
        map_guest_logic_operation(if raw.logic_op.valid != 0 { raw.logic_op.raw } else { 0x1503 })?
    } else {
        vk::LogicOp::COPY
    };
    // When the selector register has not yet been written, retain the
    // explicitly captured per-target equations. An explicit zero selects
    // the common equation bank; a nonzero value selects each RT bank.
    let use_per_target_equations =
        raw.per_target_enabled.valid == 0 || raw.per_target_enabled.raw != 0;
    let common_mask = raw.color_mask_common.valid != 0 && raw.color_mask_common.raw != 0;
    let mut states = Vec::with_capacity(color_formats.len());
    for (slot, format) in color_formats.iter().copied().enumerate() {
        if format == vk::Format::UNDEFINED {
            states.push(GraphicsPipelineColorBlendState {
                logic_op_enable,
                logic_op,
                ..GraphicsPipelineColorBlendState::unused()
            });
            continue;
        }
        let guest_mask = if common_mask {
            raw.targets[0].color_mask
        } else {
            raw.targets[slot].color_mask
        };
        let mask = guest_color_mask_to_vk(guest_mask);
        let output = fragment_outputs[slot];
        let mut write_mask = vk::ColorComponentFlags::empty();
        for (enabled, component) in [
            (output[0], vk::ColorComponentFlags::R),
            (output[1], vk::ColorComponentFlags::G),
            (output[2], vk::ColorComponentFlags::B),
            (output[3], vk::ColorComponentFlags::A),
        ] {
            if enabled && mask.contains(component) {
                write_mask |= component;
            }
        }

        let target = raw.targets[slot];
        let blend_enable = target.blend_enable.valid != 0 && target.blend_enable.raw != 0;
        let equation = if use_per_target_equations {
            target.equation
        } else {
            raw.common_equation
        };
        if !blend_enable {
            states.push(GraphicsPipelineColorBlendState {
                blend_enable: false,
                logic_op_enable,
                logic_op,
                color_write_mask: write_mask,
                ..GraphicsPipelineColorBlendState::default_for_active_target()
            });
            continue;
        }
        let color_op = map_guest_blend_operation(equation.color_operation)?;
        let color_src = map_guest_blend_factor(equation.source_color_factor)?;
        let color_dst = map_guest_blend_factor(equation.destination_color_factor)?;
        // Maxwell's zero alpha fields mean "reuse the color equation/factor".
        let alpha_op_field = if equation.alpha_operation.raw == 0 {
            equation.color_operation
        } else {
            equation.alpha_operation
        };
        let alpha_src_field = if equation.source_alpha_factor.raw == 0 {
            equation.source_color_factor
        } else {
            equation.source_alpha_factor
        };
        let alpha_dst_field = if equation.destination_alpha_factor.raw == 0 {
            equation.destination_color_factor
        } else {
            equation.destination_alpha_factor
        };
        states.push(GraphicsPipelineColorBlendState {
            blend_enable: true,
            logic_op_enable,
            logic_op,
            color_write_mask: write_mask,
            src_color_blend_factor: color_src,
            dst_color_blend_factor: color_dst,
            color_blend_op: color_op,
            src_alpha_blend_factor: map_guest_blend_factor(alpha_src_field)?,
            dst_alpha_blend_factor: map_guest_blend_factor(alpha_dst_field)?,
            alpha_blend_op: map_guest_blend_operation(alpha_op_field)?,
        });
    }
    Ok(states)
}

fn compute_pipeline_cache_key_with_all_descriptors(
    compatibility_key: u64,
    color_format: vk::Format,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
    texture_slots: &[u16],
) -> [u8; 32] {
    compute_pipeline_cache_key_full(
        compatibility_key, color_format, None, vertex_shader_digest,
        fragment_shader_digest, uniform_bindings, texture_slots, None,
    )
}

fn spirv_digest(module: &SpirvShaderModule) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(&(module.words().len() as u64).to_le_bytes());
    for word in module.words() {
        hash.update(&word.to_le_bytes());
    }
    hash.finalize()
}

/// Generates a real Maxwell B197 FIFO_DMA pushbuffer encoding an indexed RGB
/// triangle draw, together with backing guest vertex and index buffers.
///
/// This is a bring-up diagnostic fixture used by both host unit tests and the
/// Rust `NativeActivity` shell to prove end-to-end decoding from raw Maxwell
/// command-stream packets through `MaxwellCommandProcessorState` and into real
/// `vkCmdDrawIndexed` execution. It is NOT commercial game content.
pub struct MaxwellBringupTriangleFixture {
    pub vertex_gpu_va: u64,
    pub index_gpu_va: u64,
    pub vertex_bytes: Vec<u8>,
    pub index_bytes: Vec<u8>,
    pub pushbuffer_words: Vec<u32>,
}

impl MaxwellBringupTriangleFixture {
    pub fn new() -> Self {
        let vertex_gpu_va = 0x20_0000u64;
        let index_gpu_va = 0x21_0000u64;

        // 3 vertices: vec3 position (NDC) + vec4 RGBA color (stride = 28 bytes).
        let vertices: [[f32; 7]; 3] = [
            [0.0, -0.58, 0.0, 1.0, 0.25, 0.20, 1.0],
            [0.58, 0.52, 0.0, 0.20, 0.90, 0.45, 1.0],
            [-0.58, 0.52, 0.0, 0.25, 0.55, 1.0, 1.0],
        ];
        let mut vertex_bytes = Vec::with_capacity(vertices.len() * 28);
        for v in vertices {
            for component in v {
                vertex_bytes.extend_from_slice(&component.to_le_bytes());
            }
        }
        let indices: [u16; 3] = [0, 1, 2];
        // Include 2 trailing bytes so the conservative strict end boundary
        // (end < index_limit_address) stays inside the mapped guest buffer.
        let mut index_bytes = Vec::with_capacity(indices.len() * 2 + 2);
        for idx in indices {
            index_bytes.extend_from_slice(&idx.to_le_bytes());
        }
        index_bytes.extend_from_slice(&0u16.to_le_bytes());

        let mut pushbuffer_words = Vec::new();
        let push_inc = |words: &mut Vec<u32>, method: u16, values: &[u32]| {
            let header = (PACKET_INCREMENTING << 29)
                | ((values.len() as u32) << 16)
                | u32::from(method >> 2);
            words.push(header);
            words.extend_from_slice(values);
        };
        let push_imm = |words: &mut Vec<u32>, method: u16, value: u32| {
            let header = (PACKET_IMMEDIATE << 29) | (value << 16) | u32::from(method >> 2);
            words.push(header);
        };

        // Bind subchannel 0 to Maxwell 3D class 0xB197.
        push_inc(&mut pushbuffer_words, 0x0000, &[0xb197]);

        // Vertex stream 0: base=0x1c00 (stride=0x10), limit base=0x1f00 (stride=0x08).
        let vertex_limit = vertex_gpu_va + vertex_bytes.len() as u64 - 1;
        // Format word: enabled (bit 12 = 0x1000) | stride (bits 0..12 = 28).
        push_inc(&mut pushbuffer_words, 0x1c00, &[0x1000 | 28]);
        push_inc(
            &mut pushbuffer_words,
            0x1c04,
            &[(vertex_gpu_va >> 32) as u32, vertex_gpu_va as u32],
        );
        push_inc(
            &mut pushbuffer_words,
            0x1f00,
            &[(vertex_limit >> 32) as u32, vertex_limit as u32],
        );
        // Non-instanced stream 0: K_VERTEX_ARRAY_PER_INSTANCE (method 0x1880) = 0.
        push_imm(&mut pushbuffer_words, 0x1880, 0);

        // Attribute 0: buffer 0, offset 0, componentFormat 0x02 (R32G32B32), numericType 7 (FLOAT).
        let attr0 = (0x02u32 << 21) | (7u32 << 27);
        // Attribute 1: buffer 0, offset 12, componentFormat 0x01 (R32G32B32A32), numericType 7 (FLOAT).
        let attr1 = (12u32 << 7) | (0x01u32 << 21) | (7u32 << 27);
        // K_VERTEX_ATTRIBUTES starts at method 0x1160.
        push_inc(&mut pushbuffer_words, 0x1160, &[attr0, attr1]);

        // Index buffer: addr=0x17c8/0x17cc, limit=0x17d0/0x17d4, size=0x17d8 (1=U16).
        let index_limit = index_gpu_va + index_bytes.len() as u64 - 1;
        push_inc(
            &mut pushbuffer_words,
            0x17c8,
            &[
                (index_gpu_va >> 32) as u32,
                index_gpu_va as u32,
                (index_limit >> 32) as u32,
                index_limit as u32,
                1,
            ],
        );
        // VertexBegin = TriangleList (4), DrawElementsFirst = 0, DrawElementsCount = 3.
        push_imm(&mut pushbuffer_words, 0x1618, 4);
        push_imm(&mut pushbuffer_words, 0x17dc, 0);
        push_imm(&mut pushbuffer_words, 0x17e0, 3);

        Self {
            vertex_gpu_va,
            index_gpu_va,
            vertex_bytes,
            index_bytes,
            pushbuffer_words,
        }
    }

    pub fn decode_and_stage(
        &self,
        limits: &GraphicsDeviceLimits,
    ) -> Result<StagedGraphicsDrawBatch, String> {
        let mut processor = MaxwellCommandProcessorState::new();
        processor
            .process_pushbuffer(&self.pushbuffer_words)
            .map_err(|e| format!("pushbuffer decode: {e:?}"))?;
        let events = processor.take_draw_events();
        if events.len() != 1 {
            return Err(format!("expected 1 draw event, got {}", events.len()));
        }
        let reader = SliceGpuMemoryReader {
            vertex_va: self.vertex_gpu_va,
            vertex_bytes: &self.vertex_bytes,
            index_va: self.index_gpu_va,
            index_bytes: &self.index_bytes,
        };
        let description = crate::maxwell_vulkan_draw_description::build_maxwell_vulkan_draw_description(
            &events[0],
            &reader,
        )
        .map_err(|e| format!("draw description: {e:?}"))?;
        let plan = build_vulkan_draw_command_plan(&description, limits)
            .map_err(|e| format!("draw plan: {e:?}"))?;
        validate_bootstrap_passthrough_inputs(&plan)
            .map_err(|e| format!("shader input contract: {e:?}"))?;
        let mut staging_bytes = vec![0u8; plan.total_staging_bytes as usize];
        stage_draw_buffers(&plan, &reader, &mut staging_bytes)
            .map_err(|e| format!("stage buffers: {e:?}"))?;
        Ok(StagedGraphicsDrawBatch {
            draws: vec![StagedGraphicsDraw {
                plan,
                upload_offset: 0,
                guest_shaders: None,
                uniform_buffers: Vec::new(),
                sampled_textures: Vec::new(),
                render_state: events[0].render_state,
                render_target_state: events[0].render_target_state,
                render_target: None,
                render_target_memory: None,
            }],
            staging_bytes,
        })
    }
}

impl Default for MaxwellBringupTriangleFixture {
    fn default() -> Self {
        Self::new()
    }
}

struct SliceGpuMemoryReader<'a> {
    vertex_va: u64,
    vertex_bytes: &'a [u8],
    index_va: u64,
    index_bytes: &'a [u8],
}

impl SliceGpuMemoryReader<'_> {
    fn resolve(&self, gpu_va: u64, len: usize) -> Result<(&[u8], GuestGpuBufferIdentity, u64), ()> {
        for (handle, base, bytes) in [
            (1u32, self.vertex_va, self.vertex_bytes),
            (2u32, self.index_va, self.index_bytes),
        ] {
            if let Some(rel) = gpu_va.checked_sub(base) {
                let start = usize::try_from(rel).map_err(|_| ())?;
                let end = start.checked_add(len).ok_or(())?;
                if end <= bytes.len() {
                    return Ok((
                        &bytes[start..end],
                        GuestGpuBufferIdentity {
                            memory_handle: handle,
                            allocation_generation: 1,
                            allocation_offset: rel,
                        },
                        1,
                    ));
                }
            }
        }
        Err(())
    }
}

impl GuestGpuMemoryReader for SliceGpuMemoryReader<'_> {
    type Error = ();

    fn identity_and_revision(
        &self,
        gpu_va: u64,
        byte_len: usize,
    ) -> Result<(GuestGpuBufferIdentity, u64), Self::Error> {
        let (_, identity, revision) = self.resolve(gpu_va, byte_len)?;
        Ok((identity, revision))
    }

    fn read_with_identity_and_revision(
        &self,
        gpu_va: u64,
        expected: GuestGpuBufferIdentity,
        output: &mut [u8],
    ) -> Result<u64, Self::Error> {
        let (slice, identity, revision) = self.resolve(gpu_va, output.len())?;
        if identity != expected {
            return Err(());
        }
        output.copy_from_slice(slice);
        Ok(revision)
    }
}

#[derive(Debug)]
pub enum VulkanGraphicsExecutorError {
    Spirv(SpirvEmitError),
    Vulkan(vk::Result),
    NoHostVisibleMemoryType,
    UploadBudgetExceeded,
    PipelineCacheFull,
    ShaderModuleCacheFull,
    Plan(VulkanGraphicsPlanError),
    InvalidViewportExtent,
    ArithmeticOverflow,
    MissingGuestShaderForDraw,
    MissingNativeResourceBinding,
    InvalidNativeResourceBinding,
    DescriptorPoolExhausted,
    DescriptorLayoutCacheFull,
    UnsupportedGuestRenderTarget,
    UnsupportedGuestLogicOp(u32),
    GuestLogicOpFeatureUnavailable,
    InconsistentGuestLogicOpState,
    UnsupportedGuestBlendFactor(u32),
    UnsupportedGuestBlendOperation(u32),
    GuestDepthFormatMismatch,
    GuestRenderTargetPathRequired,
}

impl From<vk::Result> for VulkanGraphicsExecutorError {
    fn from(error: vk::Result) -> Self {
        Self::Vulkan(error)
    }
}

impl From<SpirvEmitError> for VulkanGraphicsExecutorError {
    fn from(error: SpirvEmitError) -> Self {
        Self::Spirv(error)
    }
}

impl From<VulkanGraphicsPlanError> for VulkanGraphicsExecutorError {
    fn from(error: VulkanGraphicsPlanError) -> Self {
        Self::Plan(error)
    }
}

struct OwnedCachedShaderModule {
    device: Arc<Device>,
    words: Vec<u32>,
    module: vk::ShaderModule,
}

impl Drop for OwnedCachedShaderModule {
    fn drop(&mut self) {
        unsafe {
            if self.module != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.module, None);
            }
        }
    }
}

struct OwnedDescriptorSetLayout {
    device: Arc<Device>,
    layout: vk::DescriptorSetLayout,
}

impl Drop for OwnedDescriptorSetLayout {
    fn drop(&mut self) {
        unsafe {
            if self.layout != vk::DescriptorSetLayout::null() {
                self.device.destroy_descriptor_set_layout(self.layout, None);
            }
        }
    }
}

struct OwnedGraphicsPipeline {
    device: Arc<Device>,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

impl Drop for OwnedGraphicsPipeline {
    fn drop(&mut self) {
        unsafe {
            if self.pipeline != vk::Pipeline::null() {
                self.device.destroy_pipeline(self.pipeline, None);
            }
            if self.layout != vk::PipelineLayout::null() {
                self.device.destroy_pipeline_layout(self.layout, None);
            }
        }
    }
}

struct StagingUploadBuffer {
    device: Arc<Device>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *mut u8,
    capacity: u64,
    coherent: bool,
    non_coherent_atom_size: u64,
}

// SAFETY: Access to `mapped` is strictly serialized behind `&mut self`.
unsafe impl Send for StagingUploadBuffer {}

impl StagingUploadBuffer {
    fn find_memory_type(
        properties: &vk::PhysicalDeviceMemoryProperties,
        type_bits: u32,
    ) -> Option<(u32, bool)> {
        let required = vk::MemoryPropertyFlags::HOST_VISIBLE;
        let preferred = required | vk::MemoryPropertyFlags::HOST_COHERENT;
        let count = properties.memory_type_count as usize;
        for index in 0..count {
            let flags = properties.memory_types[index].property_flags;
            if (type_bits & (1u32 << index)) != 0 && flags.contains(preferred) {
                return Some((index as u32, true));
            }
        }
        for index in 0..count {
            let flags = properties.memory_types[index].property_flags;
            if (type_bits & (1u32 << index)) != 0 && flags.contains(required) {
                return Some((index as u32, false));
            }
        }
        None
    }

    fn create(
        device: Arc<Device>,
        memory_properties: &vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        requested_capacity: u64,
    ) -> Result<Self, VulkanGraphicsExecutorError> {
        let atom = non_coherent_atom_size.max(1);
        let capacity = align_up_u64(requested_capacity.max(4096), atom)
            .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        if capacity > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
            return Err(VulkanGraphicsExecutorError::UploadBudgetExceeded);
        }
        let buffer_info = vk::BufferCreateInfo::default()
            .size(capacity)
            .usage(vk::BufferUsageFlags::VERTEX_BUFFER | vk::BufferUsageFlags::INDEX_BUFFER | vk::BufferUsageFlags::UNIFORM_BUFFER)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { device.create_buffer(&buffer_info, None)? };
        let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
        let Some((memory_type_index, coherent)) =
            Self::find_memory_type(memory_properties, requirements.memory_type_bits)
        else {
            unsafe { device.destroy_buffer(buffer, None); }
            return Err(VulkanGraphicsExecutorError::NoHostVisibleMemoryType);
        };
        let alloc_size = align_up_u64(requirements.size.max(capacity), atom)
            .ok_or_else(|| {
                unsafe { device.destroy_buffer(buffer, None); }
                VulkanGraphicsExecutorError::ArithmeticOverflow
            })?;
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(alloc_size)
            .memory_type_index(memory_type_index);
        let memory = match unsafe { device.allocate_memory(&alloc_info, None) } {
            Ok(mem) => mem,
            Err(error) => {
                unsafe { device.destroy_buffer(buffer, None); }
                return Err(error.into());
            }
        };
        if let Err(error) = unsafe { device.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                device.free_memory(memory, None);
                device.destroy_buffer(buffer, None);
            }
            return Err(error.into());
        }
        let mapped = match unsafe {
            device.map_memory(memory, 0, alloc_size, vk::MemoryMapFlags::empty())
        } {
            Ok(ptr) => ptr.cast::<u8>(),
            Err(error) => {
                unsafe {
                    device.free_memory(memory, None);
                    device.destroy_buffer(buffer, None);
                }
                return Err(error.into());
            }
        };
        Ok(Self {
            device,
            buffer,
            memory,
            mapped,
            capacity,
            coherent,
            non_coherent_atom_size: atom,
        })
    }

    fn upload(&mut self, bytes: &[u8]) -> Result<(), VulkanGraphicsExecutorError> {
        let len = bytes.len() as u64;
        if len > self.capacity {
            return Err(VulkanGraphicsExecutorError::UploadBudgetExceeded);
        }
        if !bytes.is_empty() {
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.mapped, bytes.len());
            }
            if !self.coherent {
                let aligned = align_up_u64(len, self.non_coherent_atom_size)
                    .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
                let range = [vk::MappedMemoryRange::default()
                    .memory(self.memory)
                    .offset(0)
                    .size(aligned)];
                unsafe { self.device.flush_mapped_memory_ranges(&range)?; }
            }
        }
        Ok(())
    }
}

impl Drop for StagingUploadBuffer {
    fn drop(&mut self) {
        unsafe {
            if self.memory != vk::DeviceMemory::null() {
                self.device.unmap_memory(self.memory);
            }
            if self.buffer != vk::Buffer::null() {
                self.device.destroy_buffer(self.buffer, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                self.device.free_memory(self.memory, None);
            }
        }
    }
}

/// Device-owned Vulkan graphics pipeline cache and reusable upload buffer.
///
/// Must be dropped **before** its originating `VkDevice` is destroyed.
pub struct VulkanGraphicsDrawExecutor {
    device: Arc<Device>,
    supports_logic_op: bool,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    non_coherent_atom_size: u64,
    vertex_module: vk::ShaderModule,
    fragment_module: vk::ShaderModule,
    vertex_digest: [u8; 32],
    fragment_digest: [u8; 32],
    descriptor_pool: vk::DescriptorPool,
    allocated_descriptor_sets: u32,
    allocated_uniform_descriptors: u32,
    allocated_sampled_image_descriptors: u32,
    descriptor_set_layouts: BTreeMap<Vec<u8>, OwnedDescriptorSetLayout>,
    sampler_set_layouts: BTreeMap<Vec<u16>, OwnedDescriptorSetLayout>,
    guest_shader_modules: BTreeMap<[u8; 32], OwnedCachedShaderModule>,
    pipelines: BTreeMap<[u8; 32], OwnedGraphicsPipeline>,
    upload_buffer: StagingUploadBuffer,
}

impl VulkanGraphicsDrawExecutor {
    pub fn create(
        device: Arc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        initial_upload_capacity: u64,
    ) -> Result<Self, VulkanGraphicsExecutorError> {
        Self::create_with_logic_op_support(
            device,
            memory_properties,
            non_coherent_atom_size,
            initial_upload_capacity,
            false,
        )
    }

    pub fn create_with_logic_op_support(
        device: Arc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        initial_upload_capacity: u64,
        supports_logic_op: bool,
    ) -> Result<Self, VulkanGraphicsExecutorError> {
        let pair = emit_bootstrap_graphics_shader_pair()?;
        let vertex_digest = spirv_digest(&pair.vertex);
        let fragment_digest = spirv_digest(&pair.fragment);

        let create_module = |spirv: &SpirvShaderModule| -> Result<vk::ShaderModule, vk::Result> {
            let info = vk::ShaderModuleCreateInfo::default().code(spirv.words());
            unsafe { device.create_shader_module(&info, None) }
        };
        let vertex_module = create_module(&pair.vertex)?;
        let fragment_module = match create_module(&pair.fragment) {
            Ok(module) => module,
            Err(error) => {
                unsafe { device.destroy_shader_module(vertex_module, None); }
                return Err(error.into());
            }
        };
        let pool_sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(MAX_DESCRIPTOR_POOL_UNIFORM_BUFFERS),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(MAX_DESCRIPTOR_POOL_SAMPLED_IMAGES),
        ];
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(MAX_DESCRIPTOR_POOL_SETS)
            .pool_sizes(&pool_sizes);
        let descriptor_pool = match unsafe { device.create_descriptor_pool(&pool_info, None) } {
            Ok(pool) => pool,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(fragment_module, None);
                    device.destroy_shader_module(vertex_module, None);
                }
                return Err(error.into());
            }
        };
        let upload_buffer = match StagingUploadBuffer::create(
            Arc::clone(&device),
            &memory_properties,
            non_coherent_atom_size,
            initial_upload_capacity,
        ) {
            Ok(buffer) => buffer,
            Err(error) => {
                unsafe {
                    device.destroy_descriptor_pool(descriptor_pool, None);
                    device.destroy_shader_module(fragment_module, None);
                    device.destroy_shader_module(vertex_module, None);
                }
                return Err(error);
            }
        };

        Ok(Self {
            device,
            supports_logic_op,
            memory_properties,
            non_coherent_atom_size: non_coherent_atom_size.max(1),
            vertex_module,
            fragment_module,
            vertex_digest,
            fragment_digest,
            descriptor_pool,
            allocated_descriptor_sets: 0,
            allocated_uniform_descriptors: 0,
            allocated_sampled_image_descriptors: 0,
            descriptor_set_layouts: BTreeMap::new(),
            sampler_set_layouts: BTreeMap::new(),
            guest_shader_modules: BTreeMap::new(),
            pipelines: BTreeMap::new(),
            upload_buffer,
        })
    }

    pub fn cached_pipeline_count(&self) -> usize {
        self.pipelines.len()
    }

    pub fn cached_guest_shader_module_count(&self) -> usize {
        self.guest_shader_modules.len()
    }

    /// Reset frame-scoped descriptor allocations. The caller must have waited
    /// for the single in-flight graphics fence before invoking this method.
    pub fn reset_frame_descriptors(&mut self) -> Result<(), VulkanGraphicsExecutorError> {
        if self.allocated_descriptor_sets != 0 {
            unsafe {
                self.device.reset_descriptor_pool(
                    self.descriptor_pool,
                    vk::DescriptorPoolResetFlags::empty(),
                )?;
            }
            self.allocated_descriptor_sets = 0;
            self.allocated_uniform_descriptors = 0;
            self.allocated_sampled_image_descriptors = 0;
        }
        Ok(())
    }

    fn ensure_uniform_set_layout(
        &mut self,
        bindings: &[u8],
    ) -> Result<vk::DescriptorSetLayout, VulkanGraphicsExecutorError> {
        if let Some(existing) = self.descriptor_set_layouts.get(bindings) {
            return Ok(existing.layout);
        }
        if self.descriptor_set_layouts.len() >= MAX_CACHED_DESCRIPTOR_SET_LAYOUTS {
            return Err(VulkanGraphicsExecutorError::DescriptorLayoutCacheFull);
        }
        let layout_bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = bindings
            .iter()
            .map(|&binding| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(u32::from(binding))
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            })
            .collect();
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&layout_bindings);
        let layout = unsafe { self.device.create_descriptor_set_layout(&info, None)? };
        self.descriptor_set_layouts.insert(
            bindings.to_vec(),
            OwnedDescriptorSetLayout { device: Arc::clone(&self.device), layout },
        );
        Ok(layout)
    }

    fn allocate_and_write_uniform_descriptor_set(
        &mut self,
        layout: vk::DescriptorSetLayout,
        bindings: &[StagedUniformBufferBinding],
    ) -> Result<vk::DescriptorSet, VulkanGraphicsExecutorError> {
        if bindings.is_empty()
            || self.allocated_descriptor_sets >= MAX_DESCRIPTOR_POOL_SETS
            || self.allocated_uniform_descriptors.saturating_add(bindings.len() as u32)
                > MAX_DESCRIPTOR_POOL_UNIFORM_BUFFERS
        {
            return Err(VulkanGraphicsExecutorError::DescriptorPoolExhausted);
        }
        let layouts = [layout];
        let allocate = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.descriptor_pool)
            .set_layouts(&layouts);
        let descriptor_sets = unsafe { self.device.allocate_descriptor_sets(&allocate)? };
        let set = descriptor_sets[0];
        self.allocated_descriptor_sets += 1;
        self.allocated_uniform_descriptors += bindings.len() as u32;
        let infos: Vec<vk::DescriptorBufferInfo> = bindings
            .iter()
            .map(|binding| {
                vk::DescriptorBufferInfo::default()
                    .buffer(self.upload_buffer.buffer)
                    .offset(binding.offset)
                    .range(binding.range)
            })
            .collect();
        let writes: Vec<vk::WriteDescriptorSet<'_>> = bindings
            .iter()
            .enumerate()
            .map(|(index, binding)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(u32::from(binding.binding))
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .buffer_info(&infos[index..index + 1])
            })
            .collect();
        unsafe { self.device.update_descriptor_sets(&writes, &[]); }
        Ok(set)
    }

    fn ensure_sampler_set_layout(
        &mut self,
        texture_slots: &[u16],
    ) -> Result<vk::DescriptorSetLayout, VulkanGraphicsExecutorError> {
        if let Some(existing) = self.sampler_set_layouts.get(texture_slots) {
            return Ok(existing.layout);
        }
        if self.sampler_set_layouts.len() >= MAX_CACHED_DESCRIPTOR_SET_LAYOUTS {
            return Err(VulkanGraphicsExecutorError::DescriptorLayoutCacheFull);
        }
        let bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = texture_slots
            .iter()
            .map(|&slot| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(u32::from(slot))
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            })
            .collect();
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        let layout = unsafe { self.device.create_descriptor_set_layout(&info, None)? };
        self.sampler_set_layouts.insert(
            texture_slots.to_vec(),
            OwnedDescriptorSetLayout { device: Arc::clone(&self.device), layout },
        );
        Ok(layout)
    }

    fn allocate_and_write_sampler_descriptor_set(
        &mut self,
        layout: vk::DescriptorSetLayout,
        textures: &[StagedSampledTextureBinding],
    ) -> Result<vk::DescriptorSet, VulkanGraphicsExecutorError> {
        let needed = u32::try_from(textures.len())
            .map_err(|_| VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        if needed == 0
            || self.allocated_descriptor_sets >= MAX_DESCRIPTOR_POOL_SETS
            || self.allocated_sampled_image_descriptors.saturating_add(needed)
                > MAX_DESCRIPTOR_POOL_SAMPLED_IMAGES
        {
            return Err(VulkanGraphicsExecutorError::DescriptorPoolExhausted);
        }
        let layouts = [layout];
        let allocate = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.descriptor_pool)
            .set_layouts(&layouts);
        let sets = unsafe { self.device.allocate_descriptor_sets(&allocate)? };
        let set = sets[0];
        self.allocated_descriptor_sets += 1;
        self.allocated_sampled_image_descriptors += needed;
        let infos: Vec<vk::DescriptorImageInfo> = textures
            .iter()
            .map(|texture| vk::DescriptorImageInfo::default()
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .image_view(texture.image.image_view())
                .sampler(texture.sampler.sampler()))
            .collect();
        let writes: Vec<vk::WriteDescriptorSet<'_>> = textures
            .iter()
            .enumerate()
            .map(|(index, texture)| vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(u32::from(texture.slot))
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&infos[index..index + 1]))
            .collect();
        unsafe { self.device.update_descriptor_sets(&writes, &[]); }
        Ok(set)
    }

    /// Destroys cached pipelines before swapchain/render-pass teardown if the
    /// render-pass compatibility contract changes.
    pub fn clear_pipelines(&mut self) {
        self.pipelines.clear();
    }

    /// Destroys cached pipelines and then cached guest shader modules while the
    /// originating `VkDevice` is still live.
    pub fn clear_guest_caches(&mut self) {
        self.pipelines.clear();
        if self.allocated_descriptor_sets != 0 {
            let _ = self.reset_frame_descriptors();
        }
        self.descriptor_set_layouts.clear();
        self.sampler_set_layouts.clear();
        self.guest_shader_modules.clear();
    }

    fn get_or_create_guest_shader_module(
        &mut self,
        spirv: &SpirvShaderModule,
        expected_digest: [u8; 32],
    ) -> Result<(vk::ShaderModule, [u8; 32]), VulkanGraphicsExecutorError> {
        spirv.validate()?;
        let digest = spirv_digest(spirv);
        if digest != expected_digest {
            return Err(SpirvEmitError::InvalidHeader.into());
        }
        if let Some(existing) = self.guest_shader_modules.get(&digest) {
            if existing.words.as_slice() == spirv.words() {
                return Ok((existing.module, digest));
            }
            return Err(VulkanGraphicsExecutorError::ShaderModuleCacheFull);
        }
        if self.guest_shader_modules.len() >= MAX_CACHED_GUEST_SHADER_MODULES {
            return Err(VulkanGraphicsExecutorError::ShaderModuleCacheFull);
        }
        let info = vk::ShaderModuleCreateInfo::default().code(spirv.words());
        let module = unsafe { self.device.create_shader_module(&info, None)? };
        self.guest_shader_modules.insert(
            digest,
            OwnedCachedShaderModule {
                device: Arc::clone(&self.device),
                words: spirv.words().to_vec(),
                module,
            },
        );
        Ok((module, digest))
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_pipeline(
        &mut self,
        plan: &VulkanDrawCommandPlan,
        color_formats: &[vk::Format],
        render_pass: vk::RenderPass,
        vertex_module: vk::ShaderModule,
        vertex_digest: [u8; 32],
        fragment_module: vk::ShaderModule,
        fragment_digest: [u8; 32],
        uniform_bindings: &[u8],
        uniform_set_layout: Option<vk::DescriptorSetLayout>,
        texture_slots: &[u16],
        sampler_set_layout: Option<vk::DescriptorSetLayout>,
        depth_format: Option<vk::Format>,
        depth_state: Option<GraphicsPipelineDepthState>,
        color_blend_states: &[GraphicsPipelineColorBlendState],
    ) -> Result<(vk::PipelineLayout, vk::Pipeline), VulkanGraphicsExecutorError> {
        if color_formats.is_empty() {
            return Err(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget);
        }
        if color_blend_states.len() != color_formats.len() {
            return Err(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget);
        }
        // Vulkan exposes one logic operation for the whole subpass. Keep the
        // global guest state identical on every attachment and reject malformed
        // callers instead of silently applying RT0's state to the remaining RTs.
        let logic_state = color_blend_states[0];
        if color_blend_states.iter().any(|state| {
            state.logic_op_enable != logic_state.logic_op_enable
                || state.logic_op != logic_state.logic_op
        }) {
            return Err(VulkanGraphicsExecutorError::InconsistentGuestLogicOpState);
        }
        if logic_state.logic_op_enable && !self.supports_logic_op {
            return Err(VulkanGraphicsExecutorError::GuestLogicOpFeatureUnavailable);
        }
        let key = compute_pipeline_cache_key_full_for_color_formats_and_blend(
            plan.compatibility_key, color_formats, depth_format, vertex_digest,
            fragment_digest, uniform_bindings, texture_slots, depth_state,
            color_blend_states,
        );
        if let Some(existing) = self.pipelines.get(&key) {
            return Ok((existing.layout, existing.pipeline));
        }
        if self.pipelines.len() >= MAX_CACHED_GRAPHICS_PIPELINES {
            return Err(VulkanGraphicsExecutorError::PipelineCacheFull);
        }

        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vertex_module)
                .name(c"main"),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(fragment_module)
                .name(c"main"),
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&plan.bindings)
            .vertex_attribute_descriptions(&plan.attributes);
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(plan.topology)
            .primitive_restart_enable(false);
        // Dynamic viewport/scissor avoids rebuilding pipelines on orientation
        // changes and keeps Adreno 810 driver memory steady.
        let viewport_state = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let rasterizer = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .line_width(1.0)
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE);
        let multisampling = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let depth_stencil = depth_format.map(|_| {
            let state = depth_state.unwrap_or(GraphicsPipelineDepthState {
                depth_test_enable: false,
                depth_write_enable: false,
                compare_op: vk::CompareOp::ALWAYS,
                stencil_test_enable: false,
                front: vk::StencilOpState::default(),
                back: vk::StencilOpState::default(),
            });
            vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(state.depth_test_enable)
                .depth_write_enable(state.depth_write_enable)
                .depth_compare_op(state.compare_op)
                .stencil_test_enable(state.stencil_test_enable)
                .front(state.front)
                .back(state.back)
        });
        // Preserve the shader's RT0..RT7 locations, including unused holes.
        let color_blend_attachments: Vec<vk::PipelineColorBlendAttachmentState> =
            color_blend_states.iter().map(|state| {
                vk::PipelineColorBlendAttachmentState::default()
                    .blend_enable(state.blend_enable)
                    .src_color_blend_factor(state.src_color_blend_factor)
                    .dst_color_blend_factor(state.dst_color_blend_factor)
                    .color_blend_op(state.color_blend_op)
                    .src_alpha_blend_factor(state.src_alpha_blend_factor)
                    .dst_alpha_blend_factor(state.dst_alpha_blend_factor)
                    .alpha_blend_op(state.alpha_blend_op)
                    .color_write_mask(state.color_write_mask)
            }).collect();
        let color_blending = vk::PipelineColorBlendStateCreateInfo::default()
            .logic_op_enable(logic_state.logic_op_enable)
            .logic_op(logic_state.logic_op)
            .attachments(&color_blend_attachments);
        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

        let mut set_layouts: Vec<vk::DescriptorSetLayout> = Vec::with_capacity(2);
        if uniform_set_layout.is_some() || sampler_set_layout.is_some() {
            // GLSL/SPIR-V uses set=1 for sampled images. Vulkan requires set=0
            // to exist even when the guest shader has no UBOs.
            let set0 = match uniform_set_layout {
                Some(layout) => layout,
                None => self.ensure_uniform_set_layout(&[])?,
            };
            set_layouts.push(set0);
        }
        if let Some(layout) = sampler_set_layout {
            set_layouts.push(layout);
        }
        let layout_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts);
        let layout = unsafe {
            self.device.create_pipeline_layout(&layout_info, None)?
        };
        let pipeline_info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&rasterizer)
            .multisample_state(&multisampling)
            .color_blend_state(&color_blending)
            .dynamic_state(&dynamic_state)
            .layout(layout)
            .render_pass(render_pass)
            .subpass(0);
        let pipeline_info = match depth_stencil.as_ref() {
            Some(state) => pipeline_info.depth_stencil_state(state),
            None => pipeline_info,
        };
        let pipeline_info = [pipeline_info];
        let pipeline = match unsafe {
            self.device
                .create_graphics_pipelines(vk::PipelineCache::null(), &pipeline_info, None)
        } {
            Ok(mut created) => created.remove(0),
            Err((_, error)) => {
                unsafe { self.device.destroy_pipeline_layout(layout, None); }
                return Err(error.into());
            }
        };
        self.pipelines.insert(
            key,
            OwnedGraphicsPipeline {
                device: Arc::clone(&self.device),
                layout,
                pipeline,
            },
        );
        Ok((layout, pipeline))
    }

    fn ensure_upload_capacity(&mut self, required: u64) -> Result<(), VulkanGraphicsExecutorError> {
        if required <= self.upload_buffer.capacity {
            return Ok(());
        }
        if required > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
            return Err(VulkanGraphicsExecutorError::UploadBudgetExceeded);
        }
        let next_cap = self
            .upload_buffer
            .capacity
            .saturating_mul(2)
            .max(required)
            .min(MAX_GRAPHICS_DRAW_UPLOAD_BYTES);
        // Only called while the single in-flight frame fence is signaled.
        let replacement = StagingUploadBuffer::create(
            Arc::clone(&self.device),
            &self.memory_properties,
            self.non_coherent_atom_size,
            next_cap,
        )?;
        self.upload_buffer = replacement;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn native_binding_for_upload<'a>(
        spec: &GuestBufferUploadSpec,
        bindings: &'a [NativeGpuBufferBinding],
    ) -> Result<&'a NativeGpuBufferBinding, VulkanGraphicsExecutorError> {
        let binding = bindings.iter().find(|binding| {
            binding.guest_identity == spec.identity
                && binding.byte_len == spec.byte_len
                && binding.content_revision == spec.content_revision
        }).ok_or(VulkanGraphicsExecutorError::MissingNativeResourceBinding)?;
        if binding.allocation.validate().is_err()
            || !binding.allocation.access.permits(crate::parallel_runtime_contracts::ResourceAccess::ReadOnly)
            || spec.byte_len > binding.allocation.byte_len
        {
            return Err(VulkanGraphicsExecutorError::InvalidNativeResourceBinding);
        }
        let end = binding.buffer_offset.checked_add(spec.byte_len)
            .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        if binding.buffer == vk::Buffer::null()
            || spec.byte_len == 0
            || end > binding.backing_byte_len
        {
            return Err(VulkanGraphicsExecutorError::InvalidNativeResourceBinding);
        }
        Ok(binding)
    }

    fn validate_native_batch(
        batch: StagedGraphicsDrawBatchView<'_>,
        bindings: &[NativeGpuBufferBinding],
    ) -> Result<(), VulkanGraphicsExecutorError> {
        for draw in batch.draws {
            for spec in &draw.plan.vertex_uploads {
                let _ = Self::native_binding_for_upload(spec, bindings)?;
            }
            if let Some(spec) = &draw.plan.index_upload {
                let _ = Self::native_binding_for_upload(spec, bindings)?;
            }
        }
        Ok(())
    }

    fn record_draws_inner(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_formats: &[vk::Format],
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: StagedGraphicsDrawBatchView<'_>,
        default_guest_shaders: Option<&CompiledGuestGraphicsShaderPair>,
        native_buffers: Option<&[NativeGpuBufferBinding]>,
        depth_attachment_format: Option<vk::Format>,
        guest_render_target_pass: bool,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        if batch.draws.iter().any(|draw| draw.guest_shaders.is_some())
            && default_guest_shaders.is_none()
            && batch.draws.iter().any(|draw| draw.guest_shaders.is_none())
        {
            return Err(VulkanGraphicsExecutorError::MissingGuestShaderForDraw);
        }
        // The native-buffer entry point is reserved for authenticated live guest
        // batches. Bootstrap passthrough shaders are only valid for the explicit
        // bring-up fixture path and must never stand in for a missing guest shader.
        if native_buffers.is_some()
            && batch.draws.iter().any(|draw| draw.guest_shaders.is_none())
        {
            return Err(VulkanGraphicsExecutorError::MissingGuestShaderForDraw);
        }
        // Live guest draws execute against the captured guest attachment
        // set. The color format vector is indexed by Maxwell RT location and
        // retains holes so SPIR-V Location decorations are never compacted.
        if color_formats.is_empty() || color_formats.len() > 8 {
            return Err(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget);
        }
        if native_buffers.is_some() {
            if !guest_render_target_pass {
                return Err(VulkanGraphicsExecutorError::GuestRenderTargetPathRequired);
            }
            let first = batch.draws.first()
                .ok_or(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget)?;
            let first_target = first.render_target.as_ref()
                .ok_or(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget)?;
            let first_memory = first.render_target_memory.as_ref()
                .ok_or(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget)?;
            if first_target.colors.is_empty()
                || first_target.colors.len() != first_memory.colors.len()
                || first_target.colors.len() > 8
            {
                return Err(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget);
            }
            let expected_format_count = first_target.colors.iter()
                .map(|target| usize::from(target.index) + 1)
                .max().unwrap_or(0);
            if expected_format_count != color_formats.len() {
                return Err(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget);
            }
            let first_depth = first_target.depth;
            for (target, memory) in first_target.colors.iter().zip(&first_memory.colors) {
                let slot = usize::from(target.index);
                if slot >= color_formats.len()
                    || color_formats[slot] != target.format.vk_format
                    || memory.target != *target
                    || target.width != extent.width
                    || target.height != extent.height
                    || memory.linear_bytes.is_empty()
                {
                    return Err(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget);
                }
            }
            if first_depth.map(|depth| depth.format.vk_format) != depth_attachment_format {
                return Err(VulkanGraphicsExecutorError::GuestDepthFormatMismatch);
            }
            if first_target.stencil.is_some_and(|stencil| stencil.enabled)
                && !first_depth.is_some_and(|depth| depth.format.has_stencil)
            {
                return Err(VulkanGraphicsExecutorError::GuestDepthFormatMismatch);
            }
            for draw in batch.draws {
                let target = draw.render_target.as_ref()
                    .ok_or(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget)?;
                let memory = draw.render_target_memory.as_ref()
                    .ok_or(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget)?;
                let same_depth_storage = match (target.depth, first_depth) {
                    (Some(left), Some(right)) => {
                        left.gpu_address == right.gpu_address
                            && left.format == right.format
                            && left.block_width_gobs == right.block_width_gobs
                            && left.block_height_gobs == right.block_height_gobs
                            && left.block_depth_gobs == right.block_depth_gobs
                            && left.array_pitch == right.array_pitch
                    }
                    (None, None) => true,
                    _ => false,
                };
                if target.colors != first_target.colors
                    || !same_depth_storage
                    || !Arc::ptr_eq(memory, first_memory)
                {
                    return Err(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget);
                }
            }
        }
        // Production guest draws must use the exact native buffers resolved
        // from the guest allocation manager. The shared staging buffer remains
        // reserved for explicit bring-up fixtures only.
        match native_buffers {
            Some(bindings) => {
                Self::validate_native_batch(batch, bindings)?;
                if batch.draws.iter().any(|draw| !draw.uniform_buffers.is_empty()) {
                    let required = batch.staging_bytes.len() as u64;
                    self.ensure_upload_capacity(required)?;
                    self.upload_buffer.upload(&batch.staging_bytes)?;
                }
            }
            None => {
                let required = batch.staging_bytes.len() as u64;
                self.ensure_upload_capacity(required)?;
                self.upload_buffer.upload(&batch.staging_bytes)?;
            }
        }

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
        unsafe {
            self.device.cmd_set_viewport(command_buffer, 0, &viewport);
            self.device.cmd_set_scissor(command_buffer, 0, &scissor);
        }

        let staging_handle = self.upload_buffer.buffer;
        for draw in batch.draws {
            let guest_pair = draw.guest_shaders.as_deref().or(default_guest_shaders);
            let (vertex_module, vertex_digest, fragment_module, fragment_digest) =
                if let Some(pair) = guest_pair {
                    let required_uniforms: Vec<u8> = pair.constant_buffers.keys().copied().collect();
                    let supplied_uniforms: Vec<u8> =
                        draw.uniform_buffers.iter().map(|binding| binding.binding).collect();
                    if required_uniforms != supplied_uniforms {
                        return Err(VulkanGraphicsPlanError::UnsupportedDescriptorBindings.into());
                    }
                    let required_textures: Vec<u16> = pair.textures.keys().copied().collect();
                    let supplied_textures: Vec<u16> =
                        draw.sampled_textures.iter().map(|binding| binding.slot).collect();
                    if required_textures != supplied_textures {
                        return Err(VulkanGraphicsPlanError::UnsupportedDescriptorBindings.into());
                    }
                    validate_draw_inputs_for_guest_shaders(&draw.plan, pair)?;
                    let (vertex_module, vertex_digest) = self.get_or_create_guest_shader_module(
                        &pair.vertex_spirv,
                        pair.vertex_digest,
                    )?;
                    let (fragment_module, fragment_digest) = self.get_or_create_guest_shader_module(
                        &pair.fragment_spirv,
                        pair.fragment_digest,
                    )?;
                    (vertex_module, vertex_digest, fragment_module, fragment_digest)
                } else {
                    validate_bootstrap_passthrough_inputs(&draw.plan)?;
                    (
                        self.vertex_module,
                        self.vertex_digest,
                        self.fragment_module,
                        self.fragment_digest,
                    )
                };
            let uniform_bindings: Vec<u8> =
                draw.uniform_buffers.iter().map(|binding| binding.binding).collect();
            let (uniform_layout, uniform_set) = if uniform_bindings.is_empty() {
                (None, None)
            } else {
                let layout = self.ensure_uniform_set_layout(&uniform_bindings)?;
                let set = self.allocate_and_write_uniform_descriptor_set(layout, &draw.uniform_buffers)?;
                (Some(layout), Some(set))
            };
            let texture_slots: Vec<u16> =
                draw.sampled_textures.iter().map(|texture| texture.slot).collect();
            let (sampler_layout, sampler_set) = if texture_slots.is_empty() {
                (None, None)
            } else {
                let layout = self.ensure_sampler_set_layout(&texture_slots)?;
                let set = self.allocate_and_write_sampler_descriptor_set(
                    layout, &draw.sampled_textures,
                )?;
                (Some(layout), Some(set))
            };
            // Keep the translated blend states alive for the full pipeline creation call.
            let pipeline_blend_states = if let Some(pair) = guest_pair {
                translate_guest_color_blend_states(
                    draw.render_target_state.color_blend,
                    &pair.fragment_color_outputs,
                    color_formats,
                )?
            } else {
                color_formats.iter().map(|format| {
                    if *format == vk::Format::UNDEFINED {
                        GraphicsPipelineColorBlendState::unused()
                    } else {
                        GraphicsPipelineColorBlendState::default_for_active_target()
                    }
                }).collect::<Vec<_>>()
            };
            let (pipeline_layout, pipeline) = self.ensure_pipeline(
                &draw.plan,
                color_formats,
                render_pass,
                vertex_module,
                vertex_digest,
                fragment_module,
                fragment_digest,
                &uniform_bindings,
                uniform_layout,
                &texture_slots,
                sampler_layout,
                depth_attachment_format,
                draw.render_target.as_ref().and_then(|target| {
                    let depth = target.depth;
                    let stencil = target.stencil;
                    if depth.is_none() && stencil.is_none() {
                        return None;
                    }
                    let mut front = stencil.map_or(vk::StencilOpState::default(), |value| value.front);
                    let mut back = stencil.map_or(vk::StencilOpState::default(), |value| value.back);
                    if depth.is_some_and(|value| value.read_only_stencil) {
                        front.write_mask = 0;
                        back.write_mask = 0;
                    }
                    Some(GraphicsPipelineDepthState {
                        depth_test_enable: depth.is_some_and(|value| value.test_enabled),
                        depth_write_enable: depth.is_some_and(|value| {
                            value.test_enabled && value.write_enabled && !value.read_only_depth
                        }),
                        compare_op: depth.map_or(vk::CompareOp::ALWAYS, |value| value.compare_op),
                        stencil_test_enable: stencil.is_some_and(|value| value.enabled),
                        front,
                        back,
                    })
                }),
                &pipeline_blend_states,
            )?;
            unsafe {
                self.device.cmd_bind_pipeline(
                    command_buffer,
                    vk::PipelineBindPoint::GRAPHICS,
                    pipeline,
                );
                if let Some(set) = uniform_set {
                    self.device.cmd_bind_descriptor_sets(
                        command_buffer,
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline_layout,
                        0,
                        &[set],
                        &[],
                    );
                }
                if let Some(set) = sampler_set {
                    self.device.cmd_bind_descriptor_sets(
                        command_buffer,
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline_layout,
                        1,
                        &[set],
                        &[],
                    );
                }
            }
            for upload in &draw.plan.vertex_uploads {
                let binding = u32::from(upload.binding_id.unwrap_or(0));
                let (buffer, offset) = if let Some(native_buffers) = native_buffers {
                    let native = Self::native_binding_for_upload(upload, native_buffers)?;
                    (native.buffer, native.buffer_offset)
                } else {
                    let offset = draw.upload_offset
                        .checked_add(upload.staging_offset)
                        .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
                    (staging_handle, offset)
                };
                unsafe {
                    self.device.cmd_bind_vertex_buffers(
                        command_buffer,
                        binding,
                        &[buffer],
                        &[offset],
                    );
                }
            }
            if draw.plan.indexed {
                let index_spec = draw
                    .plan
                    .index_upload
                    .ok_or(VulkanGraphicsPlanError::MissingIndexBinding)?;
                let index_type = draw
                    .plan
                    .index_type
                    .ok_or(VulkanGraphicsPlanError::MissingIndexBinding)?;
                let (buffer, offset) = if let Some(native_buffers) = native_buffers {
                    let native = Self::native_binding_for_upload(&index_spec, native_buffers)?;
                    (native.buffer, native.buffer_offset)
                } else {
                    let offset = draw.upload_offset
                        .checked_add(index_spec.staging_offset)
                        .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
                    (staging_handle, offset)
                };
                unsafe {
                    self.device.cmd_bind_index_buffer(
                        command_buffer,
                        buffer,
                        offset,
                        index_type,
                    );
                    self.device.cmd_draw_indexed(
                        command_buffer,
                        draw.plan.element_count,
                        1,
                        draw.plan.first_vertex_or_index,
                        0,
                        0,
                    );
                }
            } else {
                unsafe {
                    self.device.cmd_draw(
                        command_buffer,
                        draw.plan.element_count,
                        1,
                        draw.plan.first_vertex_or_index,
                        0,
                    );
                }
            }
        }
        Ok(())
    }


    /// Uploads the staged vertex/index bytes and records all draws using the
    /// bootstrap passthrough shaders (used ONLY when no guest shaders exist).
    ///
    /// Caller must ensure the previous frame fence has signaled before calling
    /// so the shared host-visible upload buffer is no longer read by the GPU.
    pub fn record_draws(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        self.record_draws_inner(
            command_buffer,
            &[color_format],
            render_pass,
            extent,
            StagedGraphicsDrawBatchView::from(batch),
            None,
            None,
            None,
            false,
        )
    }

    /// Uploads staged vertex/index bytes and records all draws using translated
    /// Switch GM20B guest shaders cached on this device.
    ///
    /// Fails closed on incompatible vertex formats, non-empty descriptor
    /// requirements (UBO descriptor-set binding lands in Step 4b), or cache
    /// exhaustion — never silently falls back to bootstrap shaders.
    pub fn record_draws_with_guest_shaders(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        guest_shaders: &CompiledGuestGraphicsShaderPair,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        self.record_draws_inner(
            command_buffer,
            &[color_format],
            render_pass,
            extent,
            StagedGraphicsDrawBatchView::from(batch),
            Some(guest_shaders),
            None,
            None,
            false,
        )
    }

    /// Records a production guest draw using generation/revision-qualified
    /// native VkBuffers. Missing or undersized native resources fail before
    /// any draw command is recorded; this path never binds the shared staging buffer.
    pub fn record_draws_with_native_buffers(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        native_buffers: &[NativeGpuBufferBinding],
    ) -> Result<(), VulkanGraphicsExecutorError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        self.record_draws_inner(
            command_buffer,
            &[color_format],
            render_pass,
            extent,
            StagedGraphicsDrawBatchView::from(batch),
            None,
            Some(native_buffers),
            None,
            false,
        )
    }

    /// Records a contiguous range of authenticated guest draws into one
    /// render-target pass. All per-draw staging offsets still address the
    /// parent batch's one upload buffer; no frame-sized staging copy is made.
    pub fn record_draws_with_native_buffers_for_guest_target_range(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_formats: &[vk::Format],
        depth_attachment_format: Option<vk::Format>,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        draw_range: core::ops::Range<usize>,
        native_buffers: &[NativeGpuBufferBinding],
    ) -> Result<(), VulkanGraphicsExecutorError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        let draws = batch.draws.get(draw_range)
            .ok_or(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget)?;
        if draws.is_empty() {
            return Err(VulkanGraphicsExecutorError::UnsupportedGuestRenderTarget);
        }
        self.record_draws_inner(
            command_buffer,
            color_formats,
            render_pass,
            extent,
            StagedGraphicsDrawBatchView {
                draws,
                staging_bytes: &batch.staging_bytes,
            },
            None,
            Some(native_buffers),
            depth_attachment_format,
            true,
        )
    }

    /// Records the entire authenticated guest batch when it targets one
    /// attachment set. Multi-target batches use the range entry point above.
    pub fn record_draws_with_native_buffers_for_guest_target(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_formats: &[vk::Format],
        depth_attachment_format: Option<vk::Format>,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        native_buffers: &[NativeGpuBufferBinding],
    ) -> Result<(), VulkanGraphicsExecutorError> {
        self.record_draws_with_native_buffers_for_guest_target_range(
            command_buffer,
            color_formats,
            depth_attachment_format,
            render_pass,
            extent,
            batch,
            0..batch.draws.len(),
            native_buffers,
        )
    }
}

impl Drop for VulkanGraphicsDrawExecutor {
    fn drop(&mut self) {
        self.pipelines.clear();
        self.guest_shader_modules.clear();
        unsafe {
            if self.descriptor_pool != vk::DescriptorPool::null() {
                self.device.destroy_descriptor_pool(self.descriptor_pool, None);
            }
            if self.fragment_module != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.fragment_module, None);
            }
            if self.vertex_module != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.vertex_module, None);
            }
        }
    }
}

pub fn abi_self_check() -> bool {
    let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
    let fixture = MaxwellBringupTriangleFixture::new();
    align_up_u64(17, 16) == Some(32)
        && align_up_u64(16, 16) == Some(16)
        && align_up_u64(1, 0).is_none()
        && map_backend_topology_to_vk(BackendTopology::TriangleList, true)
            == Ok(vk::PrimitiveTopology::TRIANGLE_LIST)
        && map_backend_topology_to_vk(BackendTopology::Unsupported, true).is_err()
        && map_backend_vertex_format_to_vk(BackendVertexFormat::R32G32B32_SFLOAT)
            == Ok(vk::Format::R32G32B32_SFLOAT)
        && map_index_element_bytes_to_vk(2, false) == Ok(vk::IndexType::UINT16)
        && map_index_element_bytes_to_vk(1, false).is_err()
        && fixture.decode_and_stage(&limits).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_command_processor::MaxwellCommandProcessorState;

    #[test]
    fn maps_every_supported_vertex_format_and_rejects_unsupported() {
        assert_eq!(
            map_backend_vertex_format_to_vk(BackendVertexFormat::R32G32B32A32_SFLOAT),
            Ok(vk::Format::R32G32B32A32_SFLOAT)
        );
        assert_eq!(
            map_backend_vertex_format_to_vk(BackendVertexFormat::R8_SINT),
            Ok(vk::Format::R8_SINT)
        );
        assert_eq!(
            map_backend_vertex_format_to_vk(BackendVertexFormat::Unsupported),
            Err(VulkanGraphicsPlanError::UnsupportedVertexFormat(
                BackendVertexFormat::Unsupported
            ))
        );
    }

    #[test]
    fn gates_uint8_index_and_triangle_fan_on_device_capability() {
        assert_eq!(
            map_index_element_bytes_to_vk(1, false),
            Err(VulkanGraphicsPlanError::UnsupportedIndexElementBytes(1))
        );
        assert_eq!(
            map_index_element_bytes_to_vk(1, true),
            Ok(vk::IndexType::UINT8_EXT)
        );
        assert_eq!(
            map_backend_topology_to_vk(BackendTopology::TriangleFan, false),
            Err(VulkanGraphicsPlanError::UnsupportedTopology(
                BackendTopology::TriangleFan
            ))
        );
    }

    #[test]
    fn end_to_end_maxwell_pushbuffer_decodes_validates_and_stages_triangle() {
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let fixture = MaxwellBringupTriangleFixture::new();
        let batch = fixture.decode_and_stage(&limits).unwrap();
        assert_eq!(batch.draws.len(), 1);
        let draw = &batch.draws[0];
        assert!(draw.plan.indexed);
        assert_eq!(draw.plan.topology, vk::PrimitiveTopology::TRIANGLE_LIST);
        assert_eq!(draw.plan.index_type, Some(vk::IndexType::UINT16));
        assert_eq!(draw.plan.element_count, 3);
        assert_eq!(draw.plan.bindings.len(), 1);
        assert_eq!(draw.plan.bindings[0].stride, 28);
        assert_eq!(draw.plan.attributes.len(), 2);
        assert_eq!(draw.plan.attributes[0].format, vk::Format::R32G32B32_SFLOAT);
        assert_eq!(draw.plan.attributes[1].format, vk::Format::R32G32B32A32_SFLOAT);
        assert_eq!(draw.plan.attributes[1].offset, 12);

        let v_spec = draw.plan.vertex_uploads[0];
        let v_start = v_spec.staging_offset as usize;
        assert_eq!(
            &batch.staging_bytes[v_start..v_start + fixture.vertex_bytes.len()],
            fixture.vertex_bytes.as_slice()
        );
        let i_spec = draw.plan.index_upload.unwrap();
        let i_start = i_spec.staging_offset as usize;
        assert_eq!(i_start % DRAW_STAGING_ALIGNMENT_BYTES as usize, 0);
        assert_eq!(
            &batch.staging_bytes[i_start..i_start + 6],
            &fixture.index_bytes[..6]
        );
    }

    #[test]
    fn rejects_device_limit_overflow_and_stale_guest_revision() {
        let fixture = MaxwellBringupTriangleFixture::new();
        let mut processor = MaxwellCommandProcessorState::new();
        processor.process_pushbuffer(&fixture.pushbuffer_words).unwrap();
        let events = processor.take_draw_events();
        let reader = SliceGpuMemoryReader {
            vertex_va: fixture.vertex_gpu_va,
            vertex_bytes: &fixture.vertex_bytes,
            index_va: fixture.index_gpu_va,
            index_bytes: &fixture.index_bytes,
        };
        let description =
            crate::maxwell_vulkan_draw_description::build_maxwell_vulkan_draw_description(
                &events[0], &reader,
            )
            .unwrap();

        let mut tiny_limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        tiny_limits.max_vertex_input_binding_stride = 16;
        assert_eq!(
            build_vulkan_draw_command_plan(&description, &tiny_limits).unwrap_err(),
            VulkanGraphicsPlanError::DeviceLimitExceeded("maxVertexInputBindingStride")
        );

        let mut plan = build_vulkan_draw_command_plan(
            &description,
            &GraphicsDeviceLimits::vulkan_1_1_minimum(),
        )
        .unwrap();
        plan.vertex_uploads[0].content_revision += 1;
        let mut staging = vec![0xAAu8; plan.total_staging_bytes as usize];
        assert_eq!(
            stage_draw_buffers(&plan, &reader, &mut staging),
            Err(VulkanGraphicsPlanError::GuestMemoryChanged)
        );
        // Failed slice is zeroed so stale data never survives.
        let v_end = plan.vertex_uploads[0].byte_len as usize;
        assert!(staging[..v_end].iter().all(|&b| b == 0));
    }

    #[test]
    fn pipeline_cache_key_binds_format_compatibility_and_shader_digests() {
        let base = compute_pipeline_cache_key(42, vk::Format::B8G8R8A8_UNORM, [1; 32], [2; 32]);
        assert_ne!(
            base,
            compute_pipeline_cache_key(43, vk::Format::B8G8R8A8_UNORM, [1; 32], [2; 32])
        );
        assert_ne!(
            base,
            compute_pipeline_cache_key(42, vk::Format::R8G8B8A8_UNORM, [1; 32], [2; 32])
        );
        assert_ne!(
            base,
            compute_pipeline_cache_key(42, vk::Format::B8G8R8A8_UNORM, [9; 32], [2; 32])
        );
        assert_ne!(
            base,
            compute_pipeline_cache_key(42, vk::Format::B8G8R8A8_UNORM, [1; 32], [9; 32])
        );
    }

    #[test]
    fn pipeline_cache_key_includes_sampled_texture_slots() {
        let base = compute_pipeline_cache_key_with_all_descriptors(
            7, vk::Format::R8G8B8A8_UNORM, [1; 32], [2; 32], &[0, 3], &[5, 11],
        );
        assert_eq!(
            base,
            compute_pipeline_cache_key_with_all_descriptors(
                7, vk::Format::R8G8B8A8_UNORM, [1; 32], [2; 32], &[0, 3], &[5, 11],
            )
        );
        assert_ne!(
            base,
            compute_pipeline_cache_key_with_all_descriptors(
                7, vk::Format::R8G8B8A8_UNORM, [1; 32], [2; 32], &[0, 3], &[5, 12],
            )
        );
        assert_ne!(
            base,
            compute_pipeline_cache_key_with_all_descriptors(
                7, vk::Format::R8G8B8A8_UNORM, [1; 32], [2; 32], &[0, 4], &[5, 11],
            )
        );
    }

    #[test]
    fn guest_gm20b_shader_pair_matches_bringup_triangle_and_rejects_mismatches() {
        let (vs_bytes, fs_bytes) =
            crate::maxwell_gm20b_graphics::build_gm20b_passthrough_program_pair();
        let pair = CompiledGuestGraphicsShaderPair::from_gm20b_programs(&vs_bytes, &fs_bytes).unwrap();
        assert!(pair.constant_buffers.is_empty());
        assert_ne!(pair.vertex_digest, pair.fragment_digest);

        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let fixture = MaxwellBringupTriangleFixture::new();
        let mut batch = fixture.decode_and_stage(&limits).unwrap();
        assert_eq!(
            validate_draw_inputs_for_guest_shaders(&batch.draws[0].plan, &pair),
            Ok(())
        );

        // Reject integer vertex attribute format feeding f32 shader inputs.
        batch.draws[0].plan.attributes[1].format = vk::Format::R32G32B32A32_SINT;
        assert_eq!(
            validate_draw_inputs_for_guest_shaders(&batch.draws[0].plan, &pair),
            Err(VulkanGraphicsPlanError::IncompatibleGuestShaderInput)
        );

        // Reject missing vertex input location.
        batch.draws[0].plan.attributes.pop();
        assert_eq!(
            validate_draw_inputs_for_guest_shaders(&batch.draws[0].plan, &pair),
            Err(VulkanGraphicsPlanError::IncompatibleGuestShaderInput)
        );

        // Reject VS missing output needed by FS (no silent fallback).
        use crate::maxwell_gm20b_graphics::encode;
        use crate::maxwell_sph::{
            MaxwellSphHeader, ATTR_OFFSET_GENERIC_BASE, ATTR_OFFSET_POSITION_BASE,
            MAXWELL_GENERIC_ATTR_COUNT,
        };
        let mut vs_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_in[0] = [true, true, true, false];
        let pos_only_sph = MaxwellSphHeader::vertex_with_io(
            vs_in,
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        let pos_only_vs = encode::pack_program(
            &pos_only_sph,
            &[
                encode::ald(0, ATTR_OFFSET_GENERIC_BASE, 3),
                encode::mov32i(3, 1.0_f32.to_bits()),
                encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4),
                encode::exit_al(),
            ],
        );
        assert!(matches!(
            CompiledGuestGraphicsShaderPair::from_gm20b_programs(&pos_only_vs, &fs_bytes),
            Err(Gm20bShaderCompileError::Linkage(
                Gm20bDecodeError::SphIoMismatch { .. }
            ))
        ));
    }

    #[test]
    fn guest_shader_pair_reports_constant_buffer_requirements() {
        use crate::maxwell_gm20b_graphics::encode;
        use crate::maxwell_sph::{
            MaxwellSphHeader, SphInterpMode, ATTR_OFFSET_GENERIC_BASE, ATTR_OFFSET_POSITION_BASE,
            MAXWELL_COLOR_TARGET_COUNT, MAXWELL_GENERIC_ATTR_COUNT,
        };
        let mut vs_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_in[0] = [true; 4];
        let vs_sph = MaxwellSphHeader::vertex_with_io(
            vs_in,
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        let vs_bytes = encode::pack_program(
            &vs_sph,
            &[
                encode::ald(0, ATTR_OFFSET_GENERIC_BASE, 4),
                encode::fmul_cbuf(0, 0, 1, 0x20),
                encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4),
                encode::exit_al(),
            ],
        );
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let fs_sph = MaxwellSphHeader::pixel_with_io(
            [false; 4],
            [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            fs_out,
            false,
        );
        let fs_bytes = encode::pack_program(
            &fs_sph,
            &[
                encode::mov_cbuf(0, 1, 0x40),
                encode::mov32i(1, 0.0_f32.to_bits()),
                encode::mov32i(2, 0.0_f32.to_bits()),
                encode::mov32i(3, 1.0_f32.to_bits()),
                encode::exit_al(),
            ],
        );
        let pair =
            CompiledGuestGraphicsShaderPair::from_gm20b_programs(&vs_bytes, &fs_bytes).unwrap();
        // Union across VS (0x20 -> vec4 2 -> 48 bytes) and FS (0x40 -> vec4 4 -> 80 bytes).
        assert_eq!(pair.constant_buffers.get(&1), Some(&80));
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}


#[cfg(test)]
mod guest_color_blend_tests {
    use super::*;
    use crate::maxwell_render_state::{RawColorBlendState, RawMethodValue};

    fn raw(value: u32) -> RawMethodValue {
        RawMethodValue { raw: value, valid: 1 }
    }

    fn digest(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    #[test]
    fn maps_d3d_numbered_and_tagged_gl_blend_factors_independently() {
        assert_eq!(
            map_guest_blend_factor(raw(3)).unwrap(),
            vk::BlendFactor::SRC_COLOR
        );
        assert_eq!(
            map_guest_blend_factor(raw(5)).unwrap(),
            vk::BlendFactor::SRC_ALPHA
        );
        assert_eq!(
            map_guest_blend_factor(raw(7)).unwrap(),
            vk::BlendFactor::DST_ALPHA
        );
        assert_eq!(
            map_guest_blend_factor(raw(0x4000 | 0x302)).unwrap(),
            vk::BlendFactor::SRC_ALPHA
        );
        assert_eq!(
            map_guest_blend_factor(raw(0x4000 | 0x306)).unwrap(),
            vk::BlendFactor::DST_COLOR
        );
    }

    #[test]
    fn translates_per_target_equations_and_intersects_guest_and_sph_masks() {
        let mut raw_state = RawColorBlendState::default();
        raw_state.per_target_enabled = raw(1);
        raw_state.targets[0].blend_enable = raw(1);
        raw_state.targets[0].color_mask = raw(0xf00f);
        raw_state.targets[0].equation.color_operation = raw(2);
        raw_state.targets[0].equation.source_color_factor = raw(3);
        raw_state.targets[0].equation.destination_color_factor = raw(4);
        raw_state.targets[1].blend_enable = raw(0);
        raw_state.targets[1].color_mask = raw(0x00f0);
        raw_state.targets[1].equation.color_operation = raw(3);
        raw_state.targets[1].equation.source_color_factor = raw(5);
        raw_state.targets[1].equation.destination_color_factor = raw(6);

        let mut outputs = [[true; 4]; 8];
        outputs[1] = [true, false, true, true];
        let formats = [
            vk::Format::R8G8B8A8_UNORM,
            vk::Format::R8G8B8A8_UNORM,
        ];
        let translated =
            translate_guest_color_blend_states(raw_state, &outputs, &formats).unwrap();

        assert_eq!(translated.len(), 2);
        assert!(translated[0].blend_enable);
        assert_eq!(translated[0].color_blend_op, vk::BlendOp::SUBTRACT);
        assert_eq!(translated[0].src_color_blend_factor, vk::BlendFactor::SRC_COLOR);
        assert_eq!(translated[0].dst_color_blend_factor, vk::BlendFactor::ONE_MINUS_SRC_COLOR);
        assert_eq!(
            translated[0].color_write_mask,
            vk::ColorComponentFlags::R | vk::ColorComponentFlags::A
        );
        assert!(!translated[1].blend_enable);
        // Guest RT1 allows only G; SPH says G is not written, so no components survive.
        assert_eq!(translated[1].color_write_mask, vk::ColorComponentFlags::empty());
    }

    #[test]
    fn common_equations_and_common_color_mask_override_per_target_values() {
        let mut raw_state = RawColorBlendState::default();
        raw_state.per_target_enabled = raw(0);
        raw_state.color_mask_common = raw(1);
        raw_state.targets[0].color_mask = raw(0x000f);
        raw_state.targets[1].color_mask = raw(0xf000);
        raw_state.common_equation.color_operation = raw(4);
        raw_state.common_equation.source_color_factor = raw(2);
        raw_state.common_equation.destination_color_factor = raw(3);
        raw_state.targets[1].blend_enable = raw(1);
        raw_state.targets[1].equation.color_operation = raw(5);
        let formats = [
            vk::Format::R8G8B8A8_UNORM,
            vk::Format::R8G8B8A8_UNORM,
        ];
        let translated =
            translate_guest_color_blend_states(raw_state, &[[true; 4]; 8], &formats).unwrap();
        assert_eq!(translated[1].color_blend_op, vk::BlendOp::MIN);
        assert_eq!(translated[1].src_color_blend_factor, vk::BlendFactor::ONE);
        assert_eq!(translated[1].dst_color_blend_factor, vk::BlendFactor::SRC_COLOR);
        assert_eq!(translated[1].color_write_mask, vk::ColorComponentFlags::R);
    }

    #[test]
    fn all_sixteen_guest_logic_operations_translate_to_vulkan() {
        let formats = [vk::Format::R8G8B8A8_UNORM, vk::Format::UNDEFINED];
        let outputs = [[true; 4]; 8];
        let expected = [
            vk::LogicOp::CLEAR,
            vk::LogicOp::AND,
            vk::LogicOp::AND_REVERSE,
            vk::LogicOp::COPY,
            vk::LogicOp::AND_INVERTED,
            vk::LogicOp::NO_OP,
            vk::LogicOp::XOR,
            vk::LogicOp::OR,
            vk::LogicOp::NOR,
            vk::LogicOp::EQUIVALENT,
            vk::LogicOp::INVERT,
            vk::LogicOp::OR_REVERSE,
            vk::LogicOp::COPY_INVERTED,
            vk::LogicOp::OR_INVERTED,
            vk::LogicOp::NAND,
            vk::LogicOp::SET,
        ];
        for (index, operation) in expected.into_iter().enumerate() {
            let mut raw_state = RawColorBlendState::default();
            raw_state.logic_op_enable = raw(1);
            raw_state.logic_op = raw(0x1500 + index as u32);
            let translated =
                translate_guest_color_blend_states(raw_state, &outputs, &formats).unwrap();
            assert!(translated.iter().all(|state| state.logic_op_enable));
            assert!(translated.iter().all(|state| state.logic_op == operation));
        }

        let mut unsupported = RawColorBlendState::default();
        unsupported.logic_op_enable = raw(1);
        unsupported.logic_op = raw(0xdead);
        assert!(matches!(
            translate_guest_color_blend_states(unsupported, &outputs, &formats),
            Err(VulkanGraphicsExecutorError::UnsupportedGuestLogicOp(0xdead))
        ));
    }

    #[test]
    fn unsupported_constant_blend_factors_fail_closed() {
        let formats = [vk::Format::R8G8B8A8_UNORM];
        let outputs = [[true; 4]; 8];
        let mut constants = RawColorBlendState::default();
        constants.targets[0].blend_enable = raw(1);
        constants.targets[0].equation.source_color_factor = raw(14);
        assert!(matches!(
            translate_guest_color_blend_states(constants, &outputs, &formats),
            Err(VulkanGraphicsExecutorError::UnsupportedGuestBlendFactor(14))
        ));
    }

    #[test]
    fn pipeline_cache_identity_includes_each_color_blend_attachment() {
        let formats = [vk::Format::R8G8B8A8_UNORM, vk::Format::UNDEFINED];
        let baseline = [
            GraphicsPipelineColorBlendState::default_for_active_target(),
            GraphicsPipelineColorBlendState::unused(),
        ];
        let mut changed = baseline;
        changed[0].blend_enable = true;
        changed[0].src_color_blend_factor = vk::BlendFactor::SRC_ALPHA;
        changed[0].color_write_mask = vk::ColorComponentFlags::R | vk::ColorComponentFlags::A;
        let key_a = compute_pipeline_cache_key_full_for_color_formats_and_blend(
            7, &formats, Some(vk::Format::D24_UNORM_S8_UINT),
            digest(1), digest(2), &[0, 1], &[4, 8], None, &baseline,
        );
        let key_b = compute_pipeline_cache_key_full_for_color_formats_and_blend(
            7, &formats, Some(vk::Format::D24_UNORM_S8_UINT),
            digest(1), digest(2), &[0, 1], &[4, 8], None, &changed,
        );
        assert_ne!(key_a, key_b);
    }
}
