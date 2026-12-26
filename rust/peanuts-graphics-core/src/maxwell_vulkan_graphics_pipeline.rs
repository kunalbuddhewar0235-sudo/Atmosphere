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
//! Shader execution is still limited to the supported predicated GM20B
//! vertex/fragment instruction subset, structured `if`/`else`/`do-while`,
//! uniform constant buffers (`set = 0, binding = bank`), and 2D sampled textures
//! (`set = 1, binding = slot`). The Android frame path now includes guest
//! color/depth render-target image caching, MRT draw recording, tracked present,
//! readback and fence-gated resource retirement. This is not a complete Maxwell
//! shader/texture implementation: `TLD`/`TXQ` and broader opcode/format coverage
//! remain unsupported or incomplete.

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
use crate::maxwell_render_state::MaxwellRenderStateSnapshot;
use crate::maxwell_render_state::MaxwellRenderTargetState;
use crate::maxwell_shader_state::MaxwellShaderSubchannelState;
use crate::maxwell_texture_state::MaxwellTextureSubchannelState;
use crate::maxwell_shader_spirv::{SpirvEmitError, SpirvShaderModule};
use crate::maxwell_texture_upload::{
    GuestTextureImageLease,
    MAX_TEXTURE_DESCRIPTOR_POOL_SAMPLERS, MAX_TEXTURE_DESCRIPTOR_POOL_SETS,
};
use crate::parallel_runtime_contracts::GpuAllocationIdentity;
use crate::maxwell_vertex_format::{BackendTopology, BackendVertexFormat};
use crate::maxwell_vulkan_draw_description::{
    GuestGpuMemoryReader, MaxwellVulkanDrawDescription,
};
use crate::sha256::Sha256;
use ash::{vk, vk::Handle, Device};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use crate::memory_pools::{
    reserve_active_memory_pool, resize_active_memory_pool_lease, MemoryPoolError,
    MemoryPoolKind, MemoryPoolLease,
};

/// Hard per-batch upper bound for transient vertex/index/UBO staging (16 MiB).
/// This upload bound is independent of the 3,285 MiB Switch guest ApplicationPool
/// and the separately sampled Android resident-backing allowance.
pub const MAX_GRAPHICS_DRAW_UPLOAD_BYTES: u64 = 16 * 1024 * 1024;
/// Minimum buffer-offset alignment inside the shared staging buffer.
pub const DRAW_STAGING_ALIGNMENT_BYTES: u64 = 16;
/// Upper bound on cached graphics pipelines per device to keep Adreno driver
/// memory bounded.
pub const MAX_CACHED_GRAPHICS_PIPELINES: usize = 64;
/// Upper bound on cached translated guest `VkShaderModule`s per device.
pub const MAX_CACHED_GUEST_SHADER_MODULES: usize = 128;
/// Upper bound on cached `VkDescriptorSetLayout`s per device.
pub const MAX_CACHED_DESCRIPTOR_SET_LAYOUTS: usize = 64;
/// Upper bound on per-frame descriptor sets allocated from the executor pool.
pub const MAX_DESCRIPTOR_POOL_SETS: u32 = 64;
/// Upper bound on per-frame `UNIFORM_BUFFER` descriptors allocated from the pool.
pub const MAX_DESCRIPTOR_POOL_UNIFORM_BUFFERS: u32 = 256;

const PIPELINE_CACHE_KEY_SCHEMA: u32 = 7;

/// One native Vulkan attachment blend state translated from B197.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphicsColorBlendAttachmentState {
    pub blend_enable: bool,
    pub src_color_blend_factor: vk::BlendFactor,
    pub dst_color_blend_factor: vk::BlendFactor,
    pub color_blend_op: vk::BlendOp,
    pub src_alpha_blend_factor: vk::BlendFactor,
    pub dst_alpha_blend_factor: vk::BlendFactor,
    pub alpha_blend_op: vk::BlendOp,
}

impl Default for GraphicsColorBlendAttachmentState {
    fn default() -> Self {
        Self {
            blend_enable: false,
            src_color_blend_factor: vk::BlendFactor::ONE,
            dst_color_blend_factor: vk::BlendFactor::ZERO,
            color_blend_op: vk::BlendOp::ADD,
            src_alpha_blend_factor: vk::BlendFactor::ONE,
            dst_alpha_blend_factor: vk::BlendFactor::ZERO,
            alpha_blend_op: vk::BlendOp::ADD,
        }
    }
}

impl GraphicsColorBlendAttachmentState {
    fn to_vk(self) -> vk::PipelineColorBlendAttachmentState {
        vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(self.blend_enable)
            .src_color_blend_factor(self.src_color_blend_factor)
            .dst_color_blend_factor(self.dst_color_blend_factor)
            .color_blend_op(self.color_blend_op)
            .src_alpha_blend_factor(self.src_alpha_blend_factor)
            .dst_alpha_blend_factor(self.dst_alpha_blend_factor)
            .alpha_blend_op(self.alpha_blend_op)
            .color_write_mask(vk::ColorComponentFlags::RGBA)
    }
}

/// Immutable raster state for a draw. The attachment vector is in Maxwell
/// RT slot order and therefore matches the framebuffer/pipeline attachment
/// order used by the MRT path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphicsPipelineRasterState {
    pub cull_mode: vk::CullModeFlags,
    pub front_face: vk::FrontFace,
    pub polygon_mode: vk::PolygonMode,
    pub depth_bias_enable: bool,
    pub depth_bias_constant_factor_bits: u32,
    pub depth_bias_clamp_bits: u32,
    pub depth_bias_slope_factor_bits: u32,
    pub color_attachments: Vec<GraphicsColorBlendAttachmentState>,
}

impl GraphicsPipelineRasterState {
    pub fn default_for_color_targets(color_target_count: usize) -> Self {
        Self {
            cull_mode: vk::CullModeFlags::NONE,
            front_face: vk::FrontFace::COUNTER_CLOCKWISE,
            polygon_mode: vk::PolygonMode::FILL,
            depth_bias_enable: false,
            depth_bias_constant_factor_bits: 0.0f32.to_bits(),
            depth_bias_clamp_bits: 0.0f32.to_bits(),
            depth_bias_slope_factor_bits: 0.0f32.to_bits(),
            color_attachments: vec![
                GraphicsColorBlendAttachmentState::default();
                color_target_count
            ],
        }
    }
}

/// Optional depth-test/write state hashed into graphics pipeline cache keys
/// and attached via `VkPipelineDepthStencilStateCreateInfo` when present.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphicsPipelineDepthState {
    pub depth_test_enable: bool,
    pub depth_write_enable: bool,
    pub compare_op: vk::CompareOp,
}

impl GraphicsPipelineDepthState {
    pub const fn default_less_write() -> Self {
        Self {
            depth_test_enable: true,
            depth_write_enable: true,
            compare_op: vk::CompareOp::LESS,
        }
    }
}

/// One Maxwell stencil-face operation state, stored as raw Vulkan enum values
/// so pipeline cache keys can include every face mask/reference field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphicsStencilFaceState {
    pub fail_op: u32,
    pub pass_op: u32,
    pub depth_fail_op: u32,
    pub compare_op: u32,
    pub compare_mask: u32,
    pub write_mask: u32,
    pub reference: u32,
}

impl GraphicsStencilFaceState {
    fn to_vk(self) -> vk::StencilOpState {
        vk::StencilOpState::default()
            .fail_op(vk::StencilOp::from_raw(self.fail_op as i32))
            .pass_op(vk::StencilOp::from_raw(self.pass_op as i32))
            .depth_fail_op(vk::StencilOp::from_raw(self.depth_fail_op as i32))
            .compare_op(vk::CompareOp::from_raw(self.compare_op as i32))
            .compare_mask(self.compare_mask)
            .write_mask(self.write_mask)
            .reference(self.reference)
    }
}

/// Maxwell front/back stencil test state captured from the same draw's
/// render-target state. `two_sided=false` mirrors the front state to back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphicsPipelineStencilState {
    pub enabled: bool,
    pub two_sided: bool,
    pub front: GraphicsStencilFaceState,
    pub back: GraphicsStencilFaceState,
}

impl GraphicsPipelineStencilState {
    pub fn from_guest(description: &crate::maxwell_render_target::GuestStencilDescription) -> Self {
        let convert = |face: vk::StencilOpState| GraphicsStencilFaceState {
            fail_op: face.fail_op.as_raw() as u32,
            pass_op: face.pass_op.as_raw() as u32,
            depth_fail_op: face.depth_fail_op.as_raw() as u32,
            compare_op: face.compare_op.as_raw() as u32,
            compare_mask: face.compare_mask,
            write_mask: face.write_mask,
            reference: face.reference,
        };
        Self {
            enabled: description.enabled,
            two_sided: description.two_sided,
            front: convert(description.front),
            back: convert(description.back),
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
    pub non_coherent_atom_size: u64,
    pub min_uniform_buffer_offset_alignment: u64,
    pub max_uniform_buffer_range: u32,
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
            non_coherent_atom_size: 256,
            min_uniform_buffer_offset_alignment: 256,
            max_uniform_buffer_range: 16_384,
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
            non_coherent_atom_size: limits.non_coherent_atom_size.max(1),
            min_uniform_buffer_offset_alignment: limits.min_uniform_buffer_offset_alignment.max(1),
            max_uniform_buffer_range: limits.max_uniform_buffer_range,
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
    GuestFragmentOutputMissingTarget(u8),
    InvalidGuestViewportTransform,
    InvalidGuestScissorState,
    InvalidRasterStateAttachmentCount,
    UnsupportedDescriptorBindings,
    MissingConstantBuffer(u8),
    DuplicateConstantBufferBinding(u8),
    UnexpectedConstantBuffer(u8),
    ConstantBufferTooSmall { binding: u8, provided: usize, required: u64 },
    MissingTextureBinding(u16),
    DuplicateTextureBinding(u16),
    UnexpectedTextureBinding(u16),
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

/// Fully translated Maxwell viewport/scissor state for one draw.
#[derive(Clone, Copy, Debug)]
pub struct GuestViewportScissorState {
    pub viewport: vk::Viewport,
    pub scissor: vk::Rect2D,
}

/// Translate viewport 0 from the captured Maxwell transform and scissor
/// registers. Vulkan 1.1 permits a negative viewport height, which preserves
/// the sign of Maxwell ScaleY (the usual NVN Y-up clip convention uses a
/// negative ScaleY). Scissor registers are packed as min | max<<16.
pub fn translate_guest_viewport_scissor(
    state: &crate::maxwell_render_state::MaxwellRenderStateSnapshot,
    extent: vk::Extent2D,
) -> Result<GuestViewportScissorState, VulkanGraphicsPlanError> {
    if extent.width == 0 || extent.height == 0 {
        return Err(VulkanGraphicsPlanError::InvalidGuestViewportTransform);
    }
    let transform = state.viewport_transforms[0];
    let transform_values = [
        transform.scale_x,
        transform.scale_y,
        transform.offset_x,
        transform.offset_y,
    ];
    let any_transform = transform_values.iter().any(|v| v.valid != 0);
    let all_transform = transform_values.iter().all(|v| v.valid != 0);

    let (x, y, width, height) = if !any_transform {
        (0.0, 0.0, extent.width as f32, extent.height as f32)
    } else {
        if !all_transform {
            return Err(VulkanGraphicsPlanError::InvalidGuestViewportTransform);
        }
        let scale_x = f32::from_bits(transform.scale_x.raw);
        let scale_y = f32::from_bits(transform.scale_y.raw);
        let offset_x = f32::from_bits(transform.offset_x.raw);
        let offset_y = f32::from_bits(transform.offset_y.raw);
        if !scale_x.is_finite() || !scale_y.is_finite()
            || !offset_x.is_finite() || !offset_y.is_finite()
            || scale_x <= 0.0 || scale_y == 0.0
        {
            return Err(VulkanGraphicsPlanError::InvalidGuestViewportTransform);
        }
        (
            offset_x - scale_x,
            offset_y - scale_y,
            scale_x * 2.0,
            scale_y * 2.0,
        )
    };
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite()
        || width <= 0.0 || height == 0.0
    {
        return Err(VulkanGraphicsPlanError::InvalidGuestViewportTransform);
    }

    let clip = state.viewport_clips[0];
    let (min_depth, max_depth) = if clip.min_z.valid != 0 && clip.max_z.valid != 0 {
        let min = f32::from_bits(clip.min_z.raw);
        let max = f32::from_bits(clip.max_z.raw);
        if !min.is_finite() || !max.is_finite() || min < 0.0 || max > 1.0 || min > max {
            return Err(VulkanGraphicsPlanError::InvalidGuestViewportTransform);
        }
        (min, max)
    } else {
        (0.0, 1.0)
    };
    let viewport = vk::Viewport {
        x, y, width, height, min_depth, max_depth,
    };

    let scissor_state = state.scissors[0];
    let scissor = if scissor_state.enable.valid != 0 && scissor_state.enable.raw & 1 != 0 {
        if scissor_state.horizontal.valid == 0 || scissor_state.vertical.valid == 0 {
            return Err(VulkanGraphicsPlanError::InvalidGuestScissorState);
        }
        let min_x = scissor_state.horizontal.raw & 0xffff;
        let max_x = scissor_state.horizontal.raw >> 16;
        let min_y = scissor_state.vertical.raw & 0xffff;
        let max_y = scissor_state.vertical.raw >> 16;
        let left = min_x.min(extent.width);
        let right = max_x.min(extent.width).max(left);
        let top = min_y.min(extent.height);
        let bottom = max_y.min(extent.height).max(top);
        vk::Rect2D {
            offset: vk::Offset2D { x: left as i32, y: top as i32 },
            extent: vk::Extent2D {
                width: right - left,
                height: bottom - top,
            },
        }
    } else {
        vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent,
        }
    };

    Ok(GuestViewportScissorState { viewport, scissor })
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

/// Staging plan paired with the exact uploaded bytes for one draw.
#[derive(Clone, Debug)]
pub struct StagedGraphicsDraw {
    pub plan: VulkanDrawCommandPlan,
    pub upload_offset: u64,
    pub render_state: MaxwellRenderStateSnapshot,
    pub render_target_state: MaxwellRenderTargetState,
    pub shader_state: MaxwellShaderSubchannelState,
    pub texture_state: MaxwellTextureSubchannelState,
}

#[derive(Clone, Debug)]
pub struct StagedGraphicsDrawBatch {
    pub draws: Vec<StagedGraphicsDraw>,
    pub staging_bytes: Vec<u8>,
}

/// Generation- and revision-qualified native VkBuffer for a guest vertex/index range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeGpuBufferBinding {
    pub allocation: GpuAllocationIdentity,
    pub guest_identity: GuestGpuBufferIdentity,
    pub byte_len: u64,
    pub content_revision: u64,
    pub buffer: vk::Buffer,
    pub buffer_offset: u64,
    pub backing_byte_len: u64,
}

impl NativeGpuBufferBinding {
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
        if buffer == vk::Buffer::null() { return None; }
        Some(Self { allocation, guest_identity, byte_len, content_revision, buffer, buffer_offset, backing_byte_len })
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
    /// Reflected 2D combined image-sampler slots (`set = 1, binding = slot` -> `explicit_lod_only`).
    pub textures: BTreeMap<u16, bool>,
    /// Fragment render-target output locations actually written by this shader.
    pub fragment_color_outputs: Vec<u8>,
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

        let fragment_color_outputs = fs_ir.fragment_color_outputs
            .iter()
            .enumerate()
            .filter_map(|(location, components)| {
                components.iter().any(|written| *written).then_some(location as u8)
            })
            .collect::<Vec<_>>();
        if fragment_color_outputs.is_empty() {
            return Err(Gm20bShaderCompileError::FragmentDecode(
                Gm20bDecodeError::MissingDeclaredOutput {
                    detail: "fragment_shader_has_no_color_target_output",
                },
            ));
        }

        Ok(Self {
            vertex_spirv,
            fragment_spirv,
            vertex_digest,
            fragment_digest,
            vertex_inputs: vs_ir.vertex_inputs,
            constant_buffers,
            textures,
            fragment_color_outputs,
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

/// Guest constant-buffer bytes bound to Maxwell bank `binding` (Vulkan
/// `set = 0, binding = bank`).
#[derive(Clone, Copy, Debug)]
pub struct GuestConstantBufferUpload<'a> {
    pub binding: u8,
    pub bytes: &'a [u8],
}

/// Validated offset and byte length of one staged uniform buffer inside the
/// shared host-visible staging buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StagedUniformBufferBinding {
    pub binding: u8,
    pub offset: u64,
    pub range: u64,
}

/// Validates every required constant-buffer bank against `uploads` and device
/// limits, returning sorted staging placements starting at or after
/// `base_offset` plus the total staging byte span required.
pub(crate) fn plan_constant_buffer_uploads(
    required_cbufs: &BTreeMap<u8, u64>,
    uploads: &[GuestConstantBufferUpload<'_>],
    base_offset: u64,
    limits: &GraphicsDeviceLimits,
) -> Result<(Vec<StagedUniformBufferBinding>, u64), VulkanGraphicsPlanError> {
    let mut seen: BTreeMap<u8, &[u8]> = BTreeMap::new();
    for upload in uploads {
        if !required_cbufs.contains_key(&upload.binding) {
            return Err(VulkanGraphicsPlanError::UnexpectedConstantBuffer(upload.binding));
        }
        if seen.insert(upload.binding, upload.bytes).is_some() {
            return Err(VulkanGraphicsPlanError::DuplicateConstantBufferBinding(upload.binding));
        }
    }

    let align = limits
        .min_uniform_buffer_offset_alignment
        .max(DRAW_STAGING_ALIGNMENT_BYTES);
    let mut cursor = base_offset;
    let mut placements = Vec::with_capacity(required_cbufs.len());
    for (&binding, &required_bytes) in required_cbufs {
        let Some(&bytes) = seen.get(&binding) else {
            return Err(VulkanGraphicsPlanError::MissingConstantBuffer(binding));
        };
        if (bytes.len() as u64) < required_bytes {
            return Err(VulkanGraphicsPlanError::ConstantBufferTooSmall {
                binding,
                provided: bytes.len(),
                required: required_bytes,
            });
        }
        if bytes.len() > limits.max_uniform_buffer_range as usize {
            return Err(VulkanGraphicsPlanError::DeviceLimitExceeded("maxUniformBufferRange"));
        }
        if bytes.is_empty() {
            return Err(VulkanGraphicsPlanError::ConstantBufferTooSmall {
                binding,
                provided: 0,
                required: required_bytes.max(1),
            });
        }
        let offset = align_up_u64(cursor, align).ok_or(VulkanGraphicsPlanError::ArithmeticOverflow)?;
        let range = bytes.len() as u64;
        let next_cursor = offset
            .checked_add(range)
            .ok_or(VulkanGraphicsPlanError::ArithmeticOverflow)?;
        if next_cursor > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
            return Err(VulkanGraphicsPlanError::UploadBudgetExceeded);
        }
        placements.push(StagedUniformBufferBinding {
            binding,
            offset,
            range,
        });
        cursor = next_cursor;
    }

    Ok((placements, cursor))
}

/// Live Vulkan combined image-sampler bound at `set = 1, binding = slot`.
#[derive(Clone)]
pub struct GuestSampledTextureBinding {
    pub slot: u16,
    pub image_view: vk::ImageView,
    pub sampler: vk::Sampler,
    pub image_layout: vk::ImageLayout,
    /// Keeps the VkImageView alive through command submission recording.
    pub image_lease: GuestTextureImageLease,
}

/// Per-draw shader and descriptor resources passed to the live frame recorder.
pub struct FrameDrawResourceBinding<'a> {
    pub guest_shaders: &'a CompiledGuestGraphicsShaderPair,
    pub constant_buffers: &'a [GuestConstantBufferUpload<'a>],
    pub textures: &'a [GuestSampledTextureBinding],
    pub depth_state: Option<GraphicsPipelineDepthState>,
    pub stencil_state: Option<GraphicsPipelineStencilState>,
    pub raster_state: Option<&'a GraphicsPipelineRasterState>,
}


/// Validates that `provided_slots` exactly covers every texture slot required
/// by a compiled guest shader pair (sorted output for deterministic layout keys).
pub fn validate_texture_slots(
    required_textures: &BTreeMap<u16, bool>,
    provided_slots: &[u16],
) -> Result<Vec<u16>, VulkanGraphicsPlanError> {
    let mut seen: BTreeMap<u16, ()> = BTreeMap::new();
    for &slot in provided_slots {
        if !required_textures.contains_key(&slot) {
            return Err(VulkanGraphicsPlanError::UnexpectedTextureBinding(slot));
        }
        if seen.insert(slot, ()).is_some() {
            return Err(VulkanGraphicsPlanError::DuplicateTextureBinding(slot));
        }
    }
    let mut sorted = Vec::with_capacity(required_textures.len());
    for &slot in required_textures.keys() {
        if !seen.contains_key(&slot) {
            return Err(VulkanGraphicsPlanError::MissingTextureBinding(slot));
        }
        sorted.push(slot);
    }
    Ok(sorted)
}

/// Builds a deterministic pipeline cache key binding draw input layout,
/// swapchain color-attachment format, exact SPIR-V shader digests, sorted
/// uniform-buffer bindings (`set = 0`), sorted texture slots (`set = 1`), and
/// optional depth-test/write state.
#[allow(clippy::too_many_arguments)]
pub fn compute_pipeline_cache_key_full(
    compatibility_key: u64,
    color_format: vk::Format,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
    texture_slots: &[u16],
    depth_state: Option<GraphicsPipelineDepthState>,
    depth_format: Option<vk::Format>,
) -> [u8; 32] {
    compute_pipeline_cache_key_full_with_formats(
        compatibility_key, &[color_format], vertex_shader_digest,
        fragment_shader_digest, uniform_bindings, texture_slots,
        depth_state, depth_format,
    )
}

// Cache identity intentionally enumerates every independent shader and fixed-function input.
#[allow(clippy::too_many_arguments)]
pub fn compute_pipeline_cache_key_full_with_formats(
    compatibility_key: u64,
    color_formats: &[vk::Format],
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
    texture_slots: &[u16],
    depth_state: Option<GraphicsPipelineDepthState>,
    depth_format: Option<vk::Format>,
) -> [u8; 32] {
    compute_pipeline_cache_key_full_with_formats_and_stencil(
        compatibility_key, color_formats, vertex_shader_digest, fragment_shader_digest,
        uniform_bindings, texture_slots, depth_state, depth_format, None,
    )
}

// Cache identity intentionally enumerates every independent shader and fixed-function input.
#[allow(clippy::too_many_arguments)]
pub fn compute_pipeline_cache_key_full_with_formats_and_stencil(
    compatibility_key: u64,
    color_formats: &[vk::Format],
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
    texture_slots: &[u16],
    depth_state: Option<GraphicsPipelineDepthState>,
    depth_format: Option<vk::Format>,
    stencil_state: Option<GraphicsPipelineStencilState>,
) -> [u8; 32] {
    compute_pipeline_cache_key_full_with_formats_stencil_and_raster(
        compatibility_key, color_formats, vertex_shader_digest, fragment_shader_digest,
        uniform_bindings, texture_slots, depth_state, depth_format, stencil_state, None,
    )
}

// Cache identity intentionally enumerates every independent shader and fixed-function input.
#[allow(clippy::too_many_arguments)]
pub fn compute_pipeline_cache_key_full_with_formats_stencil_and_raster(
    compatibility_key: u64,
    color_formats: &[vk::Format],
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
    texture_slots: &[u16],
    depth_state: Option<GraphicsPipelineDepthState>,
    depth_format: Option<vk::Format>,
    stencil_state: Option<GraphicsPipelineStencilState>,
    raster_state: Option<&GraphicsPipelineRasterState>,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(&PIPELINE_CACHE_KEY_SCHEMA.to_le_bytes());
    hash.update(&compatibility_key.to_le_bytes());
    hash.update(&(color_formats.len() as u32).to_le_bytes());
    for format in color_formats {
        hash.update(&format.as_raw().to_le_bytes());
    }
    hash.update(&vertex_shader_digest);
    hash.update(&fragment_shader_digest);
    hash.update(&(uniform_bindings.len() as u32).to_le_bytes());
    hash.update(uniform_bindings);
    hash.update(&(texture_slots.len() as u32).to_le_bytes());
    for &slot in texture_slots {
        hash.update(&slot.to_le_bytes());
    }
    match depth_format {
        Some(format) => {
            hash.update(&[1u8]);
            hash.update(&format.as_raw().to_le_bytes());
        }
        None => hash.update(&[0u8]),
    }
    match depth_state {
        Some(ds) => {
            hash.update(&[1u8, u8::from(ds.depth_test_enable), u8::from(ds.depth_write_enable)]);
            hash.update(&ds.compare_op.as_raw().to_le_bytes());
        }
        None => hash.update(&[0u8]),
    }
    match stencil_state {
        Some(stencil) => {
            hash.update(&[1u8, u8::from(stencil.enabled), u8::from(stencil.two_sided)]);
            for face in [stencil.front, stencil.back] {
                hash.update(&face.fail_op.to_le_bytes());
                hash.update(&face.pass_op.to_le_bytes());
                hash.update(&face.depth_fail_op.to_le_bytes());
                hash.update(&face.compare_op.to_le_bytes());
                hash.update(&face.compare_mask.to_le_bytes());
                hash.update(&face.write_mask.to_le_bytes());
                hash.update(&face.reference.to_le_bytes());
            }
        }
        None => hash.update(&[0u8]),
    }
    match raster_state {
        Some(raster) => {
            hash.update(&[1u8]);
            hash.update(&raster.cull_mode.as_raw().to_le_bytes());
            hash.update(&raster.front_face.as_raw().to_le_bytes());
            hash.update(&raster.polygon_mode.as_raw().to_le_bytes());
            hash.update(&[
                u8::from(raster.depth_bias_enable),
            ]);
            hash.update(&raster.depth_bias_constant_factor_bits.to_le_bytes());
            hash.update(&raster.depth_bias_clamp_bits.to_le_bytes());
            hash.update(&raster.depth_bias_slope_factor_bits.to_le_bytes());
            hash.update(&(raster.color_attachments.len() as u32).to_le_bytes());
            for attachment in &raster.color_attachments {
                hash.update(&[u8::from(attachment.blend_enable)]);
                hash.update(&attachment.src_color_blend_factor.as_raw().to_le_bytes());
                hash.update(&attachment.dst_color_blend_factor.as_raw().to_le_bytes());
                hash.update(&attachment.color_blend_op.as_raw().to_le_bytes());
                hash.update(&attachment.src_alpha_blend_factor.as_raw().to_le_bytes());
                hash.update(&attachment.dst_alpha_blend_factor.as_raw().to_le_bytes());
                hash.update(&attachment.alpha_blend_op.as_raw().to_le_bytes());
            }
        }
        None => hash.update(&[0u8]),
    }
    hash.finalize()
}

/// Builds a deterministic pipeline cache key binding draw input layout,
/// swapchain color-attachment format, exact SPIR-V shader digests, sorted
/// uniform-buffer bindings (`set = 0`), and sorted texture slots (`set = 1`).
pub fn compute_pipeline_cache_key_with_all_descriptors(
    compatibility_key: u64,
    color_format: vk::Format,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
    texture_slots: &[u16],
) -> [u8; 32] {
    compute_pipeline_cache_key_full(
        compatibility_key,
        color_format,
        vertex_shader_digest,
        fragment_shader_digest,
        uniform_bindings,
        texture_slots,
        None,
        None,
    )
}

/// Builds a deterministic pipeline cache key binding draw input layout,
/// swapchain color-attachment format, exact SPIR-V shader digests, and sorted
/// uniform-buffer descriptor bindings at `set = 0`.
pub fn compute_pipeline_cache_key_with_descriptors(
    compatibility_key: u64,
    color_format: vk::Format,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    uniform_bindings: &[u8],
) -> [u8; 32] {
    compute_pipeline_cache_key_with_all_descriptors(
        compatibility_key,
        color_format,
        vertex_shader_digest,
        fragment_shader_digest,
        uniform_bindings,
        &[],
    )
}

/// Builds a deterministic pipeline cache key binding draw input layout,
/// swapchain color-attachment format, and exact SPIR-V shader digests for
/// pipelines with no descriptor sets.
pub fn compute_pipeline_cache_key(
    compatibility_key: u64,
    color_format: vk::Format,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
) -> [u8; 32] {
    compute_pipeline_cache_key_with_descriptors(
        compatibility_key,
        color_format,
        vertex_shader_digest,
        fragment_shader_digest,
        &[],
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
                render_state: MaxwellRenderStateSnapshot::default(),
                render_target_state: MaxwellRenderTargetState::default(),
                shader_state: MaxwellShaderSubchannelState::default(),
                texture_state: MaxwellTextureSubchannelState::default(),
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

    fn session_identity(&self) -> (u64, u64) { (1, 1) }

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
    DescriptorLayoutCacheFull,
    DescriptorPoolExhausted,
    Plan(VulkanGraphicsPlanError),
    InvalidViewportExtent,
    ArithmeticOverflow,
    MissingNativeResourceBinding,
    InvalidNativeResourceBinding,
    MissingGuestShaderForDraw,
    MemoryPool(MemoryPoolError),
    AllocationFailure,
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

struct OwnedDescriptorSetLayout {
    device: Arc<Device>,
    layout: vk::DescriptorSetLayout,
    pool_bytes: u64,
    pool_lease: Mutex<Option<MemoryPoolLease>>,
}

impl OwnedDescriptorSetLayout {
    fn ensure_pool_accounted(&self) -> Result<(), VulkanGraphicsExecutorError> {
        resize_active_memory_pool_lease(
            &mut self.pool_lease.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            MemoryPoolKind::System,
            self.pool_bytes,
        ).map_err(VulkanGraphicsExecutorError::MemoryPool)
    }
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

struct OwnedCachedShaderModule {
    device: Arc<Device>,
    words: Vec<u32>,
    module: vk::ShaderModule,
    pool_bytes: u64,
    pool_lease: Mutex<Option<MemoryPoolLease>>,
}

impl OwnedCachedShaderModule {
    fn ensure_pool_accounted(&self) -> Result<(), VulkanGraphicsExecutorError> {
        resize_active_memory_pool_lease(
            &mut self.pool_lease.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            MemoryPoolKind::System,
            self.pool_bytes,
        ).map_err(VulkanGraphicsExecutorError::MemoryPool)
    }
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
    allocation_size: u64,
    coherent: bool,
    non_coherent_atom_size: u64,
    pool_lease: Mutex<Option<MemoryPoolLease>>,
}

// SAFETY: Access to `mapped` is strictly serialized behind `&mut self`.
unsafe impl Send for StagingUploadBuffer {}

impl StagingUploadBuffer {
    fn find_memory_type(
        properties: &vk::PhysicalDeviceMemoryProperties,
        type_bits: u32,
    ) -> Option<(u32, bool)> {
        let required = vk::MemoryPropertyFlags::HOST_VISIBLE;
        let tiers = [
            (
                required
                    | vk::MemoryPropertyFlags::HOST_COHERENT
                    | vk::MemoryPropertyFlags::DEVICE_LOCAL
                    | vk::MemoryPropertyFlags::HOST_CACHED,
                true,
            ),
            (
                required | vk::MemoryPropertyFlags::HOST_COHERENT | vk::MemoryPropertyFlags::HOST_CACHED,
                true,
            ),
            (required | vk::MemoryPropertyFlags::HOST_COHERENT, true),
            (required, false),
        ];
        let count = properties.memory_type_count as usize;
        for (wanted, coherent) in tiers {
            for (index, memory_type) in properties.memory_types.iter().take(count).enumerate() {
                let flags = memory_type.property_flags;
                if (type_bits & (1u32 << index)) != 0 && flags.contains(wanted) {
                    return Some((index as u32, coherent));
                }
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
            .usage(
                vk::BufferUsageFlags::VERTEX_BUFFER
                    | vk::BufferUsageFlags::INDEX_BUFFER
                    | vk::BufferUsageFlags::UNIFORM_BUFFER,
            )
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
        let pool_lease = match reserve_active_memory_pool(
            MemoryPoolKind::Application,
            alloc_size,
        ) {
            Ok(lease) => lease,
            Err(error) => {
                unsafe { device.destroy_buffer(buffer, None); }
                return Err(VulkanGraphicsExecutorError::MemoryPool(error));
            }
        };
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
            allocation_size: alloc_size,
            coherent,
            non_coherent_atom_size: atom,
            pool_lease: Mutex::new(pool_lease),
        })
    }

    fn upload_with_constant_buffers(
        &mut self,
        vertex_index_bytes: &[u8],
        cbuf_placements: &[StagedUniformBufferBinding],
        cbuf_uploads: &[GuestConstantBufferUpload<'_>],
        total_bytes: u64,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        resize_active_memory_pool_lease(
            &mut self.pool_lease.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            MemoryPoolKind::Application,
            self.allocation_size,
        ).map_err(VulkanGraphicsExecutorError::MemoryPool)?;
        if total_bytes > self.capacity {
            return Err(VulkanGraphicsExecutorError::UploadBudgetExceeded);
        }
        if !vertex_index_bytes.is_empty() {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    vertex_index_bytes.as_ptr(),
                    self.mapped,
                    vertex_index_bytes.len(),
                );
            }
        }
        for placement in cbuf_placements {
            let Some(upload) = cbuf_uploads.iter().find(|u| u.binding == placement.binding) else {
                return Err(VulkanGraphicsPlanError::MissingConstantBuffer(placement.binding).into());
            };
            let end = placement
                .offset
                .checked_add(upload.bytes.len() as u64)
                .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
            if end > total_bytes || end > self.capacity {
                return Err(VulkanGraphicsExecutorError::UploadBudgetExceeded);
            }
            unsafe {
                core::ptr::copy_nonoverlapping(
                    upload.bytes.as_ptr(),
                    self.mapped.add(placement.offset as usize),
                    upload.bytes.len(),
                );
            }
        }
        if total_bytes > 0 && !self.coherent {
            let aligned = align_up_u64(total_bytes, self.non_coherent_atom_size)
                .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
            let range = [vk::MappedMemoryRange::default()
                .memory(self.memory)
                .offset(0)
                .size(aligned)];
            unsafe { self.device.flush_mapped_memory_ranges(&range)?; }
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
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    non_coherent_atom_size: u64,
    pipeline_cache: vk::PipelineCache,
    vertex_module: vk::ShaderModule,
    fragment_module: vk::ShaderModule,
    vertex_digest: [u8; 32],
    fragment_digest: [u8; 32],
    descriptor_pool: vk::DescriptorPool,
    allocated_descriptor_sets: u32,
    allocated_uniform_descriptors: u32,
    allocated_sampler_descriptors: u32,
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
        Self::create_with_pipeline_cache(
            device,
            memory_properties,
            non_coherent_atom_size,
            initial_upload_capacity,
            &[],
        )
    }

    /// Creates a graphics executor backed by an optional serialized
    /// `VkPipelineCache` blob (for fast Adreno/Turnip pipeline warm-up).
    /// Invalid or stale blobs fall back silently to an empty cache.
    pub fn create_with_pipeline_cache(
        device: Arc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        initial_upload_capacity: u64,
        initial_cache_bytes: &[u8],
    ) -> Result<Self, VulkanGraphicsExecutorError> {
        let pair = emit_bootstrap_graphics_shader_pair()?;
        let vertex_digest = spirv_digest(&pair.vertex);
        let fragment_digest = spirv_digest(&pair.fragment);

        let pipeline_cache = if !initial_cache_bytes.is_empty() {
            let info = vk::PipelineCacheCreateInfo::default().initial_data(initial_cache_bytes);
            unsafe { device.create_pipeline_cache(&info, None) }.unwrap_or_else(|_| {
                let empty = vk::PipelineCacheCreateInfo::default();
                unsafe { device.create_pipeline_cache(&empty, None) }.unwrap_or(vk::PipelineCache::null())
            })
        } else {
            let empty = vk::PipelineCacheCreateInfo::default();
            unsafe { device.create_pipeline_cache(&empty, None) }.unwrap_or(vk::PipelineCache::null())
        };

        let create_module = |spirv: &SpirvShaderModule| -> Result<vk::ShaderModule, vk::Result> {
            let info = vk::ShaderModuleCreateInfo::default().code(spirv.words());
            unsafe { device.create_shader_module(&info, None) }
        };
        let vertex_module = match create_module(&pair.vertex) {
            Ok(module) => module,
            Err(error) => {
                if pipeline_cache != vk::PipelineCache::null() {
                    unsafe { device.destroy_pipeline_cache(pipeline_cache, None); }
                }
                return Err(error.into());
            }
        };
        let fragment_module = match create_module(&pair.fragment) {
            Ok(module) => module,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    if pipeline_cache != vk::PipelineCache::null() {
                        device.destroy_pipeline_cache(pipeline_cache, None);
                    }
                }
                return Err(error.into());
            }
        };
        let pool_sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(MAX_DESCRIPTOR_POOL_UNIFORM_BUFFERS),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(MAX_TEXTURE_DESCRIPTOR_POOL_SAMPLERS),
        ];
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(MAX_DESCRIPTOR_POOL_SETS + MAX_TEXTURE_DESCRIPTOR_POOL_SETS)
            .pool_sizes(&pool_sizes);
        let descriptor_pool = match unsafe { device.create_descriptor_pool(&pool_info, None) } {
            Ok(pool) => pool,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(fragment_module, None);
                    device.destroy_shader_module(vertex_module, None);
                    if pipeline_cache != vk::PipelineCache::null() {
                        device.destroy_pipeline_cache(pipeline_cache, None);
                    }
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
                    if pipeline_cache != vk::PipelineCache::null() {
                        device.destroy_pipeline_cache(pipeline_cache, None);
                    }
                }
                return Err(error);
            }
        };

        Ok(Self {
            device,
            memory_properties,
            non_coherent_atom_size: non_coherent_atom_size.max(1),
            pipeline_cache,
            vertex_module,
            fragment_module,
            vertex_digest,
            fragment_digest,
            descriptor_pool,
            allocated_descriptor_sets: 0,
            allocated_uniform_descriptors: 0,
            allocated_sampler_descriptors: 0,
            descriptor_set_layouts: BTreeMap::new(),
            sampler_set_layouts: BTreeMap::new(),
            guest_shader_modules: BTreeMap::new(),
            pipelines: BTreeMap::new(),
            upload_buffer,
        })
    }

    pub fn export_pipeline_cache_bytes(&self) -> Result<Vec<u8>, vk::Result> {
        if self.pipeline_cache == vk::PipelineCache::null() {
            return Ok(Vec::new());
        }
        unsafe { self.device.get_pipeline_cache_data(self.pipeline_cache) }
    }

    pub fn cached_pipeline_count(&self) -> usize {
        self.pipelines.len()
    }

    pub fn cached_guest_shader_module_count(&self) -> usize {
        self.guest_shader_modules.len()
    }

    pub fn cached_descriptor_set_layout_count(&self) -> usize {
        self.descriptor_set_layouts.len() + self.sampler_set_layouts.len()
    }

    /// Resets per-frame UBO and texture descriptor allocations. Caller must
    /// ensure the single in-flight frame fence has signaled before calling.
    pub fn reset_frame_descriptors(&mut self) -> Result<(), VulkanGraphicsExecutorError> {
        if self.allocated_descriptor_sets > 0 {
            unsafe {
                self.device
                    .reset_descriptor_pool(self.descriptor_pool, vk::DescriptorPoolResetFlags::empty())?;
            }
            self.allocated_descriptor_sets = 0;
            self.allocated_uniform_descriptors = 0;
            self.allocated_sampler_descriptors = 0;
        }
        Ok(())
    }

    /// Destroys cached pipelines before swapchain/render-pass teardown if the
    /// render-pass compatibility contract changes.
    pub fn clear_pipelines(&mut self) {
        self.pipelines.clear();
    }

    /// Destroys cached pipelines, resets the descriptor pool, and destroys
    /// descriptor set layouts and guest shader modules while the originating
    /// `VkDevice` is still live.
    pub fn clear_guest_caches(&mut self) {
        self.pipelines.clear();
        if self.descriptor_pool != vk::DescriptorPool::null() && self.allocated_descriptor_sets > 0 {
            unsafe {
                let _ = self.device.reset_descriptor_pool(
                    self.descriptor_pool,
                    vk::DescriptorPoolResetFlags::empty(),
                );
            }
            self.allocated_descriptor_sets = 0;
            self.allocated_uniform_descriptors = 0;
            self.allocated_sampler_descriptors = 0;
        }
        self.descriptor_set_layouts.clear();
        self.sampler_set_layouts.clear();
        self.guest_shader_modules.clear();
    }

    fn ensure_descriptor_set_layout(
        &mut self,
        uniform_bindings: &[u8],
    ) -> Result<vk::DescriptorSetLayout, VulkanGraphicsExecutorError> {
        if let Some(existing) = self.descriptor_set_layouts.get(uniform_bindings) {
            existing.ensure_pool_accounted()?;
            return Ok(existing.layout);
        }
        if self.descriptor_set_layouts.len() >= MAX_CACHED_DESCRIPTOR_SET_LAYOUTS {
            return Err(VulkanGraphicsExecutorError::DescriptorLayoutCacheFull);
        }
        let key_bytes = uniform_bindings.len()
            .checked_add(core::mem::size_of::<OwnedDescriptorSetLayout>() + 128)
            .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        let pool_bytes = u64::try_from(key_bytes)
            .map_err(|_| VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        let pool_lease = reserve_active_memory_pool(MemoryPoolKind::System, pool_bytes)
            .map_err(VulkanGraphicsExecutorError::MemoryPool)?;
        let mut key = Vec::new();
        key.try_reserve_exact(uniform_bindings.len())
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
        key.extend_from_slice(uniform_bindings);
        let bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = uniform_bindings
            .iter()
            .map(|&bank| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(u32::from(bank))
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            })
            .collect();
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        let layout = unsafe { self.device.create_descriptor_set_layout(&info, None)? };
        self.descriptor_set_layouts.insert(
            key,
            OwnedDescriptorSetLayout {
                device: Arc::clone(&self.device),
                layout,
                pool_bytes,
                pool_lease: Mutex::new(pool_lease),
            },
        );
        Ok(layout)
    }

    fn ensure_sampler_set_layout(
        &mut self,
        texture_slots: &[u16],
    ) -> Result<vk::DescriptorSetLayout, VulkanGraphicsExecutorError> {
        if let Some(existing) = self.sampler_set_layouts.get(texture_slots) {
            existing.ensure_pool_accounted()?;
            return Ok(existing.layout);
        }
        if self.sampler_set_layouts.len() >= MAX_CACHED_DESCRIPTOR_SET_LAYOUTS {
            return Err(VulkanGraphicsExecutorError::DescriptorLayoutCacheFull);
        }
        let key_capacity_bytes = texture_slots.len()
            .checked_mul(core::mem::size_of::<u16>())
            .and_then(|bytes| bytes.checked_add(core::mem::size_of::<OwnedDescriptorSetLayout>() + 128))
            .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        let pool_bytes = u64::try_from(key_capacity_bytes)
            .map_err(|_| VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        let pool_lease = reserve_active_memory_pool(MemoryPoolKind::System, pool_bytes)
            .map_err(VulkanGraphicsExecutorError::MemoryPool)?;
        let mut key = Vec::new();
        key.try_reserve_exact(texture_slots.len())
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
        key.extend_from_slice(texture_slots);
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
            key,
            OwnedDescriptorSetLayout {
                device: Arc::clone(&self.device),
                layout,
                pool_bytes,
                pool_lease: Mutex::new(pool_lease),
            },
        );
        Ok(layout)
    }

    fn allocate_and_write_sampler_descriptor_set(
        &mut self,
        layout: vk::DescriptorSetLayout,
        textures: &[GuestSampledTextureBinding],
    ) -> Result<vk::DescriptorSet, VulkanGraphicsExecutorError> {
        let needed_desc = u32::try_from(textures.len())
            .map_err(|_| VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        if self.allocated_descriptor_sets >= MAX_DESCRIPTOR_POOL_SETS + MAX_TEXTURE_DESCRIPTOR_POOL_SETS
            || self
                .allocated_sampler_descriptors
                .saturating_add(needed_desc)
                > MAX_TEXTURE_DESCRIPTOR_POOL_SAMPLERS
        {
            return Err(VulkanGraphicsExecutorError::DescriptorPoolExhausted);
        }
        let layouts = [layout];
        let alloc_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.descriptor_pool)
            .set_layouts(&layouts);
        let sets = unsafe { self.device.allocate_descriptor_sets(&alloc_info)? };
        let set = sets[0];
        self.allocated_descriptor_sets += 1;
        self.allocated_sampler_descriptors += needed_desc;

        let image_infos: Vec<vk::DescriptorImageInfo> = textures
            .iter()
            .map(|t| {
                vk::DescriptorImageInfo::default()
                    .image_layout(t.image_layout)
                    .image_view(t.image_view)
                    .sampler(t.sampler)
            })
            .collect();
        let writes: Vec<vk::WriteDescriptorSet<'_>> = textures
            .iter()
            .enumerate()
            .map(|(i, t)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(u32::from(t.slot))
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&image_infos[i..i + 1])
            })
            .collect();
        unsafe {
            self.device.update_descriptor_sets(&writes, &[]);
        }
        Ok(set)
    }

    fn allocate_and_write_ubo_descriptor_set(
        &mut self,
        layout: vk::DescriptorSetLayout,
        placements: &[StagedUniformBufferBinding],
    ) -> Result<vk::DescriptorSet, VulkanGraphicsExecutorError> {
        let needed_desc = u32::try_from(placements.len())
            .map_err(|_| VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        if self.allocated_descriptor_sets >= MAX_DESCRIPTOR_POOL_SETS + MAX_TEXTURE_DESCRIPTOR_POOL_SETS
            || self
                .allocated_uniform_descriptors
                .saturating_add(needed_desc)
                > MAX_DESCRIPTOR_POOL_UNIFORM_BUFFERS
        {
            return Err(VulkanGraphicsExecutorError::DescriptorPoolExhausted);
        }
        let layouts = [layout];
        let alloc_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.descriptor_pool)
            .set_layouts(&layouts);
        let sets = unsafe { self.device.allocate_descriptor_sets(&alloc_info)? };
        let set = sets[0];
        self.allocated_descriptor_sets += 1;
        self.allocated_uniform_descriptors += needed_desc;

        let buffer_infos: Vec<vk::DescriptorBufferInfo> = placements
            .iter()
            .map(|p| {
                vk::DescriptorBufferInfo::default()
                    .buffer(self.upload_buffer.buffer)
                    .offset(p.offset)
                    .range(p.range)
            })
            .collect();
        let writes: Vec<vk::WriteDescriptorSet<'_>> = placements
            .iter()
            .enumerate()
            .map(|(i, p)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(u32::from(p.binding))
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .buffer_info(&buffer_infos[i..i + 1])
            })
            .collect();
        unsafe {
            self.device.update_descriptor_sets(&writes, &[]);
        }
        Ok(set)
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
                existing.ensure_pool_accounted()?;
                return Ok((existing.module, digest));
            }
            return Err(VulkanGraphicsExecutorError::ShaderModuleCacheFull);
        }
        if self.guest_shader_modules.len() >= MAX_CACHED_GUEST_SHADER_MODULES {
            return Err(VulkanGraphicsExecutorError::ShaderModuleCacheFull);
        }
        let requested_pool_bytes = spirv.words().len()
            .checked_mul(core::mem::size_of::<u32>())
            .and_then(|bytes| u64::try_from(bytes).ok())
            .filter(|bytes| *bytes > 0)
            .ok_or(VulkanGraphicsExecutorError::AllocationFailure)?;
        let mut pool_lease = reserve_active_memory_pool(
            MemoryPoolKind::System,
            requested_pool_bytes,
        ).map_err(VulkanGraphicsExecutorError::MemoryPool)?;
        let mut words = Vec::new();
        words.try_reserve_exact(spirv.words().len())
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
        words.extend_from_slice(spirv.words());
        let actual_pool_bytes = words.capacity()
            .checked_mul(core::mem::size_of::<u32>())
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(VulkanGraphicsExecutorError::AllocationFailure)?;
        resize_active_memory_pool_lease(
            &mut pool_lease,
            MemoryPoolKind::System,
            actual_pool_bytes,
        ).map_err(VulkanGraphicsExecutorError::MemoryPool)?;
        let info = vk::ShaderModuleCreateInfo::default().code(spirv.words());
        let module = unsafe { self.device.create_shader_module(&info, None)? };
        self.guest_shader_modules.insert(
            digest,
            OwnedCachedShaderModule {
                device: Arc::clone(&self.device),
                words,
                module,
                pool_bytes: actual_pool_bytes,
                pool_lease: Mutex::new(pool_lease),
            },
        );
        Ok((module, digest))
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_pipeline(
        &mut self,
        plan: &VulkanDrawCommandPlan,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        vertex_module: vk::ShaderModule,
        vertex_digest: [u8; 32],
        fragment_module: vk::ShaderModule,
        fragment_digest: [u8; 32],
        uniform_bindings: &[u8],
        ubo_set_layout: Option<vk::DescriptorSetLayout>,
        texture_slots: &[u16],
        sampler_set_layout: Option<vk::DescriptorSetLayout>,
        depth_state: Option<GraphicsPipelineDepthState>,
        depth_format: Option<vk::Format>,
    ) -> Result<(vk::PipelineLayout, vk::Pipeline), VulkanGraphicsExecutorError> {
        self.ensure_pipeline_with_color_formats(
            plan, &[color_format], render_pass, vertex_module, vertex_digest,
            fragment_module, fragment_digest, uniform_bindings, ubo_set_layout,
            texture_slots, sampler_set_layout, depth_state, depth_format,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_pipeline_with_color_formats(
        &mut self,
        plan: &VulkanDrawCommandPlan,
        color_formats: &[vk::Format],
        render_pass: vk::RenderPass,
        vertex_module: vk::ShaderModule,
        vertex_digest: [u8; 32],
        fragment_module: vk::ShaderModule,
        fragment_digest: [u8; 32],
        uniform_bindings: &[u8],
        ubo_set_layout: Option<vk::DescriptorSetLayout>,
        texture_slots: &[u16],
        sampler_set_layout: Option<vk::DescriptorSetLayout>,
        depth_state: Option<GraphicsPipelineDepthState>,
        depth_format: Option<vk::Format>,
    ) -> Result<(vk::PipelineLayout, vk::Pipeline), VulkanGraphicsExecutorError> {
        self.ensure_pipeline_with_color_formats_and_stencil(
            plan, color_formats, render_pass, vertex_module, vertex_digest,
            fragment_module, fragment_digest, uniform_bindings, ubo_set_layout,
            texture_slots, sampler_set_layout, depth_state, depth_format, None, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_pipeline_with_color_formats_and_stencil(
        &mut self,
        plan: &VulkanDrawCommandPlan,
        color_formats: &[vk::Format],
        render_pass: vk::RenderPass,
        vertex_module: vk::ShaderModule,
        vertex_digest: [u8; 32],
        fragment_module: vk::ShaderModule,
        fragment_digest: [u8; 32],
        uniform_bindings: &[u8],
        ubo_set_layout: Option<vk::DescriptorSetLayout>,
        texture_slots: &[u16],
        sampler_set_layout: Option<vk::DescriptorSetLayout>,
        depth_state: Option<GraphicsPipelineDepthState>,
        depth_format: Option<vk::Format>,
        stencil_state: Option<GraphicsPipelineStencilState>,
        raster_state: Option<&GraphicsPipelineRasterState>,
    ) -> Result<(vk::PipelineLayout, vk::Pipeline), VulkanGraphicsExecutorError> {
        if color_formats.is_empty() || color_formats.len() > crate::maxwell_render_target::MAX_GUEST_COLOR_TARGETS {
            return Err(VulkanGraphicsPlanError::GuestFragmentOutputMissingTarget(0).into());
        }
        if raster_state.is_some_and(|state| state.color_attachments.len() != color_formats.len()) {
            return Err(VulkanGraphicsPlanError::InvalidRasterStateAttachmentCount.into());
        }
        let key = compute_pipeline_cache_key_full_with_formats_stencil_and_raster(
            plan.compatibility_key,
            color_formats,
            vertex_digest,
            fragment_digest,
            uniform_bindings,
            texture_slots,
            depth_state,
            depth_format,
            stencil_state,
            raster_state,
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
            .polygon_mode(raster_state.map_or(vk::PolygonMode::FILL, |state| state.polygon_mode))
            .line_width(1.0)
            .cull_mode(raster_state.map_or(vk::CullModeFlags::NONE, |state| state.cull_mode))
            .front_face(raster_state.map_or(vk::FrontFace::COUNTER_CLOCKWISE, |state| state.front_face))
            .depth_bias_enable(raster_state.is_some_and(|state| state.depth_bias_enable))
            .depth_bias_constant_factor(raster_state.map_or(0.0, |state| f32::from_bits(state.depth_bias_constant_factor_bits)))
            .depth_bias_clamp(raster_state.map_or(0.0, |state| f32::from_bits(state.depth_bias_clamp_bits)))
            .depth_bias_slope_factor(raster_state.map_or(0.0, |state| f32::from_bits(state.depth_bias_slope_factor_bits)));
        let multisampling = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let depth_stencil = {
            let mut state = vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(false)
                .depth_write_enable(false)
                .depth_compare_op(vk::CompareOp::ALWAYS)
                .stencil_test_enable(false);
            if let Some(ds) = depth_state {
                state = state
                    .depth_test_enable(ds.depth_test_enable)
                    .depth_write_enable(ds.depth_write_enable)
                    .depth_compare_op(ds.compare_op);
            }
            if let Some(stencil) = stencil_state {
                state = state
                    .stencil_test_enable(stencil.enabled)
                    .front(stencil.front.to_vk())
                    .back(stencil.back.to_vk());
            }
            state
        };
        let mut color_blend_attachments = Vec::new();
        color_blend_attachments.try_reserve_exact(color_formats.len())
            .map_err(|_| VulkanGraphicsExecutorError::Vulkan(vk::Result::ERROR_OUT_OF_HOST_MEMORY))?;
        if let Some(raster) = raster_state {
            color_blend_attachments.extend(
                raster.color_attachments.iter().copied().map(GraphicsColorBlendAttachmentState::to_vk)
            );
        } else {
            color_blend_attachments.resize(
                color_formats.len(),
                vk::PipelineColorBlendAttachmentState::default()
                    .color_write_mask(vk::ColorComponentFlags::RGBA)
                    .blend_enable(false),
            );
        }
        let color_blending = vk::PipelineColorBlendStateCreateInfo::default()
            .attachments(&color_blend_attachments);
        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

        let mut set_layouts_vec: Vec<vk::DescriptorSetLayout> = Vec::with_capacity(2);
        if let Some(s0) = ubo_set_layout {
            set_layouts_vec.push(s0);
        }
        if let Some(s1) = sampler_set_layout {
            if set_layouts_vec.is_empty() {
                // Keep sampled textures strictly at `set = 1` by placing an empty layout at `set = 0`.
                set_layouts_vec.push(self.ensure_descriptor_set_layout(&[])?);
            }
            set_layouts_vec.push(s1);
        }
        let layout_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts_vec);
        let layout = unsafe { self.device.create_pipeline_layout(&layout_info, None)? };
        let pipeline_builder = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&rasterizer)
            .multisample_state(&multisampling)
            .depth_stencil_state(&depth_stencil)
            .color_blend_state(&color_blending)
            .dynamic_state(&dynamic_state)
            .layout(layout)
            .render_pass(render_pass)
            .subpass(0);
        let pipeline_info = [pipeline_builder];
        let pipeline = match unsafe {
            self.device
                .create_graphics_pipelines(self.pipeline_cache, &pipeline_info, None)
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

    /// Reserve one contiguous per-frame uniform upload arena before any
    /// command buffer references it. This prevents later target-pass segments
    /// from replacing a VkBuffer already referenced by earlier recorded draws.
    pub fn reserve_frame_upload_capacity(
        &mut self,
        required: u64,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        self.ensure_upload_capacity(required)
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
            || spec.byte_len > binding.allocation.byte_len {
            return Err(VulkanGraphicsExecutorError::InvalidNativeResourceBinding);
        }
        let end = binding.buffer_offset.checked_add(spec.byte_len)
            .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        if binding.buffer == vk::Buffer::null() || spec.byte_len == 0 || end > binding.backing_byte_len {
            return Err(VulkanGraphicsExecutorError::InvalidNativeResourceBinding);
        }
        Ok(binding)
    }

    fn validate_native_draws(draws: &[StagedGraphicsDraw], bindings: &[NativeGpuBufferBinding]) -> Result<(), VulkanGraphicsExecutorError> {
        for draw in draws {
            for spec in &draw.plan.vertex_uploads { let _ = Self::native_binding_for_upload(spec, bindings)?; }
            if let Some(spec) = &draw.plan.index_upload { let _ = Self::native_binding_for_upload(spec, bindings)?; }
        }
        Ok(())
    }

    pub(crate) fn validate_native_batch(batch: &StagedGraphicsDrawBatch, bindings: &[NativeGpuBufferBinding]) -> Result<(), VulkanGraphicsExecutorError> {
        Self::validate_native_draws(&batch.draws, bindings)
    }

    // Draw recording combines Vulkan handles, target geometry, staged draws, resources and device limits.
    #[allow(clippy::too_many_arguments)]
    fn record_draws_inner(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        vertex_module: vk::ShaderModule,
        vertex_digest: [u8; 32],
        fragment_module: vk::ShaderModule,
        fragment_digest: [u8; 32],
        cbuf_placements: &[StagedUniformBufferBinding],
        cbuf_uploads: &[GuestConstantBufferUpload<'_>],
        total_upload_bytes: u64,
        texture_slots: &[u16],
        textures: &[GuestSampledTextureBinding],
        depth_state: Option<GraphicsPipelineDepthState>,
        native_buffers: Option<&[NativeGpuBufferBinding]>,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        if let Some(bindings) = native_buffers { Self::validate_native_batch(batch, bindings)?; }
        self.ensure_upload_capacity(total_upload_bytes)?;
        self.upload_buffer.upload_with_constant_buffers(
            &batch.staging_bytes,
            cbuf_placements,
            cbuf_uploads,
            total_upload_bytes,
        )?;

        let uniform_bindings: Vec<u8> = cbuf_placements.iter().map(|p| p.binding).collect();
        let (ubo_set_layout, ubo_descriptor_set) = if !uniform_bindings.is_empty() {
            let layout = self.ensure_descriptor_set_layout(&uniform_bindings)?;
            let set = self.allocate_and_write_ubo_descriptor_set(layout, cbuf_placements)?;
            (Some(layout), Some(set))
        } else {
            (None, None)
        };
        let (sampler_set_layout, sampler_descriptor_set) = if !texture_slots.is_empty() {
            let layout = self.ensure_sampler_set_layout(texture_slots)?;
            let set = self.allocate_and_write_sampler_descriptor_set(layout, textures)?;
            (Some(layout), Some(set))
        } else {
            (None, None)
        };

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
        for draw in &batch.draws {
            let (pipeline_layout, pipeline) = self.ensure_pipeline(
                &draw.plan,
                color_format,
                render_pass,
                vertex_module,
                vertex_digest,
                fragment_module,
                fragment_digest,
                &uniform_bindings,
                ubo_set_layout,
                texture_slots,
                sampler_set_layout,
                depth_state,
                None,
            )?;
            unsafe {
                self.device.cmd_bind_pipeline(
                    command_buffer,
                    vk::PipelineBindPoint::GRAPHICS,
                    pipeline,
                );
                if let Some(set0) = ubo_descriptor_set {
                    self.device.cmd_bind_descriptor_sets(
                        command_buffer,
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline_layout,
                        0,
                        &[set0],
                        &[],
                    );
                }
                if let Some(set1) = sampler_descriptor_set {
                    self.device.cmd_bind_descriptor_sets(
                        command_buffer,
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline_layout,
                        1,
                        &[set1],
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
                    let offset = draw.upload_offset.checked_add(upload.staging_offset)
                        .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
                    (staging_handle, offset)
                };
                unsafe {
                    self.device.cmd_bind_vertex_buffers(command_buffer, binding, &[buffer], &[offset]);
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
                    let offset = draw.upload_offset.checked_add(index_spec.staging_offset)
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
        for draw in &batch.draws {
            validate_bootstrap_passthrough_inputs(&draw.plan)?;
        }
        let total = batch.staging_bytes.len() as u64;
        self.record_draws_inner(
            command_buffer,
            color_format,
            render_pass,
            extent,
            batch,
            self.vertex_module,
            self.vertex_digest,
            self.fragment_module,
            self.fragment_digest,
            &[],
            &[],
            total,
            &[],
            &[],
            None,
            None,
        )
    }

    /// Uploads vertex/index bytes plus every draw's UBOs into a single
    /// non-overlapping staging buffer pass, resets the per-frame descriptor pool
    /// once, and records all draws with their individual guest shaders,
    /// `set = 0` UBOs, `set = 1` combined image-samplers, and depth state.
    ///
    /// Draws with `None` in `per_draw` use the bootstrap passthrough shaders
    /// and are validated via `validate_bootstrap_passthrough_inputs`.
    /// Record one render-pass segment after resetting the per-frame descriptor pool.
    /// Subsequent target segments in the same command buffer must use
    /// `record_frame_draws_with_resources_continued` so descriptor sets used by
    /// earlier commands are not invalidated before the GPU executes them.
    #[allow(clippy::too_many_arguments)]
    pub fn record_frame_draws_with_resources(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        limits: &GraphicsDeviceLimits,
        per_draw: &[Option<FrameDrawResourceBinding<'_>>],
        native_buffers: Option<&[NativeGpuBufferBinding]>,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        self.record_frame_draws_with_resources_impl(
            command_buffer, &[color_format], render_pass, extent,
            &batch.draws, &batch.staging_bytes, limits,
            per_draw, native_buffers, None, 0, true,
        ).map(|_| ())
    }

    /// Record another target segment in the same frame without resetting the
    /// descriptor pool. The caller must have invoked the non-continuation
    /// method first after confirming the previous frame fence has signaled.
    #[allow(clippy::too_many_arguments)]
    pub fn record_frame_draws_with_resources_continued(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        limits: &GraphicsDeviceLimits,
        per_draw: &[Option<FrameDrawResourceBinding<'_>>],
        native_buffers: Option<&[NativeGpuBufferBinding]>,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        self.record_frame_draws_with_resources_impl(
            command_buffer, &[color_format], render_pass, extent,
            &batch.draws, &batch.staging_bytes, limits,
            per_draw, native_buffers, None, 0, false,
        ).map(|_| ())
    }

    /// Record a render-pass segment at an explicit upload-buffer cursor.
    /// This keeps UBO ranges for A -> B -> A target passes disjoint: descriptor
    /// sets recorded for an earlier pass must not observe later pass uploads
    /// overwriting the same bytes before the GPU executes the command buffer.
    #[allow(clippy::too_many_arguments)]
    pub fn record_frame_draws_with_resources_range(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        limits: &GraphicsDeviceLimits,
        per_draw: &[Option<FrameDrawResourceBinding<'_>>],
        native_buffers: Option<&[NativeGpuBufferBinding]>,
        depth_format: Option<vk::Format>,
        initial_upload_cursor: u64,
        reset_descriptors: bool,
    ) -> Result<u64, VulkanGraphicsExecutorError> {
        self.record_frame_draws_with_resources_mrt_range(
            command_buffer, &[color_format], render_pass, extent, batch, limits,
            per_draw, native_buffers, depth_format, initial_upload_cursor,
            reset_descriptors,
        )
    }

    /// MRT-capable resource recorder. `color_formats[n]` corresponds to
    /// fragment output location / Maxwell render target RTn.
    #[allow(clippy::too_many_arguments)]
    pub fn record_frame_draws_with_resources_mrt_range(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_formats: &[vk::Format],
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        limits: &GraphicsDeviceLimits,
        per_draw: &[Option<FrameDrawResourceBinding<'_>>],
        native_buffers: Option<&[NativeGpuBufferBinding]>,
        depth_format: Option<vk::Format>,
        initial_upload_cursor: u64,
        reset_descriptors: bool,
    ) -> Result<u64, VulkanGraphicsExecutorError> {
        self.record_frame_draws_with_resources_mrt_slice(
            command_buffer, color_formats, render_pass, extent, &batch.draws,
            &batch.staging_bytes, limits, per_draw, native_buffers, depth_format,
            initial_upload_cursor, reset_descriptors,
        )
    }

    /// Borrowed-draw variant used by the live A→B→A/MRT renderer. It records
    /// a draw slice directly, so each render-target pass does not clone
    /// StagedGraphicsDraw metadata or allocate a temporary batch.
    #[allow(clippy::too_many_arguments)]
    pub fn record_frame_draws_with_resources_mrt_slice(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_formats: &[vk::Format],
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        draws: &[StagedGraphicsDraw],
        staging_bytes: &[u8],
        limits: &GraphicsDeviceLimits,
        per_draw: &[Option<FrameDrawResourceBinding<'_>>],
        native_buffers: Option<&[NativeGpuBufferBinding]>,
        depth_format: Option<vk::Format>,
        initial_upload_cursor: u64,
        reset_descriptors: bool,
    ) -> Result<u64, VulkanGraphicsExecutorError> {
        self.record_frame_draws_with_resources_impl(
            command_buffer, color_formats, render_pass, extent, draws, staging_bytes,
            limits, per_draw, native_buffers, depth_format, initial_upload_cursor,
            reset_descriptors,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_frame_draws_with_resources_impl(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_formats: &[vk::Format],
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        draws: &[StagedGraphicsDraw],
        staging_bytes: &[u8],
        limits: &GraphicsDeviceLimits,
        per_draw: &[Option<FrameDrawResourceBinding<'_>>],
        native_buffers: Option<&[NativeGpuBufferBinding]>,
        depth_format: Option<vk::Format>,
        initial_upload_cursor: u64,
        reset_descriptors: bool,
    ) -> Result<u64, VulkanGraphicsExecutorError> {
        if color_formats.is_empty() || color_formats.len() > crate::maxwell_render_target::MAX_GUEST_COLOR_TARGETS {
            return Err(VulkanGraphicsPlanError::GuestFragmentOutputMissingTarget(0).into());
        }
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        if per_draw.len() != draws.len() {
            return Err(VulkanGraphicsExecutorError::Plan(
                VulkanGraphicsPlanError::MissingVertexBindings,
            ));
        }
        if let Some(bindings) = native_buffers {
            Self::validate_native_draws(draws, bindings)?;
        }

        // Caller guarantees the single in-flight frame fence has signaled.
        // Repeated render-pass segments must not invalidate descriptor sets
        // already referenced by commands recorded earlier in this frame.
        if reset_descriptors {
            self.reset_frame_descriptors()?;
        }

        struct PreparedDraw {
            vs_mod: vk::ShaderModule,
            vs_digest: [u8; 32],
            fs_mod: vk::ShaderModule,
            fs_digest: [u8; 32],
            cbuf_placements: Vec<StagedUniformBufferBinding>,
            texture_slots: Vec<u16>,
            depth_state: Option<GraphicsPipelineDepthState>,
            stencil_state: Option<GraphicsPipelineStencilState>,
            raster_state: Option<GraphicsPipelineRasterState>,
        }

        let mut cursor = if native_buffers.is_some() {
            initial_upload_cursor
        } else {
            (staging_bytes.len() as u64).checked_add(initial_upload_cursor)
                .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?
        };
        let mut prepared = Vec::with_capacity(draws.len());
        let mut cbuf_writes: Vec<(StagedUniformBufferBinding, &[u8])> = Vec::new();
        for (draw, res_opt) in draws.iter().zip(per_draw.iter()) {
            if let Some(res) = res_opt {
                validate_draw_inputs_for_guest_shaders(&draw.plan, res.guest_shaders)?;
                if let Some(&missing_location) = res.guest_shaders.fragment_color_outputs
                    .iter()
                    .find(|&&location| usize::from(location) >= color_formats.len())
                {
                    return Err(VulkanGraphicsPlanError::GuestFragmentOutputMissingTarget(
                        missing_location,
                    ).into());
                }
                let (cbuf_placements, next_cursor) = plan_constant_buffer_uploads(
                    &res.guest_shaders.constant_buffers,
                    res.constant_buffers,
                    cursor,
                    limits,
                )?;
                cursor = next_cursor;
                for placement in &cbuf_placements {
                    let upload = res
                        .constant_buffers
                        .iter()
                        .find(|u| u.binding == placement.binding)
                        .ok_or(VulkanGraphicsPlanError::MissingConstantBuffer(
                            placement.binding,
                        ))?;
                    cbuf_writes.push((*placement, upload.bytes));
                }
                let provided_slots: Vec<u16> = res.textures.iter().map(|t| t.slot).collect();
                let texture_slots =
                    validate_texture_slots(&res.guest_shaders.textures, &provided_slots)?;
                let (vs_mod, vs_digest) = self.get_or_create_guest_shader_module(
                    &res.guest_shaders.vertex_spirv,
                    res.guest_shaders.vertex_digest,
                )?;
                let (fs_mod, fs_digest) = self.get_or_create_guest_shader_module(
                    &res.guest_shaders.fragment_spirv,
                    res.guest_shaders.fragment_digest,
                )?;
                prepared.push(PreparedDraw {
                    vs_mod,
                    vs_digest,
                    fs_mod,
                    fs_digest,
                    cbuf_placements,
                    texture_slots,
                    depth_state: res.depth_state,
                    stencil_state: res.stencil_state,
                    raster_state: res.raster_state.cloned(),
                });
            } else {
                validate_bootstrap_passthrough_inputs(&draw.plan)?;
                prepared.push(PreparedDraw {
                    vs_mod: self.vertex_module,
                    vs_digest: self.vertex_digest,
                    fs_mod: self.fragment_module,
                    fs_digest: self.fragment_digest,
                    cbuf_placements: Vec::new(),
                    texture_slots: Vec::new(),
                    depth_state: None,
                    stencil_state: None,
                    raster_state: None,
                });
            }
        }

        let total_upload_bytes = cursor;
        self.ensure_upload_capacity(total_upload_bytes)?;
        if total_upload_bytes > self.upload_buffer.capacity {
            return Err(VulkanGraphicsExecutorError::UploadBudgetExceeded);
        }
        // Production uses generation-qualified native guest VkBuffers for
        // vertex/index data. Copy the shared draw staging block only for the
        // legacy bring-up path; production uploads only the actual UBO ranges.
        if native_buffers.is_none() && !staging_bytes.is_empty() {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    staging_bytes.as_ptr(),
                    self.upload_buffer.mapped,
                    staging_bytes.len(),
                );
            }
        }
        for (placement, bytes) in &cbuf_writes {
            let end = placement
                .offset
                .checked_add(bytes.len() as u64)
                .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
            if end > total_upload_bytes || end > self.upload_buffer.capacity {
                return Err(VulkanGraphicsExecutorError::UploadBudgetExceeded);
            }
            unsafe {
                core::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    self.upload_buffer.mapped.add(placement.offset as usize),
                    bytes.len(),
                );
            }
        }
        if total_upload_bytes > 0 && !self.upload_buffer.coherent {
            let aligned = align_up_u64(total_upload_bytes, self.upload_buffer.non_coherent_atom_size)
                .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
            let range = [vk::MappedMemoryRange::default()
                .memory(self.upload_buffer.memory)
                .offset(0)
                .size(aligned)];
            unsafe {
                self.device.flush_mapped_memory_ranges(&range)?;
            }
        }

        let staging_handle = self.upload_buffer.buffer;
        for ((draw, res_opt), prep) in draws.iter().zip(per_draw.iter()).zip(prepared.iter()) {
            let uniform_bindings: Vec<u8> =
                prep.cbuf_placements.iter().map(|p| p.binding).collect();
            let (ubo_set_layout, ubo_descriptor_set) = if !uniform_bindings.is_empty() {
                let layout = self.ensure_descriptor_set_layout(&uniform_bindings)?;
                let set =
                    self.allocate_and_write_ubo_descriptor_set(layout, &prep.cbuf_placements)?;
                (Some(layout), Some(set))
            } else {
                (None, None)
            };
            let (sampler_set_layout, sampler_descriptor_set) = if !prep.texture_slots.is_empty() {
                let textures = res_opt.as_ref().map_or(&[][..], |r| r.textures);
                let layout = self.ensure_sampler_set_layout(&prep.texture_slots)?;
                let set = self.allocate_and_write_sampler_descriptor_set(layout, textures)?;
                (Some(layout), Some(set))
            } else {
                (None, None)
            };
            let raster_state = translate_guest_viewport_scissor(&draw.render_state, extent)?;
            let viewport = [raster_state.viewport];
            let scissor = [raster_state.scissor];
            unsafe {
                self.device.cmd_set_viewport(command_buffer, 0, &viewport);
                self.device.cmd_set_scissor(command_buffer, 0, &scissor);
            }
            let (pipeline_layout, pipeline) = self.ensure_pipeline_with_color_formats_and_stencil(
                &draw.plan,
                color_formats,
                render_pass,
                prep.vs_mod,
                prep.vs_digest,
                prep.fs_mod,
                prep.fs_digest,
                &uniform_bindings,
                ubo_set_layout,
                &prep.texture_slots,
                sampler_set_layout,
                prep.depth_state,
                depth_format,
                prep.stencil_state,
                prep.raster_state.as_ref(),
            )?;
            unsafe {
                self.device.cmd_bind_pipeline(
                    command_buffer,
                    vk::PipelineBindPoint::GRAPHICS,
                    pipeline,
                );
                if let Some(set0) = ubo_descriptor_set {
                    self.device.cmd_bind_descriptor_sets(
                        command_buffer,
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline_layout,
                        0,
                        &[set0],
                        &[],
                    );
                }
                if let Some(set1) = sampler_descriptor_set {
                    self.device.cmd_bind_descriptor_sets(
                        command_buffer,
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline_layout,
                        1,
                        &[set1],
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
                    let offset = draw.upload_offset.checked_add(upload.staging_offset)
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
                    let offset = draw.upload_offset.checked_add(index_spec.staging_offset)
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
        Ok(cursor)
    }


    /// Uploads staged vertex/index/UBO bytes, binds `set = 0` UBOs and
    /// `set = 1` combined image-samplers, optionally enables depth testing/writes,
    /// and records all draws using cached translated GM20B guest shaders.
    #[allow(clippy::too_many_arguments)]
    pub fn record_draws_with_guest_shaders_and_resources_and_depth(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        guest_shaders: &CompiledGuestGraphicsShaderPair,
        limits: &GraphicsDeviceLimits,
        constant_buffers: &[GuestConstantBufferUpload<'_>],
        textures: &[GuestSampledTextureBinding],
        depth_state: Option<GraphicsPipelineDepthState>,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        for draw in &batch.draws {
            validate_draw_inputs_for_guest_shaders(&draw.plan, guest_shaders)?;
        }
        let (cbuf_placements, total_upload_bytes) = plan_constant_buffer_uploads(
            &guest_shaders.constant_buffers,
            constant_buffers,
            batch.staging_bytes.len() as u64,
            limits,
        )?;
        let provided_slots: Vec<u16> = textures.iter().map(|t| t.slot).collect();
        let texture_slots = validate_texture_slots(&guest_shaders.textures, &provided_slots)?;
        let (vs_mod, vs_digest) = self.get_or_create_guest_shader_module(
            &guest_shaders.vertex_spirv,
            guest_shaders.vertex_digest,
        )?;
        let (fs_mod, fs_digest) = self.get_or_create_guest_shader_module(
            &guest_shaders.fragment_spirv,
            guest_shaders.fragment_digest,
        )?;
        self.record_draws_inner(
            command_buffer,
            color_format,
            render_pass,
            extent,
            batch,
            vs_mod,
            vs_digest,
            fs_mod,
            fs_digest,
            &cbuf_placements,
            constant_buffers,
            total_upload_bytes,
            &texture_slots,
            textures,
            depth_state,
            None,
        )
    }

    /// Uploads staged vertex/index/UBO bytes, binds `set = 0` UBOs and
    /// `set = 1` combined image-samplers for every reflected resource, and
    /// records all draws using cached translated GM20B guest shaders.
    #[allow(clippy::too_many_arguments)]
    pub fn record_draws_with_guest_shaders_and_resources(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        guest_shaders: &CompiledGuestGraphicsShaderPair,
        limits: &GraphicsDeviceLimits,
        constant_buffers: &[GuestConstantBufferUpload<'_>],
        textures: &[GuestSampledTextureBinding],
    ) -> Result<(), VulkanGraphicsExecutorError> {
        self.record_draws_with_guest_shaders_and_resources_and_depth(
            command_buffer,
            color_format,
            render_pass,
            extent,
            batch,
            guest_shaders,
            limits,
            constant_buffers,
            textures,
            None,
        )
    }

    /// Production path for manager-owned native vertex/index buffers plus guest resources.
    /// Their allocation pins must remain alive until the matching frame fence signals.
    #[allow(clippy::too_many_arguments)]
    pub fn record_draws_with_guest_shaders_resources_and_native_buffers(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        guest_shaders: &CompiledGuestGraphicsShaderPair,
        limits: &GraphicsDeviceLimits,
        constant_buffers: &[GuestConstantBufferUpload<'_>],
        textures: &[GuestSampledTextureBinding],
        native_buffers: &[NativeGpuBufferBinding],
    ) -> Result<(), VulkanGraphicsExecutorError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        Self::validate_native_batch(batch, native_buffers)?;
        for draw in &batch.draws {
            validate_draw_inputs_for_guest_shaders(&draw.plan, guest_shaders)?;
        }
        let (placements, total) = plan_constant_buffer_uploads(
            &guest_shaders.constant_buffers,
            constant_buffers,
            batch.staging_bytes.len() as u64,
            limits,
        )?;
        let slots: Vec<u16> = textures.iter().map(|t| t.slot).collect();
        let texture_slots = validate_texture_slots(&guest_shaders.textures, &slots)?;
        let (vs, vs_digest) = self.get_or_create_guest_shader_module(
            &guest_shaders.vertex_spirv, guest_shaders.vertex_digest,
        )?;
        let (fs, fs_digest) = self.get_or_create_guest_shader_module(
            &guest_shaders.fragment_spirv, guest_shaders.fragment_digest,
        )?;
        self.record_draws_inner(
            command_buffer, color_format, render_pass, extent, batch,
            vs, vs_digest, fs, fs_digest, &placements, constant_buffers, total,
            &texture_slots, textures, None, Some(native_buffers),
        )
    }

    /// Strict live-shell adapter. The current shell staging contract does not
    /// yet carry a compiled guest shader pair, so it must not bind bootstrap
    /// shaders as a substitute. Native backing is validated, then the draw is
    /// rejected before recording commands until that shader handoff is wired.
    pub fn record_draws_with_native_buffers(
        &mut self,
        _command_buffer: vk::CommandBuffer,
        _color_format: vk::Format,
        _render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        native_buffers: &[NativeGpuBufferBinding],
    ) -> Result<(), VulkanGraphicsExecutorError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        Self::validate_native_batch(batch, native_buffers)?;
        if batch.draws.is_empty() {
            return Ok(());
        }
        Err(VulkanGraphicsExecutorError::MissingGuestShaderForDraw)
    }

    /// Uploads staged vertex/index/uniform-buffer bytes, binds `set = 0` UBO
    /// descriptors, and records draws using cached GM20B shaders with no
    /// sampled textures bound (fails closed if any texture slot is required).
    #[allow(clippy::too_many_arguments)]
    pub fn record_draws_with_guest_shaders_and_uniforms(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        guest_shaders: &CompiledGuestGraphicsShaderPair,
        limits: &GraphicsDeviceLimits,
        constant_buffers: &[GuestConstantBufferUpload<'_>],
    ) -> Result<(), VulkanGraphicsExecutorError> {
        self.record_draws_with_guest_shaders_and_resources(
            command_buffer,
            color_format,
            render_pass,
            extent,
            batch,
            guest_shaders,
            limits,
            constant_buffers,
            &[],
        )
    }

    /// Uploads staged vertex/index bytes and records all draws using translated
    /// Switch GM20B guest shaders with no uniforms or textures bound.
    pub fn record_draws_with_guest_shaders(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        guest_shaders: &CompiledGuestGraphicsShaderPair,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        let default_limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        self.record_draws_with_guest_shaders_and_resources(
            command_buffer,
            color_format,
            render_pass,
            extent,
            batch,
            guest_shaders,
            &default_limits,
            &[],
            &[],
        )
    }
}

impl Drop for VulkanGraphicsDrawExecutor {
    fn drop(&mut self) {
        self.pipelines.clear();
        unsafe {
            if self.descriptor_pool != vk::DescriptorPool::null() {
                self.device.destroy_descriptor_pool(self.descriptor_pool, None);
            }
        }
        self.descriptor_set_layouts.clear();
        self.sampler_set_layouts.clear();
        self.guest_shader_modules.clear();
        unsafe {
            if self.fragment_module != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.fragment_module, None);
            }
            if self.vertex_module != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.vertex_module, None);
            }
            if self.pipeline_cache != vk::PipelineCache::null() {
                self.device.destroy_pipeline_cache(self.pipeline_cache, None);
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
    fn translates_maxwell_viewport_transform_and_packed_scissor() {
        use crate::maxwell_render_state::RawMethodValue;
        let mut state = crate::maxwell_render_state::MaxwellRenderStateSnapshot::default();
        let extent = vk::Extent2D { width: 1280, height: 720 };
        let defaults = translate_guest_viewport_scissor(&state, extent).unwrap();
        assert_eq!(defaults.viewport.x, 0.0);
        assert_eq!(defaults.viewport.y, 0.0);
        assert_eq!(defaults.viewport.width, 1280.0);
        assert_eq!(defaults.viewport.height, 720.0);
        assert_eq!(defaults.scissor.offset, vk::Offset2D { x: 0, y: 0 });
        assert_eq!(defaults.scissor.extent, extent);

        let transform = &mut state.viewport_transforms[0];
        transform.scale_x = RawMethodValue { raw: 640.0f32.to_bits(), valid: 1 };
        transform.scale_y = RawMethodValue { raw: (-360.0f32).to_bits(), valid: 1 };
        transform.offset_x = RawMethodValue { raw: 640.0f32.to_bits(), valid: 1 };
        transform.offset_y = RawMethodValue { raw: 360.0f32.to_bits(), valid: 1 };
        let clip = &mut state.viewport_clips[0];
        clip.min_z = RawMethodValue { raw: 0.0f32.to_bits(), valid: 1 };
        clip.max_z = RawMethodValue { raw: 1.0f32.to_bits(), valid: 1 };
        let scissor = &mut state.scissors[0];
        scissor.enable = RawMethodValue { raw: 1, valid: 1 };
        scissor.horizontal = RawMethodValue { raw: (400 << 16) | 100, valid: 1 };
        scissor.vertical = RawMethodValue { raw: (250 << 16) | 50, valid: 1 };

        let translated = translate_guest_viewport_scissor(&state, extent).unwrap();
        assert_eq!(translated.viewport.x, 0.0);
        assert_eq!(translated.viewport.y, 720.0);
        assert_eq!(translated.viewport.width, 1280.0);
        assert_eq!(translated.viewport.height, -720.0);
        assert_eq!(translated.viewport.min_depth, 0.0);
        assert_eq!(translated.viewport.max_depth, 1.0);
        assert_eq!(translated.scissor.offset, vk::Offset2D { x: 100, y: 50 });
        assert_eq!(translated.scissor.extent, vk::Extent2D { width: 300, height: 200 });
    }

    #[test]
    fn clamps_scissor_to_guest_framebuffer_and_rejects_partial_viewport_state() {
        use crate::maxwell_render_state::RawMethodValue;
        let mut state = crate::maxwell_render_state::MaxwellRenderStateSnapshot::default();
        state.scissors[0].enable = RawMethodValue { raw: 1, valid: 1 };
        state.scissors[0].horizontal = RawMethodValue { raw: (1500 << 16) | 1200, valid: 1 };
        state.scissors[0].vertical = RawMethodValue { raw: (900 << 16) | 700, valid: 1 };
        let clamped = translate_guest_viewport_scissor(
            &state, vk::Extent2D { width: 1280, height: 720 },
        ).unwrap();
        assert_eq!(clamped.scissor.offset, vk::Offset2D { x: 1200, y: 700 });
        assert_eq!(clamped.scissor.extent, vk::Extent2D { width: 80, height: 20 });

        state.viewport_transforms[0].scale_x = RawMethodValue {
            raw: 640.0f32.to_bits(), valid: 1,
        };
        assert!(matches!(
            translate_guest_viewport_scissor(
                &state, vk::Extent2D { width: 1280, height: 720 },
            ),
            Err(VulkanGraphicsPlanError::InvalidGuestViewportTransform),
        ));
    }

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
    fn pipeline_cache_key_binds_mrt_attachment_count_and_order() {
        let single = compute_pipeline_cache_key_full_with_formats(
            42, &[vk::Format::B8G8R8A8_UNORM], [1; 32], [2; 32],
            &[], &[], None, None,
        );
        let mrt = compute_pipeline_cache_key_full_with_formats(
            42,
            &[vk::Format::B8G8R8A8_UNORM, vk::Format::R8G8B8A8_UNORM],
            [1; 32], [2; 32], &[], &[], None, None,
        );
        let swapped = compute_pipeline_cache_key_full_with_formats(
            42,
            &[vk::Format::R8G8B8A8_UNORM, vk::Format::B8G8R8A8_UNORM],
            [1; 32], [2; 32], &[], &[], None, None,
        );
        assert_ne!(single, mrt);
        assert_ne!(mrt, swapped);
    }

    #[test]
    fn guest_gm20b_shader_pair_matches_bringup_triangle_and_rejects_mismatches() {
        let (vs_bytes, fs_bytes) =
            crate::maxwell_gm20b_graphics::build_gm20b_passthrough_program_pair();
        let pair = CompiledGuestGraphicsShaderPair::from_gm20b_programs(&vs_bytes, &fs_bytes).unwrap();
        assert!(pair.constant_buffers.is_empty());
        assert_eq!(pair.fragment_color_outputs, vec![0]);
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

        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let buf_ok = vec![0x55u8; 80];
        let (placements, total) = plan_constant_buffer_uploads(
            &pair.constant_buffers,
            &[GuestConstantBufferUpload {
                binding: 1,
                bytes: &buf_ok,
            }],
            96,
            &limits,
        )
        .unwrap();
        assert_eq!(
            placements,
            vec![StagedUniformBufferBinding {
                binding: 1,
                offset: 256,
                range: 80,
            }]
        );
        assert_eq!(total, 336);

        // Missing bank fails closed.
        assert_eq!(
            plan_constant_buffer_uploads(&pair.constant_buffers, &[], 0, &limits),
            Err(VulkanGraphicsPlanError::MissingConstantBuffer(1))
        );
        // Undersized bank fails closed.
        let buf_short = vec![0u8; 64];
        assert_eq!(
            plan_constant_buffer_uploads(
                &pair.constant_buffers,
                &[GuestConstantBufferUpload {
                    binding: 1,
                    bytes: &buf_short,
                }],
                0,
                &limits,
            ),
            Err(VulkanGraphicsPlanError::ConstantBufferTooSmall {
                binding: 1,
                provided: 64,
                required: 80,
            })
        );
        // Duplicate binding fails closed.
        assert_eq!(
            plan_constant_buffer_uploads(
                &pair.constant_buffers,
                &[
                    GuestConstantBufferUpload { binding: 1, bytes: &buf_ok },
                    GuestConstantBufferUpload { binding: 1, bytes: &buf_ok },
                ],
                0,
                &limits,
            ),
            Err(VulkanGraphicsPlanError::DuplicateConstantBufferBinding(1))
        );
        // Unexpected bank fails closed.
        assert_eq!(
            plan_constant_buffer_uploads(
                &pair.constant_buffers,
                &[
                    GuestConstantBufferUpload { binding: 1, bytes: &buf_ok },
                    GuestConstantBufferUpload { binding: 2, bytes: &buf_ok },
                ],
                0,
                &limits,
            ),
            Err(VulkanGraphicsPlanError::UnexpectedConstantBuffer(2))
        );
        // Over maxUniformBufferRange fails closed.
        let mut tiny_ubo = limits;
        tiny_ubo.max_uniform_buffer_range = 64;
        assert_eq!(
            plan_constant_buffer_uploads(
                &pair.constant_buffers,
                &[GuestConstantBufferUpload {
                    binding: 1,
                    bytes: &buf_ok,
                }],
                0,
                &tiny_ubo,
            ),
            Err(VulkanGraphicsPlanError::DeviceLimitExceeded("maxUniformBufferRange"))
        );
    }

    #[test]
    fn pipeline_cache_key_binds_descriptor_bindings() {
        let none = compute_pipeline_cache_key(42, vk::Format::B8G8R8A8_UNORM, [1; 32], [2; 32]);
        let one = compute_pipeline_cache_key_with_descriptors(
            42,
            vk::Format::B8G8R8A8_UNORM,
            [1; 32],
            [2; 32],
            &[1],
        );
        let two = compute_pipeline_cache_key_with_descriptors(
            42,
            vk::Format::B8G8R8A8_UNORM,
            [1; 32],
            [2; 32],
            &[1, 2],
        );
        assert_ne!(none, one);
        assert_ne!(one, two);
        assert_ne!(none, two);
        let with_tex = compute_pipeline_cache_key_with_all_descriptors(
            42,
            vk::Format::B8G8R8A8_UNORM,
            [1; 32],
            [2; 32],
            &[1],
            &[2],
        );
        assert_ne!(one, with_tex);
        assert_ne!(two, with_tex);
        let with_depth = compute_pipeline_cache_key_full(
            42,
            vk::Format::B8G8R8A8_UNORM,
            [1; 32],
            [2; 32],
            &[1],
            &[2],
            Some(GraphicsPipelineDepthState::default_less_write()),
            None,
        );
        assert_ne!(with_tex, with_depth);
    }

    #[test]
    fn guest_shader_pair_reflects_and_validates_texture_slots() {
        use crate::maxwell_gm20b_graphics::encode;
        use crate::maxwell_sph::{
            MaxwellSphHeader, SphInterpMode, ATTR_OFFSET_GENERIC_BASE, ATTR_OFFSET_POSITION_BASE,
            MAXWELL_COLOR_TARGET_COUNT, MAXWELL_GENERIC_ATTR_COUNT,
        };
        let mut vs_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_in[0] = [true; 4];
        let mut vs_out = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_out[0] = [true, true, false, false];
        let vs_sph = MaxwellSphHeader::vertex_with_io(vs_in, [true; 4], vs_out);
        let vs_bytes = encode::pack_program(
            &vs_sph,
            &[
                encode::ald(0, ATTR_OFFSET_GENERIC_BASE, 4),
                encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4),
                encode::ast(0, ATTR_OFFSET_GENERIC_BASE, 2),
                encode::exit_al(),
            ],
        );
        let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        fs_in[0] = [SphInterpMode::ScreenLinear, SphInterpMode::ScreenLinear, SphInterpMode::Unused, SphInterpMode::Unused];
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let fs_sph = MaxwellSphHeader::pixel_with_io([false; 4], fs_in, fs_out, false);
        let fs_bytes = encode::pack_program(
            &fs_sph,
            &[
                encode::ipa(4, ATTR_OFFSET_GENERIC_BASE, 0, 255, false),
                encode::ipa(5, ATTR_OFFSET_GENERIC_BASE + 4, 0, 255, false),
                encode::texs_t2d(0, 2, 4, 4, 5, 3, false),
                encode::exit_al(),
            ],
        );
        let pair = CompiledGuestGraphicsShaderPair::from_gm20b_programs(&vs_bytes, &fs_bytes).unwrap();
        assert_eq!(pair.textures.get(&3), Some(&false));
        assert_eq!(validate_texture_slots(&pair.textures, &[3]), Ok(vec![3]));
        assert_eq!(
            validate_texture_slots(&pair.textures, &[]),
            Err(VulkanGraphicsPlanError::MissingTextureBinding(3))
        );
        assert_eq!(
            validate_texture_slots(&pair.textures, &[3, 3]),
            Err(VulkanGraphicsPlanError::DuplicateTextureBinding(3))
        );
        assert_eq!(
            validate_texture_slots(&pair.textures, &[3, 7]),
            Err(VulkanGraphicsPlanError::UnexpectedTextureBinding(7))
        );
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
