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
//! `MAX_CACHED_GUEST_SHADER_MODULES`). Bootstrap passthrough shaders and
//! shaderless draws exist only in unit tests or the explicit
//! `bringup-diagnostics` feature; normal production builds create no bootstrap
//! shader modules and reject draws without translated guest shaders. Failed
//! guest shader translation never silently falls back to test shaders. Pipelines
//! are cached with dynamic viewport/scissor to avoid resize rebuilds on TBDR.
//!
//! SCOPE BOUNDARY:
//! Straight-line GM20B Vertex/Fragment programs with reflected uniform-buffer
//! descriptors and the bounded B197 TLD.B.LZ texture-fetch subset execute through
//! this path. One single-layer PITCH B197 RT0 target is supported through an
//! offscreen Vulkan color attachment and native guest-buffer upload/writeback.
//! General control flow, filtered sampler instructions, block-linear/array
//! render targets, MRT, depth/stencil, and full Maxwell viewport/scissor
//! translation remain unsupported and must fail closed.

use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use crate::maxwell_blend_state::{
    decode_guest_blend_attachment as decode_b197_blend_attachment, GuestColorBlendAttachment,
    MaxwellBlendStateError,
};
use crate::maxwell_logic_op_state::{
    decode_guest_logic_op as decode_b197_logic_op, vk_format_supports_logic_op,
    GuestLogicOpState, MaxwellLogicOpStateError,
};
#[cfg(any(test, feature = "bringup-diagnostics"))]
use crate::maxwell_command_processor::MaxwellCommandProcessorState;
use crate::maxwell_gm20b_graphics::{
    decode_and_lower_gm20b_graphics_program, validate_vertex_fragment_linkage, Gm20bDecodeError,
    Gm20bGraphicsIr, Gm20bGraphicsOp,
    MAXWELL_CBUF_BANKS,
};
#[cfg(any(test, feature = "bringup-diagnostics"))]
use crate::maxwell_graphics_spirv::emit_bootstrap_graphics_shader_pair;
use crate::maxwell_graphics_spirv::{
    emit_gm20b_graphics_spirv, remap_dual_source_fragment_output,
    DualSourceOutputRemapError,
};
#[cfg(any(test, feature = "bringup-diagnostics"))]
use crate::maxwell_pushbuffer::{PACKET_IMMEDIATE, PACKET_INCREMENTING};
use crate::maxwell_shader_ir::ShaderStage;
use crate::maxwell_shader_spirv::{SpirvEmitError, SpirvShaderModule};
use crate::maxwell_vertex_format::{BackendTopology, BackendVertexFormat};
use crate::maxwell_render_state::MaxwellRenderStateSnapshot;
use crate::maxwell_render_target_state::{
    decode_enabled_color_targets, MaxwellColorTargetDescriptor,
};
use crate::maxwell_vulkan_draw_description::{
    GuestGpuMemoryReader, MaxwellVulkanDrawDescription, MaxwellVulkanVertexAttribute,
    MaxwellVulkanVertexBinding,
};
use crate::parallel_runtime_contracts::GpuAllocationIdentity;
use crate::sha256::Sha256;
use ash::{vk, vk::Handle, Device};
use std::collections::{BTreeMap, HashMap};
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
/// Descriptor sets allocated for one recorded frame before the pool is reset.
pub const MAX_GUEST_DESCRIPTOR_SETS_PER_FRAME: usize = 256;
pub const MAX_GUEST_UBO_BINDINGS_PER_PIPELINE: usize =
    crate::maxwell_gm20b_graphics::MAXWELL_CBUF_BANKS as usize * 2;
/// Total retained guest SPIR-V words per device (16 MiB).
pub const MAX_CACHED_GUEST_SHADER_WORDS: usize = 4 * 1024 * 1024;

const PIPELINE_CACHE_KEY_SCHEMA: u32 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphicsDeviceLimits {
    pub max_vertex_input_attributes: u32,
    pub max_vertex_input_bindings: u32,
    pub max_vertex_input_binding_stride: u32,
    pub max_vertex_input_attribute_offset: u32,
    pub max_framebuffer_width: u32,
    pub max_framebuffer_height: u32,
    pub max_per_stage_descriptor_uniform_buffers: u32,
    pub max_descriptor_set_uniform_buffers: u32,
    pub max_per_stage_descriptor_sampled_images: u32,
    pub max_descriptor_set_sampled_images: u32,
    pub max_uniform_buffer_range: u32,
    pub min_uniform_buffer_offset_alignment: u64,
    pub non_coherent_atom_size: u64,
    pub supports_uint8_index: bool,
    pub supports_triangle_fan: bool,
    /// True only when VkDevice was created with the optional dualSrcBlend feature.
    pub supports_dual_src_blend: bool,
    /// True only when VkDevice was created with the optional logicOp feature.
    pub supports_logic_op: bool,
    /// Vulkan maxFragmentDualSrcAttachments; dual-source blending needs at least one.
    pub max_fragment_dual_src_attachments: u32,
}

/// Calculates a centered 16:9 game viewport inside the physical display.
/// On the Phone (3a)'s wider landscape surface this leaves side bars instead of
/// stretching Switch output to the panel's approximately 20:9 aspect ratio.
pub fn select_16_9_viewport(
    extent: vk::Extent2D,
) -> Option<(vk::Viewport, vk::Rect2D)> {
    if extent.width == 0 || extent.height == 0 {
        return None;
    }

    let width = u64::from(extent.width);
    let height = u64::from(extent.height);
    let (content_width, content_height) = if width.checked_mul(9)? > height.checked_mul(16)? {
        (height.checked_mul(16)? / 9, height)
    } else {
        (width, width.checked_mul(9)? / 16)
    };
    if content_width == 0 || content_height == 0 {
        return None;
    }

    let offset_x = (width - content_width) / 2;
    let offset_y = (height - content_height) / 2;
    let x = i32::try_from(offset_x).ok()?;
    let y = i32::try_from(offset_y).ok()?;
    let viewport = vk::Viewport {
        x: x as f32,
        y: y as f32,
        width: content_width as f32,
        height: content_height as f32,
        min_depth: 0.0,
        max_depth: 1.0,
    };
    let scissor = vk::Rect2D {
        offset: vk::Offset2D { x, y },
        extent: vk::Extent2D {
            width: u32::try_from(content_width).ok()?,
            height: u32::try_from(content_height).ok()?,
        },
    };
    Some((viewport, scissor))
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
            max_per_stage_descriptor_uniform_buffers: 12,
            max_descriptor_set_uniform_buffers: 72,
            max_per_stage_descriptor_sampled_images: 16,
            max_descriptor_set_sampled_images: 96,
            max_uniform_buffer_range: 16_384,
            min_uniform_buffer_offset_alignment: 256,
            non_coherent_atom_size: 256,
            supports_uint8_index: false,
            supports_triangle_fan: true,
            supports_dual_src_blend: false,
            supports_logic_op: false,
            max_fragment_dual_src_attachments: 0,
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
            max_per_stage_descriptor_uniform_buffers: limits.max_per_stage_descriptor_uniform_buffers,
            max_descriptor_set_uniform_buffers: limits.max_descriptor_set_uniform_buffers,
            max_per_stage_descriptor_sampled_images: limits.max_per_stage_descriptor_sampled_images,
            max_descriptor_set_sampled_images: limits.max_descriptor_set_sampled_images,
            max_uniform_buffer_range: limits.max_uniform_buffer_range,
            min_uniform_buffer_offset_alignment: limits.min_uniform_buffer_offset_alignment.max(1),
            non_coherent_atom_size: limits.non_coherent_atom_size.max(1),
            supports_uint8_index,
            supports_triangle_fan,
            supports_dual_src_blend: false,
            supports_logic_op: false,
            max_fragment_dual_src_attachments: limits.max_fragment_dual_src_attachments,
        }
    }

    /// Record dual-source support only when the feature will be enabled on
    /// VkDevice and the physical device reports at least one dual-source target.
    pub fn with_dual_src_blend_feature(mut self, enabled: bool) -> Self {
        self.supports_dual_src_blend =
            enabled && self.max_fragment_dual_src_attachments >= 1;
        self
    }

    /// Record the optional logicOp feature only after it has been enabled on VkDevice.
    pub fn with_logic_op_feature(mut self, enabled: bool) -> Self {
        self.supports_logic_op = enabled;
        self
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
    AllocationFailure,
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
    /// Vertex input binding id. None for index and constant-buffer uploads.
    pub binding_id: Option<u8>,
    /// SPIR-V descriptor binding for a shader constant-buffer upload.
    pub descriptor_binding: Option<u32>,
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
    /// Generation/revision-checked UBO payloads, one per reflected shader binding.
    pub constant_buffer_uploads: Vec<GuestBufferUploadSpec>,
    pub total_staging_bytes: u64,
}

/// Staging plan paired with the exact uploaded bytes for one draw.
#[derive(Clone, Debug)]
pub struct StagedGraphicsDraw {
    pub plan: VulkanDrawCommandPlan,
    pub upload_offset: u64,
    /// Exact B197 texture/sampler pool state captured when this draw trigger
    /// was decoded. It must not be replaced by a later pushbuffer's state.
    pub render_state_snapshot: MaxwellRenderStateSnapshot,
    /// Exact guest shader pair captured for this draw. None is reserved for
    /// explicit bootstrap/bring-up draws with no guest shaders attached.
    pub guest_shaders: Option<Arc<CompiledGuestGraphicsShaderPair>>,
}

#[derive(Clone, Debug)]
pub struct StagedGraphicsDrawBatch {
    pub draws: Vec<StagedGraphicsDraw>,
    pub staging_bytes: Vec<u8>,
}

/// A fully generation- and revision-qualified native VkBuffer for one guest
/// vertex, index, or constant-buffer range. The handle remains valid only while
/// the owning GPU memory manager allocation is pinned by the associated submission.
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

#[derive(Clone, Copy, Debug)]
struct GuestUniformBufferDescriptorBinding {
    binding: u32,
    buffer_info: vk::DescriptorBufferInfo,
}

/// Owner contract for one Vulkan image used by a translated guest texture fetch.
/// Implementations must report the guest allocation identity/revision they were
/// uploaded from, and must not report ready until the upload fence has retired.
pub trait GuestTextureImageOwner {
    fn guest_resource_identity(&self) -> Option<GuestGpuBufferIdentity>;
    fn guest_content_revision(&self) -> Option<u64>;
    fn image_view(&self) -> vk::ImageView;
    fn image_layout(&self) -> vk::ImageLayout;
    fn is_ready_for_sampling(&self) -> bool;
}

/// Validated mapping from one compile-time TIC index to a fence-retained image
/// owner. The owner borrow is returned in RecordedGuestTextureLeases after
/// recording, so the caller must keep that token alive until the queue fence.
#[derive(Clone, Copy)]
pub struct NativeGuestTextureBinding<'a> {
    pub texture_index: u32,
    pub guest_identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
    pub owner: &'a dyn GuestTextureImageOwner,
}

impl<'a> NativeGuestTextureBinding<'a> {
    pub fn new(
        texture_index: u32,
        guest_identity: GuestGpuBufferIdentity,
        content_revision: u64,
        owner: &'a dyn GuestTextureImageOwner,
    ) -> Option<Self> {
        if !owner.is_ready_for_sampling()
            || owner.image_view() == vk::ImageView::null()
            || owner.image_layout() != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            || owner.guest_resource_identity() != Some(guest_identity)
            || owner.guest_content_revision() != Some(content_revision)
        {
            return None;
        }
        Some(Self {
            texture_index,
            guest_identity,
            content_revision,
            owner,
        })
    }
}

/// Keep these leases alive until the command buffer that used the sampled image
/// has completed. Dropping the token releases the Rust borrows of the images.
pub struct RecordedGuestTextureLeases<'a> {
    owners: Vec<&'a dyn GuestTextureImageOwner>,
}

impl RecordedGuestTextureLeases<'_> {
    pub fn len(&self) -> usize { self.owners.len() }
    pub fn is_empty(&self) -> bool { self.owners.is_empty() }
}

#[derive(Clone, Copy)]
struct GuestSampledImageDescriptorBinding<'a> {
    binding: u32,
    image_info: vk::DescriptorImageInfo,
    owner: &'a dyn GuestTextureImageOwner,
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


/// Host image view corresponding to one compile-time guest TIC index.
/// Callers may publish only images whose transfer fence has retired and whose
/// layout is SHADER_READ_ONLY_OPTIMAL.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeGpuTextureBinding {
    pub texture_index: u32,
    pub image_view: vk::ImageView,
    pub image_layout: vk::ImageLayout,
}

impl NativeGpuTextureBinding {
    pub fn from_ready_image_view(
        texture_index: u32,
        image_view: vk::ImageView,
        image_layout: vk::ImageLayout,
    ) -> Option<Self> {
        if image_view == vk::ImageView::null()
            || image_layout != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        {
            return None;
        }
        Some(Self { texture_index, image_view, image_layout })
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

/// Compute the actual mapped VkDeviceMemory requirement, not just the logical
/// VkBuffer capacity. Driver padding and non-coherent atom alignment must remain
/// inside the same staging-memory budget.
fn checked_staging_allocation_size(
    requirements_size: u64,
    buffer_capacity: u64,
    atom_size: u64,
) -> Result<u64, VulkanGraphicsExecutorError> {
    let allocation_size = align_up_u64(
        requirements_size.max(buffer_capacity),
        atom_size,
    ).ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
    if allocation_size > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
        return Err(VulkanGraphicsExecutorError::UploadBudgetExceeded);
    }
    Ok(allocation_size)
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

    let mut sorted_bindings: Vec<&MaxwellVulkanVertexBinding> = Vec::new();
    sorted_bindings.try_reserve_exact(description.bindings.len())
        .map_err(|_| VulkanGraphicsPlanError::AllocationFailure)?;
    sorted_bindings.extend(description.bindings.iter());
    sorted_bindings.sort_unstable_by_key(|binding| binding.buffer_id);

    let mut bindings = Vec::new();
    bindings.try_reserve_exact(sorted_bindings.len())
        .map_err(|_| VulkanGraphicsPlanError::AllocationFailure)?;
    let mut vertex_uploads = Vec::new();
    vertex_uploads.try_reserve_exact(sorted_bindings.len())
        .map_err(|_| VulkanGraphicsPlanError::AllocationFailure)?;
    let mut cursor = 0u64;
    let mut binding_ids = Vec::new();
    binding_ids.try_reserve_exact(sorted_bindings.len())
        .map_err(|_| VulkanGraphicsPlanError::AllocationFailure)?;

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
            descriptor_binding: None,
            gpu_address: binding.gpu_address,
            byte_len: binding.required_bytes,
            staging_offset: aligned,
            identity: binding.identity,
            content_revision: binding.content_revision,
        });
        binding_ids.push(binding.buffer_id);
        cursor = next_cursor;
    }

    let mut sorted_attributes: Vec<&MaxwellVulkanVertexAttribute> = Vec::new();
    sorted_attributes.try_reserve_exact(description.attributes.len())
        .map_err(|_| VulkanGraphicsPlanError::AllocationFailure)?;
    sorted_attributes.extend(description.attributes.iter());
    sorted_attributes.sort_unstable_by_key(|attribute| attribute.attribute_index);
    let mut attributes = Vec::new();
    attributes.try_reserve_exact(sorted_attributes.len())
        .map_err(|_| VulkanGraphicsPlanError::AllocationFailure)?;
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
                    descriptor_binding: None,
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
        constant_buffer_uploads: Vec::new(),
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
    UnsupportedTextureBinding,
    UnsupportedColorTargetOutput(u8),
    MissingPrimaryColorOutputForDualSource,
    UnsupportedFragmentDepthOutput,
    AllocationFailure,
}

/// Validate the fragment output interface supported by the current
/// single-color-attachment presenter. The shader IR already carries the exact
/// SPH OMAP masks; checking them here prevents RT1..RT7 from being silently
/// discarded by a one-attachment Vulkan render pass.
pub fn validate_fragment_output_targets(
    outputs: &[[bool; 4]; crate::maxwell_sph::MAXWELL_COLOR_TARGET_COUNT],
    writes_depth: bool,
) -> Result<(), Gm20bShaderCompileError> {
    validate_fragment_output_targets_impl(outputs, writes_depth, false)
}

/// Shader compilation permits guest RT1 to be present as a *candidate* for
/// dual-source blending. The draw-time blend state decides whether RT1 is
/// remapped to Vulkan Location 0 / Index 1 or rejected as unsupported MRT.
fn validate_fragment_output_targets_for_shader(
    outputs: &[[bool; 4]; crate::maxwell_sph::MAXWELL_COLOR_TARGET_COUNT],
    writes_depth: bool,
) -> Result<(), Gm20bShaderCompileError> {
    validate_fragment_output_targets_impl(outputs, writes_depth, true)
}

fn validate_fragment_output_targets_impl(
    outputs: &[[bool; 4]; crate::maxwell_sph::MAXWELL_COLOR_TARGET_COUNT],
    writes_depth: bool,
    allow_secondary_source_candidate: bool,
) -> Result<(), Gm20bShaderCompileError> {
    if allow_secondary_source_candidate
        && outputs[1].iter().any(|enabled| *enabled)
        && !outputs[0].iter().any(|enabled| *enabled)
    {
        return Err(Gm20bShaderCompileError::MissingPrimaryColorOutputForDualSource);
    }
    for (index, components) in outputs.iter().enumerate().skip(1) {
        if index == 1 && allow_secondary_source_candidate {
            continue;
        }
        if components.iter().any(|enabled| *enabled) {
            return Err(Gm20bShaderCompileError::UnsupportedColorTargetOutput(index as u8));
        }
    }
    if writes_depth {
        return Err(Gm20bShaderCompileError::UnsupportedFragmentDepthOutput);
    }
    Ok(())
}

/// Validate the default swapchain-only recording path. Guest-target recording
/// uses the separate PITCH target API and verifies that every draw references
/// the exact target whose image/buffer lifetime is pinned through the frame fence.
/// Keep this validation independent so it can be exercised without a VkDevice.
pub fn validate_guest_render_target_binding(
    snapshot: &MaxwellRenderStateSnapshot,
) -> Result<(), VulkanGraphicsExecutorError> {
    let targets = decode_enabled_color_targets(snapshot)
        .map_err(|_| VulkanGraphicsExecutorError::InvalidGuestRenderTarget)?;
    if targets.iter().any(Option::is_some) {
        return Err(VulkanGraphicsExecutorError::GuestRenderTargetNotBound);
    }
    Ok(())
}

/// Decode and validate B197 blend state for the bounded single-attachment Vulkan path. The
/// per-target B197 enable value is a one-bit boolean; any other payload is
/// malformed, while an enabled target requires blend factors/ops to be
/// translated into VkPipelineColorBlendAttachmentState before recording.
fn decode_guest_blend_state(
    snapshot: &MaxwellRenderStateSnapshot,
) -> Result<GuestColorBlendAttachment, VulkanGraphicsExecutorError> {
    decode_b197_blend_attachment(snapshot).map_err(|error| match error {
        MaxwellBlendStateError::UnsupportedBlendTarget(index) => {
            VulkanGraphicsExecutorError::GuestBlendStateNotSupported(index)
        }
        MaxwellBlendStateError::InvalidBlendEnable { .. }
        | MaxwellBlendStateError::InvalidSeparateAlpha(_) => {
            VulkanGraphicsExecutorError::InvalidGuestBlendState
        }
        other => VulkanGraphicsExecutorError::GuestBlendState(other),
    })
}

pub fn validate_guest_blend_state(
    snapshot: &MaxwellRenderStateSnapshot,
) -> Result<(), VulkanGraphicsExecutorError> {
    decode_guest_blend_state(snapshot).map(|_| ())
}

/// Validate the Vulkan feature and RT0 format requirements for an enabled
/// Maxwell logic operation. Maxwell logic operations and blending are treated
/// as mutually exclusive state; simultaneous enablement fails closed.
pub fn validate_guest_logic_op_request(
    logic_op_state: GuestLogicOpState,
    blend_state: GuestColorBlendAttachment,
    limits: &GraphicsDeviceLimits,
    color_format: vk::Format,
) -> Result<(), VulkanGraphicsExecutorError> {
    if !logic_op_state.enabled {
        return Ok(());
    }
    if !limits.supports_logic_op {
        return Err(VulkanGraphicsExecutorError::GuestLogicOpUnsupported);
    }
    if blend_state.enabled {
        return Err(VulkanGraphicsExecutorError::GuestLogicOpBlendConflict);
    }
    if !vk_format_supports_logic_op(color_format) {
        return Err(VulkanGraphicsExecutorError::GuestLogicOpFormatUnsupported(color_format));
    }
    Ok(())
}

/// Decode the exact B197 register snapshot and validate the active Vulkan
/// device/format contract before selecting or creating a graphics pipeline.
pub fn validate_guest_logic_op_state(
    snapshot: &MaxwellRenderStateSnapshot,
    blend_state: GuestColorBlendAttachment,
    limits: &GraphicsDeviceLimits,
    color_format: vk::Format,
) -> Result<GuestLogicOpState, VulkanGraphicsExecutorError> {
    let state = decode_b197_logic_op(snapshot)
        .map_err(VulkanGraphicsExecutorError::GuestLogicOpState)?;
    validate_guest_logic_op_request(state, blend_state, limits, color_format)?;
    Ok(state)
}

/// Enforce Vulkan's optional dual-source feature/limit and the shader's
/// secondary output contract before a pipeline or draw command is recorded.
pub fn validate_dual_source_blend_request(
    blend_state: GuestColorBlendAttachment,
    limits: &GraphicsDeviceLimits,
    has_secondary_fragment_output: bool,
) -> Result<(), VulkanGraphicsExecutorError> {
    if blend_state.uses_dual_source() {
        if !limits.supports_dual_src_blend
            || limits.max_fragment_dual_src_attachments < 1
        {
            return Err(VulkanGraphicsExecutorError::DualSourceBlendUnsupported);
        }
        if !has_secondary_fragment_output {
            return Err(VulkanGraphicsExecutorError::MissingDualSourceFragmentOutput);
        }
    } else if has_secondary_fragment_output {
        // RT1 is not a second framebuffer attachment in this single-target
        // backend. Without SRC1 factors it would be unsupported MRT.
        return Err(VulkanGraphicsExecutorError::UnexpectedSecondaryFragmentOutput);
    }
    Ok(())
}

/// One compile-time-known bindless TIC reference used by TLD.B.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestTextureDescriptorBinding {
    pub stage: ShaderStage,
    pub texture_index: u32,
    pub sampler_index: u32,
    pub descriptor_binding: u32,
}

pub const MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE: usize = 32;
pub const GUEST_TEXTURE_DESCRIPTOR_BINDING_BASE: u32 = 36;

/// Validated, linked, SPIR-V 1.3 vertex/fragment shader pair translated from raw
/// Switch GM20B graphics program images.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledGuestGraphicsShaderPair {
    pub vertex_spirv: SpirvShaderModule,
    pub fragment_spirv: SpirvShaderModule,
    pub vertex_digest: [u8; 32],
    pub fragment_digest: [u8; 32],
    pub vertex_inputs: HashMap<u8, [bool; 4]>,
    /// Descriptor binding -> minimum byte range. Vertex banks use 0..18;
    /// fragment banks use 18..36 so equal bank indices remain stage-distinct.
    pub constant_buffers: HashMap<u32, u64>,
    pub texture_bindings: Vec<GuestTextureDescriptorBinding>,
    /// True when SPH OMAP writes guest RT1; it is only usable as the secondary
    /// source when this draw's blend factors include SRC1.
    pub has_secondary_fragment_output: bool,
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
        validate_fragment_output_targets_for_shader(
            &fs_ir.fragment_color_outputs,
            fs_ir.fragment_depth_register.is_some(),
        )?;
        let has_secondary_fragment_output =
            fs_ir.fragment_color_outputs[1].iter().any(|enabled| *enabled);

        let vertex_spirv =
            emit_gm20b_graphics_spirv(&vs_ir).map_err(Gm20bShaderCompileError::VertexSpirv)?;
        let fragment_spirv =
            emit_gm20b_graphics_spirv(&fs_ir).map_err(Gm20bShaderCompileError::FragmentSpirv)?;
        let vertex_digest = spirv_digest(&vertex_spirv);
        let fragment_digest = spirv_digest(&fragment_spirv);

        let mut constant_buffers: HashMap<u32, u64> = HashMap::new();
        constant_buffers.try_reserve(usize::from(MAXWELL_CBUF_BANKS) * 2)
            .map_err(|_| Gm20bShaderCompileError::AllocationFailure)?;
        // Each stage exposes exactly 18 constant-buffer banks. Walk numeric
        // order for deterministic descriptor keys despite hash-backed storage.
        for idx in 0..MAXWELL_CBUF_BANKS {
            if let Some(info) = vs_ir.constant_buffers.get(&idx) {
                constant_buffers.insert(u32::from(idx), info.min_bytes());
            }
        }
        let fragment_binding_base = u32::from(MAXWELL_CBUF_BANKS);
        for idx in 0..MAXWELL_CBUF_BANKS {
            if let Some(info) = fs_ir.constant_buffers.get(&idx) {
                let descriptor_binding = fragment_binding_base
                    .checked_add(u32::from(idx))
                    .ok_or(Gm20bShaderCompileError::FragmentSpirv(SpirvEmitError::TooManyIds))?;
                constant_buffers.insert(descriptor_binding, info.min_bytes());
            }
        }

        let mut texture_bindings = Vec::new();
        texture_bindings.try_reserve_exact(
            MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE * 2,
        ).map_err(|_| Gm20bShaderCompileError::AllocationFailure)?;
        collect_guest_texture_bindings(
            &vs_ir,
            ShaderStage::Vertex,
            &mut texture_bindings,
        )?;
        collect_guest_texture_bindings(
            &fs_ir,
            ShaderStage::Fragment,
            &mut texture_bindings,
        )?;
        // Fail closed when the same TIC is paired with different TSC entries
        // between stages; this bounded translator has one image-owner binding.
        for (index, binding) in texture_bindings.iter().enumerate() {
            if texture_bindings[..index].iter().any(|prior| {
                prior.texture_index == binding.texture_index
                    && prior.sampler_index != binding.sampler_index
            }) {
                return Err(Gm20bShaderCompileError::UnsupportedTextureBinding);
            }
        }

        Ok(Self {
            vertex_spirv,
            fragment_spirv,
            vertex_digest,
            fragment_digest,
            vertex_inputs: vs_ir.vertex_inputs,
            constant_buffers,
            texture_bindings,
            has_secondary_fragment_output,
        })
    }
}


fn collect_guest_texture_bindings(
    ir: &Gm20bGraphicsIr,
    stage: ShaderStage,
    output: &mut Vec<GuestTextureDescriptorBinding>,
) -> Result<(), Gm20bShaderCompileError> {
    let mut indices = BTreeMap::<u32, u32>::new();
    for op in &ir.ops {
        if let Gm20bGraphicsOp::TextureFetch2DLevelZero {
            texture_index, sampler_index, ..
        } = op {
            if let Some(previous) = indices.insert(*texture_index, *sampler_index) {
                // The current SPIR-V subset emits one image binding per TIC.
                // It does not model multiple TSCs aliasing one TIC.
                if previous != *sampler_index {
                    return Err(Gm20bShaderCompileError::UnsupportedTextureBinding);
                }
            }
        }
    }
    if indices.len() > MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE {
        return Err(Gm20bShaderCompileError::AllocationFailure);
    }
    let stage_base = match stage {
        ShaderStage::Vertex => GUEST_TEXTURE_DESCRIPTOR_BINDING_BASE,
        ShaderStage::Fragment => GUEST_TEXTURE_DESCRIPTOR_BINDING_BASE
            + MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE as u32,
        _ => return Err(Gm20bShaderCompileError::AllocationFailure),
    };
    for (slot, (texture_index, sampler_index)) in indices.into_iter().enumerate() {
        let descriptor_binding = stage_base.checked_add(slot as u32)
            .ok_or(Gm20bShaderCompileError::AllocationFailure)?;
        output.push(GuestTextureDescriptorBinding {
            stage,
            texture_index,
            sampler_index,
            descriptor_binding,
        });
    }
    Ok(())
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
    for location in 0..crate::maxwell_sph::MAXWELL_GENERIC_ATTR_COUNT {
        let loc = location as u8;
        if !shaders.vertex_inputs.contains_key(&loc) {
            continue;
        }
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
    for spec in &plan.constant_buffer_uploads {
        if spec.descriptor_binding.is_none() || spec.binding_id.is_some() {
            return Err(VulkanGraphicsPlanError::UnsupportedDescriptorBindings);
        }
        copy_checked_slice(spec, reader, staging)?;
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
    compute_pipeline_cache_key_with_blend(
        compatibility_key,
        color_format,
        vertex_shader_digest,
        fragment_shader_digest,
        GuestColorBlendAttachment::disabled(),
    )
}

/// Pipeline keys include translated blend factors, operations, enablement and
/// the component write mask so changed guest state cannot reuse a stale pipeline.
pub fn compute_pipeline_cache_key_with_blend(
    compatibility_key: u64,
    color_format: vk::Format,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    blend_state: GuestColorBlendAttachment,
) -> [u8; 32] {
    compute_pipeline_cache_key_with_blend_and_logic(
        compatibility_key,
        color_format,
        vertex_shader_digest,
        fragment_shader_digest,
        blend_state,
        GuestLogicOpState::disabled(),
    )
}

/// Extend the graphics pipeline key with B197 logic-op enable and operation
/// state. Blend constants remain dynamic and are intentionally not hashed.
pub fn compute_pipeline_cache_key_with_blend_and_logic(
    compatibility_key: u64,
    color_format: vk::Format,
    vertex_shader_digest: [u8; 32],
    fragment_shader_digest: [u8; 32],
    blend_state: GuestColorBlendAttachment,
    logic_op_state: GuestLogicOpState,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(&PIPELINE_CACHE_KEY_SCHEMA.to_le_bytes());
    hash.update(&compatibility_key.to_le_bytes());
    hash.update(&color_format.as_raw().to_le_bytes());
    hash.update(&vertex_shader_digest);
    hash.update(&fragment_shader_digest);
    for word in blend_state.cache_key_words() {
        hash.update(&word.to_le_bytes());
    }
    for word in logic_op_state.cache_key_words() {
        hash.update(&word.to_le_bytes());
    }
    hash.finalize()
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
#[cfg(any(test, feature = "bringup-diagnostics"))]
pub struct MaxwellBringupTriangleFixture {
    pub vertex_gpu_va: u64,
    pub index_gpu_va: u64,
    pub vertex_bytes: Vec<u8>,
    pub index_bytes: Vec<u8>,
    pub pushbuffer_words: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(any(test, feature = "bringup-diagnostics"))]
pub enum MaxwellBringupFixtureError {
    MetadataAllocationFailure,
}

#[cfg(any(test, feature = "bringup-diagnostics"))]
impl MaxwellBringupTriangleFixture {
    /// Convenience constructor available only to host unit tests.
    /// Production callers must use try_new() and handle allocation failure.
    #[cfg(test)]
    pub fn new() -> Self {
        Self::try_new().expect("test fixture metadata allocation")
    }

    pub fn try_new() -> Result<Self, MaxwellBringupFixtureError> {
        let vertex_gpu_va = 0x20_0000u64;
        let index_gpu_va = 0x21_0000u64;

        // 3 vertices: vec3 position (NDC) + vec4 RGBA color (stride = 28 bytes).
        let vertices: [[f32; 7]; 3] = [
            [0.0, -0.58, 0.0, 1.0, 0.25, 0.20, 1.0],
            [0.58, 0.52, 0.0, 0.20, 0.90, 0.45, 1.0],
            [-0.58, 0.52, 0.0, 0.25, 0.55, 1.0, 1.0],
        ];
        let mut vertex_bytes = Vec::new();
        vertex_bytes.try_reserve_exact(vertices.len() * 28)
            .map_err(|_| MaxwellBringupFixtureError::MetadataAllocationFailure)?;
        for v in vertices {
            for component in v {
                vertex_bytes.extend_from_slice(&component.to_le_bytes());
            }
        }
        let indices: [u16; 3] = [0, 1, 2];
        // Include 2 trailing bytes so the conservative strict end boundary
        // (end < index_limit_address) stays inside the mapped guest buffer.
        let mut index_bytes = Vec::new();
        index_bytes.try_reserve_exact(indices.len() * 2 + 2)
            .map_err(|_| MaxwellBringupFixtureError::MetadataAllocationFailure)?;
        for idx in indices {
            index_bytes.extend_from_slice(&idx.to_le_bytes());
        }
        index_bytes.extend_from_slice(&0u16.to_le_bytes());

        let mut pushbuffer_words = Vec::new();
        let push_inc = |words: &mut Vec<u32>, method: u16, values: &[u32]| {
            let additional = 1usize.checked_add(values.len())
                .ok_or(MaxwellBringupFixtureError::MetadataAllocationFailure)?;
            words.try_reserve(additional)
                .map_err(|_| MaxwellBringupFixtureError::MetadataAllocationFailure)?;
            let header = (PACKET_INCREMENTING << 29)
                | ((values.len() as u32) << 16)
                | u32::from(method >> 2);
            words.push(header);
            words.extend_from_slice(values);
            Ok::<(), MaxwellBringupFixtureError>(())
        };
        let push_imm = |words: &mut Vec<u32>, method: u16, value: u32| {
            words.try_reserve(1)
                .map_err(|_| MaxwellBringupFixtureError::MetadataAllocationFailure)?;
            let header = (PACKET_IMMEDIATE << 29) | (value << 16) | u32::from(method >> 2);
            words.push(header);
            Ok::<(), MaxwellBringupFixtureError>(())
        };

        // Bind subchannel 0 to Maxwell 3D class 0xB197.
        push_inc(&mut pushbuffer_words, 0x0000, &[0xb197] )?;

        // Vertex stream 0: base=0x1c00 (stride=0x10), limit base=0x1f00 (stride=0x08).
        let vertex_limit = vertex_gpu_va + vertex_bytes.len() as u64 - 1;
        // Format word: enabled (bit 12 = 0x1000) | stride (bits 0..12 = 28).
        push_inc(&mut pushbuffer_words, 0x1c00, &[0x1000 | 28] )?;
        push_inc(
            &mut pushbuffer_words,
            0x1c04,
            &[(vertex_gpu_va >> 32) as u32, vertex_gpu_va as u32],
        )?;
        push_inc(
            &mut pushbuffer_words,
            0x1f00,
            &[(vertex_limit >> 32) as u32, vertex_limit as u32],
        )?;
        // Non-instanced stream 0: K_VERTEX_ARRAY_PER_INSTANCE (method 0x1880) = 0.
        push_imm(&mut pushbuffer_words, 0x1880, 0 )?;

        // Attribute 0: buffer 0, offset 0, componentFormat 0x02 (R32G32B32), numericType 7 (FLOAT).
        let attr0 = (0x02u32 << 21) | (7u32 << 27);
        // Attribute 1: buffer 0, offset 12, componentFormat 0x01 (R32G32B32A32), numericType 7 (FLOAT).
        let attr1 = (12u32 << 7) | (0x01u32 << 21) | (7u32 << 27);
        // K_VERTEX_ATTRIBUTES starts at method 0x1160.
        push_inc(&mut pushbuffer_words, 0x1160, &[attr0, attr1] )?;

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
        )?;
        // VertexBegin = TriangleList (4), DrawElementsFirst = 0, DrawElementsCount = 3.
        push_imm(&mut pushbuffer_words, 0x1618, 4 )?;
        push_imm(&mut pushbuffer_words, 0x17dc, 0 )?;
        push_imm(&mut pushbuffer_words, 0x17e0, 3 )?;

        Ok(Self {
            vertex_gpu_va,
            index_gpu_va,
            vertex_bytes,
            index_bytes,
            pushbuffer_words,
        })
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
        let staging_len = usize::try_from(plan.total_staging_bytes)
            .map_err(|_| "draw staging length exceeds host address space".to_owned())?;
        let mut staging_bytes = Vec::new();
        staging_bytes.try_reserve_exact(staging_len)
            .map_err(|_| "draw staging allocation failed".to_owned())?;
        staging_bytes.resize(staging_len, 0);
        stage_draw_buffers(&plan, &reader, &mut staging_bytes)
            .map_err(|e| format!("stage buffers: {e:?}"))?;
        let mut draws = Vec::new();
        draws.try_reserve_exact(1)
            .map_err(|_| "draw descriptor allocation failed".to_owned())?;
        draws.push(StagedGraphicsDraw {
            plan,
            upload_offset: 0,
            render_state_snapshot: events[0].render_state,
            guest_shaders: None,
        });
        Ok(StagedGraphicsDrawBatch { draws, staging_bytes })
    }
}

// This allocating diagnostic fixture intentionally has no infallible Default
// implementation. Call try_new() and handle allocation failure explicitly.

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
    AllocationFailure,
    Plan(VulkanGraphicsPlanError),
    InvalidViewportExtent,
    ArithmeticOverflow,
    MissingGuestShaderForDraw,
    MissingNativeResourceBinding,
    MissingNativeTextureBinding,
    InvalidNativeTextureBinding,
    InvalidSampledImageDescriptor,
    InvalidGuestRenderTarget,
    GuestRenderTargetNotBound,
    InvalidGuestBlendState,
    GuestBlendStateNotSupported(u8),
    GuestBlendState(MaxwellBlendStateError),
    DualSourceBlendUnsupported,
    MissingDualSourceFragmentOutput,
    UnexpectedSecondaryFragmentOutput,
    DualSourceOutputRemap(DualSourceOutputRemapError),
    GuestLogicOpState(MaxwellLogicOpStateError),
    GuestLogicOpUnsupported,
    GuestLogicOpBlendConflict,
    GuestLogicOpFormatUnsupported(vk::Format),
    InvalidNativeResourceBinding,
    DescriptorSetCacheFull,
    InvalidUniformBufferDescriptor,
    InvalidPipelineCreationResult,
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

struct OwnedGraphicsPipeline {
    device: Arc<Device>,
    layout: vk::PipelineLayout,
    descriptor_set_layout: vk::DescriptorSetLayout,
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
            if self.descriptor_set_layout != vk::DescriptorSetLayout::null() {
                self.device.destroy_descriptor_set_layout(self.descriptor_set_layout, None);
            }
        }
    }
}

fn build_guest_uniform_descriptor_layout_bindings(
    constant_buffers: &HashMap<u32, u64>,
    limits: &GraphicsDeviceLimits,
) -> Result<Vec<vk::DescriptorSetLayoutBinding<'static>>, VulkanGraphicsExecutorError> {
    if constant_buffers.len() > MAX_GUEST_UBO_BINDINGS_PER_PIPELINE
        || constant_buffers.len() > limits.max_descriptor_set_uniform_buffers as usize
    {
        return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
    }
    let vertex_bank_count = u32::from(crate::maxwell_gm20b_graphics::MAXWELL_CBUF_BANKS);
    let maximum_binding = vertex_bank_count.checked_mul(2)
        .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
    if constant_buffers.keys().any(|binding| *binding >= maximum_binding) {
        return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
    }
    let mut stage_counts = [0u32; 2];
    let mut layout_bindings = Vec::new();
    layout_bindings.try_reserve_exact(constant_buffers.len())
        .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;

    for binding in 0..maximum_binding {
        let Some(&range) = constant_buffers.get(&binding) else {
            continue;
        };
        let (stage_index, stage_flags) = if binding < vertex_bank_count {
            (0usize, vk::ShaderStageFlags::VERTEX)
        } else if binding < maximum_binding {
            (1usize, vk::ShaderStageFlags::FRAGMENT)
        } else {
            return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
        };
        stage_counts[stage_index] = stage_counts[stage_index].checked_add(1)
            .ok_or(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor)?;
        if stage_counts[stage_index] > limits.max_per_stage_descriptor_uniform_buffers
            || range == 0
            || range > u64::from(limits.max_uniform_buffer_range)
        {
            return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
        }
        layout_bindings.push(
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(1)
                .stage_flags(stage_flags),
        );
    }
    Ok(layout_bindings)
}


fn build_guest_descriptor_layout_bindings(
    pair: &CompiledGuestGraphicsShaderPair,
    limits: &GraphicsDeviceLimits,
) -> Result<Vec<vk::DescriptorSetLayoutBinding<'static>>, VulkanGraphicsExecutorError> {
    let mut bindings = if pair.constant_buffers.is_empty() {
        Vec::new()
    } else {
        build_guest_uniform_descriptor_layout_bindings(&pair.constant_buffers, limits)?
    };
    if pair.texture_bindings.len() > MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE * 2
        || pair.texture_bindings.len() > limits.max_descriptor_set_sampled_images as usize
    {
        return Err(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor);
    }
    bindings.try_reserve(pair.texture_bindings.len())
        .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
    let mut stage_counts = [0u32; 2];
    let mut last_binding = None;
    for texture in &pair.texture_bindings {
        let stage_index = match texture.stage {
            ShaderStage::Vertex => 0usize,
            ShaderStage::Fragment => 1usize,
            _ => return Err(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor),
        };
        let stage_flags = if stage_index == 0 {
            vk::ShaderStageFlags::VERTEX
        } else {
            vk::ShaderStageFlags::FRAGMENT
        };
        if texture.descriptor_binding < GUEST_TEXTURE_DESCRIPTOR_BINDING_BASE
            || texture.descriptor_binding >= GUEST_TEXTURE_DESCRIPTOR_BINDING_BASE
                + (MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE * 2) as u32
            || last_binding.is_some_and(|last| last >= texture.descriptor_binding)
        {
            return Err(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor);
        }
        last_binding = Some(texture.descriptor_binding);
        stage_counts[stage_index] = stage_counts[stage_index]
            .checked_add(1)
            .ok_or(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor)?;
        if stage_counts[stage_index] > limits.max_per_stage_descriptor_sampled_images {
            return Err(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor);
        }
        bindings.push(
            vk::DescriptorSetLayoutBinding::default()
                .binding(texture.descriptor_binding)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(1)
                .stage_flags(stage_flags),
        );
    }
    Ok(bindings)
}

fn create_guest_descriptor_pool(
    device: &Arc<Device>,
) -> Result<vk::DescriptorPool, VulkanGraphicsExecutorError> {
    let descriptor_count = MAX_GUEST_DESCRIPTOR_SETS_PER_FRAME
        .checked_mul(MAX_GUEST_UBO_BINDINGS_PER_PIPELINE)
        .and_then(|count| u32::try_from(count).ok())
        .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
    let sampled_image_count = u32::try_from(
        MAX_GUEST_DESCRIPTOR_SETS_PER_FRAME
            .checked_mul(MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE * 2)
            .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?,
    ).map_err(|_| VulkanGraphicsExecutorError::ArithmeticOverflow)?;
    let sizes = [
        vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::UNIFORM_BUFFER)
            .descriptor_count(descriptor_count),
        vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(sampled_image_count),
    ];
    let info = vk::DescriptorPoolCreateInfo::default()
        .max_sets(
            u32::try_from(MAX_GUEST_DESCRIPTOR_SETS_PER_FRAME)
                .map_err(|_| VulkanGraphicsExecutorError::ArithmeticOverflow)?,
        )
        .pool_sizes(&sizes);
    Ok(unsafe { device.create_descriptor_pool(&info, None)? })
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
            .usage(vk::BufferUsageFlags::VERTEX_BUFFER | vk::BufferUsageFlags::INDEX_BUFFER)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { device.create_buffer(&buffer_info, None)? };
        let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
        let Some((memory_type_index, coherent)) =
            Self::find_memory_type(memory_properties, requirements.memory_type_bits)
        else {
            unsafe { device.destroy_buffer(buffer, None); }
            return Err(VulkanGraphicsExecutorError::NoHostVisibleMemoryType);
        };
        let alloc_size = match checked_staging_allocation_size(
            requirements.size, capacity, atom,
        ) {
            Ok(size) => size,
            Err(error) => {
                unsafe { device.destroy_buffer(buffer, None); }
                return Err(error);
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
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    non_coherent_atom_size: u64,
    graphics_limits: GraphicsDeviceLimits,
    descriptor_pool: vk::DescriptorPool,
    descriptor_sets_allocated_this_frame: usize,
    #[cfg(any(test, feature = "bringup-diagnostics"))]
    vertex_module: vk::ShaderModule,
    #[cfg(any(test, feature = "bringup-diagnostics"))]
    fragment_module: vk::ShaderModule,
    #[cfg(any(test, feature = "bringup-diagnostics"))]
    vertex_digest: [u8; 32],
    #[cfg(any(test, feature = "bringup-diagnostics"))]
    fragment_digest: [u8; 32],
    guest_shader_modules: HashMap<[u8; 32], OwnedCachedShaderModule>,
    cached_guest_shader_words: usize,
    pipelines: HashMap<[u8; 32], OwnedGraphicsPipeline>,
    upload_buffer: StagingUploadBuffer,
}

impl VulkanGraphicsDrawExecutor {
    pub fn create(
        device: Arc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        initial_upload_capacity: u64,
        graphics_limits: GraphicsDeviceLimits,
    ) -> Result<Self, VulkanGraphicsExecutorError> {
        #[cfg(any(test, feature = "bringup-diagnostics"))]
        let (vertex_module, fragment_module, vertex_digest, fragment_digest) = {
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
            (vertex_module, fragment_module, vertex_digest, fragment_digest)
        };
        let upload_buffer = match StagingUploadBuffer::create(
            Arc::clone(&device),
            &memory_properties,
            non_coherent_atom_size,
            initial_upload_capacity,
        ) {
            Ok(buffer) => buffer,
            Err(error) => {
                #[cfg(any(test, feature = "bringup-diagnostics"))]
                unsafe {
                    device.destroy_shader_module(fragment_module, None);
                    device.destroy_shader_module(vertex_module, None);
                }
                return Err(error);
            }
        };

        let descriptor_pool = match create_guest_descriptor_pool(&device) {
            Ok(pool) => pool,
            Err(error) => {
                drop(upload_buffer);
                #[cfg(any(test, feature = "bringup-diagnostics"))]
                unsafe {
                    device.destroy_shader_module(fragment_module, None);
                    device.destroy_shader_module(vertex_module, None);
                }
                return Err(error);
            }
        };

        Ok(Self {
            device,
            memory_properties,
            non_coherent_atom_size: non_coherent_atom_size.max(1),
            graphics_limits,
            descriptor_pool,
            descriptor_sets_allocated_this_frame: 0,
            #[cfg(any(test, feature = "bringup-diagnostics"))]
            vertex_module,
            #[cfg(any(test, feature = "bringup-diagnostics"))]
            fragment_module,
            #[cfg(any(test, feature = "bringup-diagnostics"))]
            vertex_digest,
            #[cfg(any(test, feature = "bringup-diagnostics"))]
            fragment_digest,
            guest_shader_modules: HashMap::new(),
            cached_guest_shader_words: 0,
            pipelines: HashMap::new(),
            upload_buffer,
        })
    }

    pub fn cached_pipeline_count(&self) -> usize {
        self.pipelines.len()
    }

    pub fn cached_guest_shader_module_count(&self) -> usize {
        self.guest_shader_modules.len()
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
        self.guest_shader_modules.clear();
        self.cached_guest_shader_words = 0;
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
        let next_word_count = self.cached_guest_shader_words
            .checked_add(spirv.words().len())
            .filter(|count| *count <= MAX_CACHED_GUEST_SHADER_WORDS)
            .ok_or(VulkanGraphicsExecutorError::ShaderModuleCacheFull)?;

        // Reserve every fallible host allocation before creating the Vulkan
        // object. No OOM path may leave a driver shader module unpublished.
        self.guest_shader_modules.try_reserve(1)
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
        let mut words = Vec::new();
        words.try_reserve_exact(spirv.words().len())
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
        words.extend_from_slice(spirv.words());

        let info = vk::ShaderModuleCreateInfo::default().code(spirv.words());
        let module = unsafe { self.device.create_shader_module(&info, None)? };
        self.guest_shader_modules.insert(
            digest,
            OwnedCachedShaderModule {
                device: Arc::clone(&self.device),
                words,
                module,
            },
        );
        self.cached_guest_shader_words = next_word_count;
        Ok((module, digest))
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_pipeline(
        &mut self,
        plan: &VulkanDrawCommandPlan,
        guest_pair: Option<&CompiledGuestGraphicsShaderPair>,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        blend_state: GuestColorBlendAttachment,
        logic_op_state: GuestLogicOpState,
        vertex_module: vk::ShaderModule,
        vertex_digest: [u8; 32],
        fragment_module: vk::ShaderModule,
        fragment_digest: [u8; 32],
    ) -> Result<(vk::PipelineLayout, vk::Pipeline, vk::DescriptorSetLayout), VulkanGraphicsExecutorError> {
        let key = compute_pipeline_cache_key_with_blend_and_logic(
            plan.compatibility_key,
            color_format,
            vertex_digest,
            fragment_digest,
            blend_state,
            logic_op_state,
        );
        if let Some(existing) = self.pipelines.get(&key) {
            return Ok((existing.layout, existing.pipeline, existing.descriptor_set_layout));
        }
        if self.pipelines.len() >= MAX_CACHED_GRAPHICS_PIPELINES {
            return Err(VulkanGraphicsExecutorError::PipelineCacheFull);
        }
        // Reserve cache metadata before allocating any Vulkan pipeline objects.
        self.pipelines.try_reserve(1)
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;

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
        let color_blend_attachment = [blend_state.to_vulkan()];
        let color_blending = vk::PipelineColorBlendStateCreateInfo::default()
            .logic_op_enable(logic_op_state.enabled)
            .logic_op(logic_op_state.operation)
            .attachments(&color_blend_attachment);
        let dynamic_states = [
            vk::DynamicState::VIEWPORT,
            vk::DynamicState::SCISSOR,
            vk::DynamicState::BLEND_CONSTANTS,
        ];
        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

        let descriptor_set_layout = if let Some(pair) = guest_pair.filter(|pair|
            !pair.constant_buffers.is_empty() || !pair.texture_bindings.is_empty()
        ) {
            let layout_bindings =
                build_guest_descriptor_layout_bindings(pair, &self.graphics_limits)?;
            let info = vk::DescriptorSetLayoutCreateInfo::default()
                .bindings(&layout_bindings);
            unsafe { self.device.create_descriptor_set_layout(&info, None)? }
        } else {
            vk::DescriptorSetLayout::null()
        };

        let set_layouts = [descriptor_set_layout];
        let layout_info = if descriptor_set_layout == vk::DescriptorSetLayout::null() {
            vk::PipelineLayoutCreateInfo::default()
        } else {
            vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts)
        };
        let layout = match unsafe { self.device.create_pipeline_layout(&layout_info, None) } {
            Ok(layout) => layout,
            Err(error) => {
                if descriptor_set_layout != vk::DescriptorSetLayout::null() {
                    unsafe { self.device.destroy_descriptor_set_layout(descriptor_set_layout, None); }
                }
                return Err(error.into());
            }
        };
        let pipeline_info = [vk::GraphicsPipelineCreateInfo::default()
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
            .subpass(0)];
        let mut created_pipelines = match unsafe {
            self.device
                .create_graphics_pipelines(vk::PipelineCache::null(), &pipeline_info, None)
        } {
            Ok(created) => created,
            Err((created, error)) => {
                // Vulkan may return handles for pipelines created before a
                // later pipeline in the batch failed. Destroy every partial
                // result before releasing the layout.
                for pipeline in created {
                    if pipeline != vk::Pipeline::null() {
                        unsafe { self.device.destroy_pipeline(pipeline, None); }
                    }
                }
                unsafe {
                    self.device.destroy_pipeline_layout(layout, None);
                    if descriptor_set_layout != vk::DescriptorSetLayout::null() {
                        self.device.destroy_descriptor_set_layout(descriptor_set_layout, None);
                    }
                }
                return Err(error.into());
            }
        };
        let Some(pipeline) = created_pipelines.pop() else {
            unsafe {
                self.device.destroy_pipeline_layout(layout, None);
                if descriptor_set_layout != vk::DescriptorSetLayout::null() {
                    self.device.destroy_descriptor_set_layout(descriptor_set_layout, None);
                }
            }
            return Err(VulkanGraphicsExecutorError::InvalidPipelineCreationResult);
        };
        // One create-info is supplied above. Treat unexpected extra handles as
        // driver output that must not leak, while retaining the matching first.
        for extra in created_pipelines {
            if extra != vk::Pipeline::null() {
                unsafe { self.device.destroy_pipeline(extra, None); }
            }
        }
        self.pipelines.insert(
            key,
            OwnedGraphicsPipeline {
                device: Arc::clone(&self.device),
                layout,
                descriptor_set_layout,
                pipeline,
            },
        );
        Ok((layout, pipeline, descriptor_set_layout))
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

    fn build_guest_uniform_buffer_descriptor_bindings(
        pair: &CompiledGuestGraphicsShaderPair,
        plan: &VulkanDrawCommandPlan,
        native_buffers: &[NativeGpuBufferBinding],
        limits: &GraphicsDeviceLimits,
    ) -> Result<Vec<GuestUniformBufferDescriptorBinding>, VulkanGraphicsExecutorError> {
        let binding_count = pair.constant_buffers.len();
        if binding_count == 0 {
            if !plan.constant_buffer_uploads.is_empty() {
                return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
            }
            return Ok(Vec::new());
        }
        if binding_count != plan.constant_buffer_uploads.len()
            || binding_count > MAX_GUEST_UBO_BINDINGS_PER_PIPELINE
            || binding_count > limits.max_descriptor_set_uniform_buffers as usize
        {
            return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
        }

        let mut descriptors = Vec::new();
        descriptors.try_reserve_exact(binding_count)
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
        let alignment = limits.min_uniform_buffer_offset_alignment.max(1);

        let vertex_bank_count = u32::from(MAXWELL_CBUF_BANKS);
        let maximum_binding = vertex_bank_count.checked_mul(2)
            .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        for descriptor_binding in 0..maximum_binding {
            let Some(&minimum_bytes) = pair.constant_buffers.get(&descriptor_binding) else {
                continue;
            };
            let mut matching = plan.constant_buffer_uploads.iter().filter(|spec| {
                spec.descriptor_binding == Some(descriptor_binding)
                    && spec.binding_id.is_none()
            });
            let spec = matching.next()
                .ok_or(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor)?;
            if matching.next().is_some()
                || minimum_bytes == 0
                || spec.byte_len < minimum_bytes
                || minimum_bytes > u64::from(limits.max_uniform_buffer_range)
            {
                return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
            }

            let native = Self::native_binding_for_upload(spec, native_buffers)?;
            let end = native.buffer_offset.checked_add(minimum_bytes)
                .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
            if native.buffer_offset % alignment != 0
                || end > native.backing_byte_len
                || minimum_bytes > native.byte_len
            {
                return Err(VulkanGraphicsExecutorError::InvalidNativeResourceBinding);
            }
            descriptors.push(GuestUniformBufferDescriptorBinding {
                binding: descriptor_binding,
                buffer_info: vk::DescriptorBufferInfo::default()
                    .buffer(native.buffer)
                    .offset(native.buffer_offset)
                    .range(minimum_bytes),
            });
        }

        if descriptors.len() != binding_count {
            return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
        }
        Ok(descriptors)
    }


    fn build_guest_sampled_image_descriptor_bindings<'a>(
        pair: &CompiledGuestGraphicsShaderPair,
        native_textures: Option<&'a [NativeGuestTextureBinding<'a>]>,
        limits: &GraphicsDeviceLimits,
    ) -> Result<Vec<GuestSampledImageDescriptorBinding<'a>>, VulkanGraphicsExecutorError> {
        if pair.texture_bindings.is_empty() {
            if native_textures.is_some_and(|bindings| !bindings.is_empty()) {
                return Err(VulkanGraphicsExecutorError::InvalidNativeTextureBinding);
            }
            return Ok(Vec::new());
        }
        let native_textures = native_textures
            .ok_or(VulkanGraphicsExecutorError::MissingNativeTextureBinding)?;
        if pair.texture_bindings.len() > MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE * 2
            || pair.texture_bindings.len() > limits.max_descriptor_set_sampled_images as usize
        {
            return Err(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor);
        }

        let mut unique_tic_count = 0usize;
        for (index, descriptor) in pair.texture_bindings.iter().enumerate() {
            if !pair.texture_bindings[..index].iter()
                .any(|previous| previous.texture_index == descriptor.texture_index)
            {
                unique_tic_count = unique_tic_count.checked_add(1)
                    .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
            }
        }
        if unique_tic_count != native_textures.len() {
            return Err(VulkanGraphicsExecutorError::InvalidNativeTextureBinding);
        }
        for (index, texture) in native_textures.iter().enumerate() {
            if native_textures[..index].iter()
                .any(|previous| previous.texture_index == texture.texture_index)
                || !pair.texture_bindings.iter()
                    .any(|descriptor| descriptor.texture_index == texture.texture_index)
                || !texture.owner.is_ready_for_sampling()
                || texture.owner.image_view() == vk::ImageView::null()
                || texture.owner.image_layout() != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                || texture.owner.guest_resource_identity() != Some(texture.guest_identity)
                || texture.owner.guest_content_revision() != Some(texture.content_revision)
            {
                return Err(VulkanGraphicsExecutorError::InvalidNativeTextureBinding);
            }
        }

        let mut descriptors = Vec::new();
        descriptors.try_reserve_exact(pair.texture_bindings.len())
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
        let mut stage_counts = [0u32; 2];
        let mut previous_binding = None;
        for descriptor in &pair.texture_bindings {
            let stage_index = match descriptor.stage {
                ShaderStage::Vertex => 0usize,
                ShaderStage::Fragment => 1usize,
                _ => return Err(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor),
            };
            stage_counts[stage_index] = stage_counts[stage_index].checked_add(1)
                .ok_or(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor)?;
            let stage_limit = limits.max_per_stage_descriptor_sampled_images
                .min(MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE as u32);
            if stage_counts[stage_index] > stage_limit
                || descriptor.descriptor_binding < GUEST_TEXTURE_DESCRIPTOR_BINDING_BASE
                || descriptor.descriptor_binding >= GUEST_TEXTURE_DESCRIPTOR_BINDING_BASE
                    + (MAX_GUEST_TEXTURE_BINDINGS_PER_STAGE * 2) as u32
                || previous_binding.is_some_and(|previous| previous >= descriptor.descriptor_binding)
            {
                return Err(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor);
            }
            previous_binding = Some(descriptor.descriptor_binding);
            let native = native_textures.iter()
                .find(|binding| binding.texture_index == descriptor.texture_index)
                .ok_or(VulkanGraphicsExecutorError::MissingNativeTextureBinding)?;
            descriptors.push(GuestSampledImageDescriptorBinding {
                binding: descriptor.descriptor_binding,
                image_info: vk::DescriptorImageInfo::default()
                    .sampler(vk::Sampler::null())
                    .image_view(native.owner.image_view())
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
                owner: native.owner,
            });
        }
        Ok(descriptors)
    }

    fn validate_native_batch(
        batch: &StagedGraphicsDrawBatch,
        bindings: &[NativeGpuBufferBinding],
    ) -> Result<(), VulkanGraphicsExecutorError> {
        for draw in &batch.draws {
            for spec in &draw.plan.vertex_uploads {
                let _ = Self::native_binding_for_upload(spec, bindings)?;
            }
            if let Some(spec) = &draw.plan.index_upload {
                let _ = Self::native_binding_for_upload(spec, bindings)?;
            }
            for spec in &draw.plan.constant_buffer_uploads {
                if spec.descriptor_binding.is_none() || spec.binding_id.is_some() {
                    return Err(VulkanGraphicsExecutorError::InvalidNativeResourceBinding);
                }
                let _ = Self::native_binding_for_upload(spec, bindings)?;
            }
        }
        Ok(())
    }

    fn bind_guest_resources<'a>(
        &mut self,
        command_buffer: vk::CommandBuffer,
        pipeline_layout: vk::PipelineLayout,
        descriptor_set_layout: vk::DescriptorSetLayout,
        pair: &CompiledGuestGraphicsShaderPair,
        plan: &VulkanDrawCommandPlan,
        native_buffers: Option<&[NativeGpuBufferBinding]>,
        native_textures: Option<&'a [NativeGuestTextureBinding<'a>]>,
        retained_owners: &mut Vec<&'a dyn GuestTextureImageOwner>,
    ) -> Result<(), VulkanGraphicsExecutorError> {
        let uniform_descriptors = if pair.constant_buffers.is_empty() {
            if !plan.constant_buffer_uploads.is_empty() {
                return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
            }
            Vec::new()
        } else {
            let native_buffers = native_buffers
                .ok_or(VulkanGraphicsExecutorError::MissingNativeResourceBinding)?;
            Self::build_guest_uniform_buffer_descriptor_bindings(
                pair, plan, native_buffers, &self.graphics_limits,
            )?
        };
        let sampled_descriptors = Self::build_guest_sampled_image_descriptor_bindings(
            pair, native_textures, &self.graphics_limits,
        )?;
        let write_count = uniform_descriptors.len()
            .checked_add(sampled_descriptors.len())
            .ok_or(VulkanGraphicsExecutorError::ArithmeticOverflow)?;
        if write_count == 0 { return Ok(()); }
        if descriptor_set_layout == vk::DescriptorSetLayout::null() {
            return Err(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor);
        }
        if self.descriptor_sets_allocated_this_frame >= MAX_GUEST_DESCRIPTOR_SETS_PER_FRAME {
            return Err(VulkanGraphicsExecutorError::DescriptorSetCacheFull);
        }

        let mut writes = Vec::new();
        writes.try_reserve_exact(write_count)
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
        retained_owners.try_reserve(sampled_descriptors.len())
            .map_err(|_| VulkanGraphicsExecutorError::AllocationFailure)?;
        for descriptor in &sampled_descriptors {
            if !retained_owners.iter().any(|owner| core::ptr::eq(*owner, descriptor.owner)) {
                retained_owners.push(descriptor.owner);
            }
        }

        let layouts = [descriptor_set_layout];
        let allocate_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.descriptor_pool)
            .set_layouts(&layouts);
        let sets = match unsafe { self.device.allocate_descriptor_sets(&allocate_info) } {
            Ok(sets) if sets.len() == 1 => sets,
            Ok(_) => return Err(VulkanGraphicsExecutorError::InvalidSampledImageDescriptor),
            Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) => {
                return Err(VulkanGraphicsExecutorError::DescriptorSetCacheFull);
            }
            Err(error) => return Err(error.into()),
        };
        let descriptor_set = sets[0];
        self.descriptor_sets_allocated_this_frame += 1;

        for descriptor in &uniform_descriptors {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(descriptor_set)
                    .dst_binding(descriptor.binding)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .buffer_info(core::slice::from_ref(&descriptor.buffer_info)),
            );
        }
        for descriptor in &sampled_descriptors {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(descriptor_set)
                    .dst_binding(descriptor.binding)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(core::slice::from_ref(&descriptor.image_info)),
            );
        }
        unsafe {
            self.device.update_descriptor_sets(&writes, &[]);
            self.device.cmd_bind_descriptor_sets(
                command_buffer, vk::PipelineBindPoint::GRAPHICS,
                pipeline_layout, 0, &[descriptor_set], &[],
            );
        }
        Ok(())
    }

    fn record_draws_inner<'a>(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        default_guest_shaders: Option<&CompiledGuestGraphicsShaderPair>,
        native_buffers: Option<&[NativeGpuBufferBinding]>,
        native_textures: Option<&'a [NativeGuestTextureBinding<'a>]>,
        native_textures_per_draw: Option<&'a [Vec<NativeGuestTextureBinding<'a>>]>,
        guest_render_target: Option<MaxwellColorTargetDescriptor>,
    ) -> Result<Vec<&'a dyn GuestTextureImageOwner>, VulkanGraphicsExecutorError> {
        // In normal builds, reject shaderless batches before uploading buffers or
        // recording viewport/scissor state. The bootstrap path exists only for
        // unit tests and explicit bring-up diagnostics.
        #[cfg(not(any(test, feature = "bringup-diagnostics")))]
        if default_guest_shaders.is_none()
            && batch.draws.iter().any(|draw| draw.guest_shaders.is_none())
        {
            return Err(VulkanGraphicsExecutorError::MissingGuestShaderForDraw);
        }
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
        if native_textures_per_draw.is_some_and(|groups| groups.len() != batch.draws.len()) {
            return Err(VulkanGraphicsExecutorError::InvalidNativeTextureBinding);
        }
        // Production guest draws must use the exact native buffers resolved
        // from the guest allocation manager. The shared staging buffer remains
        // reserved for explicit bring-up fixtures only.
        match native_buffers {
            Some(bindings) => Self::validate_native_batch(batch, bindings)?,
            None => {
                let required = batch.staging_bytes.len() as u64;
                self.ensure_upload_capacity(required)?;
                self.upload_buffer.upload(&batch.staging_bytes)?;
            }
        }

        // The caller waits for the previous frame fence before invoking this
        // recorder, so resetting this pool cannot invalidate in-flight sets.
        unsafe {
            self.device.reset_descriptor_pool(
                self.descriptor_pool,
                vk::DescriptorPoolResetFlags::empty(),
            )?;
        }
        self.descriptor_sets_allocated_this_frame = 0;

        let mut retained_texture_owners: Vec<&'a dyn GuestTextureImageOwner> = Vec::new();
        let (viewport, scissor) = select_16_9_viewport(extent)
            .ok_or(VulkanGraphicsExecutorError::InvalidViewportExtent)?;
        let viewport = [viewport];
        let scissor = [scissor];
        unsafe {
            self.device.cmd_set_viewport(command_buffer, 0, &viewport);
            self.device.cmd_set_scissor(command_buffer, 0, &scissor);
        }

        let staging_handle = self.upload_buffer.buffer;
        for (draw_index, draw) in batch.draws.iter().enumerate() {
            let guest_pair = draw.guest_shaders.as_deref().or(default_guest_shaders);
            if let Some(expected_target) = guest_render_target {
                let targets = decode_enabled_color_targets(&draw.render_state_snapshot)
                    .map_err(|_| VulkanGraphicsExecutorError::InvalidGuestRenderTarget)?;
                if targets[0] != Some(expected_target)
                    || targets.iter().skip(1).any(Option::is_some)
                {
                    return Err(VulkanGraphicsExecutorError::GuestRenderTargetNotBound);
                }
            } else {
                validate_guest_render_target_binding(&draw.render_state_snapshot)?;
            }
            let blend_state = decode_guest_blend_state(&draw.render_state_snapshot)?;
            let logic_op_state = validate_guest_logic_op_state(
                &draw.render_state_snapshot,
                blend_state,
                &self.graphics_limits,
                color_format,
            )?;
            let draw_native_textures = if let Some(groups) = native_textures_per_draw {
                Some(groups[draw_index].as_slice())
            } else {
                native_textures
            };
            let (vertex_module, vertex_digest, fragment_module, fragment_digest) =
                if let Some(pair) = guest_pair {
                    validate_draw_inputs_for_guest_shaders(&draw.plan, pair)?;
                    validate_dual_source_blend_request(
                        blend_state,
                        &self.graphics_limits,
                        pair.has_secondary_fragment_output,
                    )?;
                    let (vertex_module, vertex_digest) = self.get_or_create_guest_shader_module(
                        &pair.vertex_spirv,
                        pair.vertex_digest,
                    )?;
                    let (fragment_module, fragment_digest) = if blend_state.uses_dual_source() {
                        let remapped = remap_dual_source_fragment_output(&pair.fragment_spirv)
                            .map_err(VulkanGraphicsExecutorError::DualSourceOutputRemap)?;
                        let remapped_digest = spirv_digest(&remapped);
                        self.get_or_create_guest_shader_module(&remapped, remapped_digest)?
                    } else {
                        self.get_or_create_guest_shader_module(
                            &pair.fragment_spirv,
                            pair.fragment_digest,
                        )?
                    };
                    (vertex_module, vertex_digest, fragment_module, fragment_digest)
                } else {
                    validate_dual_source_blend_request(
                        blend_state,
                        &self.graphics_limits,
                        false,
                    )?;
                    #[cfg(any(test, feature = "bringup-diagnostics"))]
                    {
                        validate_bootstrap_passthrough_inputs(&draw.plan)?;
                        (
                            self.vertex_module,
                            self.vertex_digest,
                            self.fragment_module,
                            self.fragment_digest,
                        )
                    }
                    #[cfg(not(any(test, feature = "bringup-diagnostics")))]
                    {
                        return Err(VulkanGraphicsExecutorError::MissingGuestShaderForDraw);
                    }
                };
            let (pipeline_layout, pipeline, descriptor_set_layout) = self.ensure_pipeline(
                &draw.plan,
                guest_pair,
                color_format,
                render_pass,
                blend_state,
                logic_op_state,
                vertex_module,
                vertex_digest,
                fragment_module,
                fragment_digest,
            )?;
            let blend_constants = blend_state.blend_constants();
            unsafe {
                self.device.cmd_bind_pipeline(
                    command_buffer,
                    vk::PipelineBindPoint::GRAPHICS,
                    pipeline,
                );
                self.device.cmd_set_blend_constants(command_buffer, &blend_constants);
            }
            if let Some(pair) = guest_pair {
                self.bind_guest_resources(
                    command_buffer,
                    pipeline_layout,
                    descriptor_set_layout,
                    pair,
                    &draw.plan,
                    native_buffers,
                    draw_native_textures,
                    &mut retained_texture_owners,
                )?;
            } else if !draw.plan.constant_buffer_uploads.is_empty() {
                return Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor);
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
        Ok(retained_texture_owners)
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
            color_format,
            render_pass,
            extent,
            batch,
            None,
            None,
            None,
            None,
            None,
        ).map(|_| ())
    }

    /// Uploads staged vertex/index bytes and records all draws using translated
    /// Switch GM20B guest shaders cached on this device.
    ///
    /// Fails closed on incompatible vertex formats, missing guest native
    /// constant-buffer resources, device descriptor-limit violations, or cache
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
            color_format,
            render_pass,
            extent,
            batch,
            Some(guest_shaders),
            None,
            None,
            None,
            None,
        ).map(|_| ())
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
            color_format,
            render_pass,
            extent,
            batch,
            None,
            Some(native_buffers),
            None,
            None,
            None,
        ).map(|_| ())
    }

    /// Records a production guest draw with native vertex/index/UBO buffers
    /// and the exact TIC image resources reflected by its compiled shaders.
    /// Keep the returned lease token alive until the submission fence signals;
    /// it borrows every image owner used by the command buffer.
    pub fn record_draws_with_native_resources<'a>(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        native_buffers: &[NativeGpuBufferBinding],
        native_textures: &'a [NativeGuestTextureBinding<'a>],
    ) -> Result<RecordedGuestTextureLeases<'a>, VulkanGraphicsExecutorError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        let owners = self.record_draws_inner(
            command_buffer,
            color_format,
            render_pass,
            extent,
            batch,
            None,
            Some(native_buffers),
            Some(native_textures),
            None,
            None,
        )?;
        Ok(RecordedGuestTextureLeases { owners })
    }

    /// Records production guest draws into one validated B197 guest PITCH
    /// color target. Every draw in the batch must reference the exact same
    /// target descriptor; the caller owns attachment begin/end and writeback
    /// and must keep the target alive through the submission fence.
    pub fn record_draws_with_native_texture_groups_to_guest_target<'a>(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        native_buffers: &[NativeGpuBufferBinding],
        native_textures_per_draw: &'a [Vec<NativeGuestTextureBinding<'a>>],
        target: MaxwellColorTargetDescriptor,
    ) -> Result<RecordedGuestTextureLeases<'a>, VulkanGraphicsExecutorError> {
        let logical_width = target.logical_width_pixels()
            .map_err(|_| VulkanGraphicsExecutorError::InvalidGuestRenderTarget)?;
        if extent.width == 0 || extent.height == 0
            || extent.width != logical_width
            || extent.height != target.height
            || color_format != target.format.vk_format
        {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        if native_textures_per_draw.len() != batch.draws.len() {
            return Err(VulkanGraphicsExecutorError::InvalidNativeTextureBinding);
        }
        let owners = self.record_draws_inner(
            command_buffer,
            color_format,
            render_pass,
            extent,
            batch,
            None,
            Some(native_buffers),
            None,
            Some(native_textures_per_draw),
            Some(target),
        )?;
        Ok(RecordedGuestTextureLeases { owners })
    }

    /// Records a production guest draw with a separate texture-owner set for
    /// each staged draw. Draw-local texture state is captured from that draw's
    /// B197 snapshot; this prevents one draw's TIC bindings leaking into another.
    pub fn record_draws_with_native_texture_groups<'a>(
        &mut self,
        command_buffer: vk::CommandBuffer,
        color_format: vk::Format,
        render_pass: vk::RenderPass,
        extent: vk::Extent2D,
        batch: &StagedGraphicsDrawBatch,
        native_buffers: &[NativeGpuBufferBinding],
        native_textures_per_draw: &'a [Vec<NativeGuestTextureBinding<'a>>],
    ) -> Result<RecordedGuestTextureLeases<'a>, VulkanGraphicsExecutorError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(VulkanGraphicsExecutorError::InvalidViewportExtent);
        }
        if native_textures_per_draw.len() != batch.draws.len() {
            return Err(VulkanGraphicsExecutorError::InvalidNativeTextureBinding);
        }
        let owners = self.record_draws_inner(
            command_buffer,
            color_format,
            render_pass,
            extent,
            batch,
            None,
            Some(native_buffers),
            None,
            Some(native_textures_per_draw),
            None,
        )?;
        Ok(RecordedGuestTextureLeases { owners })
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
            #[cfg(any(test, feature = "bringup-diagnostics"))]
            {
                if self.fragment_module != vk::ShaderModule::null() {
                    self.device.destroy_shader_module(self.fragment_module, None);
                }
                if self.vertex_module != vk::ShaderModule::null() {
                    self.device.destroy_shader_module(self.vertex_module, None);
                }
            }
        }
    }
}

pub fn abi_self_check() -> bool {
    // ABI self-checks must be allocation-free and must not abort the Android
    // process under memory pressure. Full fixture decoding is covered by the
    // dedicated host unit tests below.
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_command_processor::MaxwellCommandProcessorState;

    #[test]
    fn permits_only_the_single_presenter_color_output() {
        let mut outputs = [[false; 4]; crate::maxwell_sph::MAXWELL_COLOR_TARGET_COUNT];
        outputs[0] = [true, true, true, true];
        assert_eq!(validate_fragment_output_targets(&outputs, false), Ok(()));

        outputs[3][1] = true;
        assert_eq!(
            validate_fragment_output_targets(&outputs, false),
            Err(Gm20bShaderCompileError::UnsupportedColorTargetOutput(3)),
        );
    }

    #[test]
    fn compiles_and_remaps_guest_rt1_as_vulkan_dual_source_output() {
        use crate::maxwell_gm20b_graphics::encode;
        use crate::maxwell_sph::{
            MaxwellSphHeader, SphInterpMode, MAXWELL_COLOR_TARGET_COUNT,
            MAXWELL_GENERIC_ATTR_COUNT,
        };

        let (vertex_program, _) =
            crate::maxwell_gm20b_graphics::build_gm20b_passthrough_program_pair();
        let mut outputs = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        outputs[0] = [true; 4];
        outputs[1] = [true; 4];
        let fragment_sph = MaxwellSphHeader::pixel_with_io(
            [false; 4],
            [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            outputs,
            false,
        );
        let fragment_program = encode::pack_program(
            &fragment_sph,
            &[
                encode::mov32i(0, 0.25_f32.to_bits()),
                encode::mov32i(1, 0.5_f32.to_bits()),
                encode::mov32i(2, 0.75_f32.to_bits()),
                encode::mov32i(3, 1.0_f32.to_bits()),
                encode::mov32i(4, 0.5_f32.to_bits()),
                encode::mov32i(5, 0.25_f32.to_bits()),
                encode::mov32i(6, 1.0_f32.to_bits()),
                encode::mov32i(7, 1.0_f32.to_bits()),
                encode::exit_al(),
            ],
        );

        let pair = CompiledGuestGraphicsShaderPair::from_gm20b_programs(
            &vertex_program,
            &fragment_program,
        )
        .expect("RT0 and RT1 candidate outputs compile");
        assert!(pair.has_secondary_fragment_output);
        let remapped = remap_dual_source_fragment_output(&pair.fragment_spirv)
            .expect("RT1 moves to Location 0 Index 1");
        assert_eq!(remapped.validate(), Ok(()));

        let words = remapped.words();
        let mut location_zero_count = 0;
        let mut location_one_count = 0;
        let mut index_one_count = 0;
        let mut cursor = 5usize;
        while cursor < words.len() {
            let count = (words[cursor] >> 16) as usize;
            let opcode = (words[cursor] & 0xffff) as u16;
            if opcode == 71 && count == 4 {
                let decoration = words[cursor + 2];
                let value = words[cursor + 3];
                if decoration == 30 && value == 0 {
                    location_zero_count += 1;
                } else if decoration == 30 && value == 1 {
                    location_one_count += 1;
                } else if decoration == 32 && value == 1 {
                    index_one_count += 1;
                }
            }
            cursor += count;
        }
        assert_eq!(location_zero_count, 2);
        assert_eq!(location_one_count, 0);
        assert_eq!(index_one_count, 1);
    }

    #[test]
    fn admits_rt1_only_as_a_candidate_secondary_source_not_as_mrt() {
        let mut outputs = [[false; 4]; crate::maxwell_sph::MAXWELL_COLOR_TARGET_COUNT];
        outputs[0] = [true; 4];
        outputs[1] = [true; 4];
        assert_eq!(
            validate_fragment_output_targets(&outputs, false),
            Err(Gm20bShaderCompileError::UnsupportedColorTargetOutput(1)),
        );
        assert_eq!(validate_fragment_output_targets_for_shader(&outputs, false), Ok(()));

        outputs[0] = [false; 4];
        assert_eq!(
            validate_fragment_output_targets_for_shader(&outputs, false),
            Err(Gm20bShaderCompileError::MissingPrimaryColorOutputForDualSource),
        );

        outputs[0] = [true; 4];
        outputs[2] = [true, false, false, false];
        assert_eq!(
            validate_fragment_output_targets_for_shader(&outputs, false),
            Err(Gm20bShaderCompileError::UnsupportedColorTargetOutput(2)),
        );
    }

    #[test]
    fn rejects_guest_color_targets_until_guest_image_writeback_is_connected() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        assert!(validate_guest_render_target_binding(&snapshot).is_ok());

        let valid = |raw| crate::maxwell_render_state::RawMethodValue { raw, valid: 1 };
        snapshot.color_targets[0] = crate::maxwell_render_state::RawColorTargetState {
            address_upper: valid(1),
            address_lower: valid(0x2000),
            width: valid(1280),
            height: valid(720),
            format: valid(0xca),
            memory_layout: valid(2 << 4),
            third_dimension: valid(1),
            array_pitch: valid(0),
            layer_offset: valid(0),
        };
        assert!(matches!(
            validate_guest_render_target_binding(&snapshot),
            Err(VulkanGraphicsExecutorError::GuestRenderTargetNotBound),
        ));
    }

    #[test]
    fn rejects_malformed_guest_color_target_descriptors() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.color_targets[2].format =
            crate::maxwell_render_state::RawMethodValue { raw: 0xca, valid: 1 };
        assert!(matches!(
            validate_guest_render_target_binding(&snapshot),
            Err(VulkanGraphicsExecutorError::InvalidGuestRenderTarget),
        ));
    }

    #[test]
    fn permits_disabled_blend_targets_and_rejects_enabled_or_malformed_state() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        assert!(validate_guest_blend_state(&snapshot).is_ok());

        let valid = |raw| crate::maxwell_render_state::RawMethodValue { raw, valid: 1 };
        snapshot.blend_targets[2].enable = valid(1);
        assert!(matches!(
            validate_guest_blend_state(&snapshot),
            Err(VulkanGraphicsExecutorError::GuestBlendStateNotSupported(2)),
        ));

        snapshot.blend_targets[2].enable = valid(2);
        assert!(matches!(
            validate_guest_blend_state(&snapshot),
            Err(VulkanGraphicsExecutorError::InvalidGuestBlendState),
        ));
    }

    #[test]
    fn validates_dual_source_feature_limit_and_shader_output_contract() {
        let mut blend = GuestColorBlendAttachment::disabled();
        blend.enabled = true;
        blend.source_color = vk::BlendFactor::SRC1_COLOR;
        let mut limits = GraphicsDeviceLimits::vulkan_1_1_minimum();

        assert!(matches!(
            validate_dual_source_blend_request(blend, &limits, true),
            Err(VulkanGraphicsExecutorError::DualSourceBlendUnsupported),
        ));

        limits.supports_dual_src_blend = true;
        limits.max_fragment_dual_src_attachments = 1;
        assert!(matches!(
            validate_dual_source_blend_request(blend, &limits, false),
            Err(VulkanGraphicsExecutorError::MissingDualSourceFragmentOutput),
        ));
        assert!(validate_dual_source_blend_request(blend, &limits, true).is_ok());

        blend.source_color = vk::BlendFactor::SRC_ALPHA;
        assert!(matches!(
            validate_dual_source_blend_request(blend, &limits, true),
            Err(VulkanGraphicsExecutorError::UnexpectedSecondaryFragmentOutput),
        ));
        assert!(validate_dual_source_blend_request(blend, &limits, false).is_ok());
    }

    #[test]
    fn requires_both_enabled_feature_and_nonzero_attachment_limit() {
        let mut limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        limits.max_fragment_dual_src_attachments = 1;
        assert!(!limits.with_dual_src_blend_feature(false).supports_dual_src_blend);
        assert!(limits.with_dual_src_blend_feature(true).supports_dual_src_blend);
        limits.max_fragment_dual_src_attachments = 0;
        assert!(!limits.with_dual_src_blend_feature(true).supports_dual_src_blend);
    }

    #[test]
    fn rejects_fragment_depth_output_until_a_depth_attachment_exists() {
        let outputs = [[false; 4]; crate::maxwell_sph::MAXWELL_COLOR_TARGET_COUNT];
        assert_eq!(
            validate_fragment_output_targets(&outputs, true),
            Err(Gm20bShaderCompileError::UnsupportedFragmentDepthOutput),
        );
    }

    #[test]
    fn builds_stage_qualified_uniform_descriptor_layouts_with_device_limits() {
        let constant_buffers = HashMap::from([(1u32, 48u64), (19u32, 80u64)]);
        assert_eq!(
            GraphicsDeviceLimits::vulkan_1_1_minimum().max_uniform_buffer_range,
            16_384,
        );
        let bindings = build_guest_uniform_descriptor_layout_bindings(
            &constant_buffers,
            &GraphicsDeviceLimits::vulkan_1_1_minimum(),
        )
        .unwrap();
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings[0].binding, 1);
        assert_eq!(bindings[0].descriptor_type, vk::DescriptorType::UNIFORM_BUFFER);
        assert_eq!(bindings[0].descriptor_count, 1);
        assert_eq!(bindings[0].stage_flags, vk::ShaderStageFlags::VERTEX);
        assert_eq!(bindings[1].binding, 19);
        assert_eq!(bindings[1].stage_flags, vk::ShaderStageFlags::FRAGMENT);
    }

    #[test]
    fn rejects_uniform_descriptor_bank_range_and_stage_count_overflow() {
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();

        let invalid_bank = HashMap::from([(36u32, 16u64)]);
        assert!(matches!(
            build_guest_uniform_descriptor_layout_bindings(&invalid_bank, &limits),
            Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor)
        ));

        let oversized_range = HashMap::from([(0u32, u64::from(limits.max_uniform_buffer_range) + 1)]);
        assert!(matches!(
            build_guest_uniform_descriptor_layout_bindings(&oversized_range, &limits),
            Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor)
        ));

        let too_many_vertex_banks = (0u32..=limits.max_per_stage_descriptor_uniform_buffers)
            .map(|binding| (binding, 16u64))
            .collect::<HashMap<_, _>>();
        assert!(matches!(
            build_guest_uniform_descriptor_layout_bindings(&too_many_vertex_banks, &limits),
            Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor)
        ));

        let mut tight_set_limit = limits;
        tight_set_limit.max_descriptor_set_uniform_buffers = 1;
        let two_bindings = HashMap::from([(1u32, 16u64), (19u32, 16u64)]);
        assert!(matches!(
            build_guest_uniform_descriptor_layout_bindings(&two_bindings, &tight_set_limit),
            Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor)
        ));
    }


    struct TestGuestTextureImage {
        identity: GuestGpuBufferIdentity,
        revision: u64,
        view: vk::ImageView,
        layout: vk::ImageLayout,
        ready: bool,
    }

    impl GuestTextureImageOwner for TestGuestTextureImage {
        fn guest_resource_identity(&self) -> Option<GuestGpuBufferIdentity> {
            Some(self.identity)
        }
        fn guest_content_revision(&self) -> Option<u64> { Some(self.revision) }
        fn image_view(&self) -> vk::ImageView { self.view }
        fn image_layout(&self) -> vk::ImageLayout { self.layout }
        fn is_ready_for_sampling(&self) -> bool { self.ready }
    }

    fn sampled_texture_shader_pair() -> CompiledGuestGraphicsShaderPair {
        let modules = emit_bootstrap_graphics_shader_pair().unwrap();
        let vertex_digest = spirv_digest(&modules.vertex);
        let fragment_digest = spirv_digest(&modules.fragment);
        CompiledGuestGraphicsShaderPair {
            vertex_spirv: modules.vertex,
            fragment_spirv: modules.fragment,
            vertex_digest,
            fragment_digest,
            vertex_inputs: HashMap::new(),
            constant_buffers: HashMap::new(),
            texture_bindings: vec![GuestTextureDescriptorBinding {
                stage: ShaderStage::Fragment,
                texture_index: 7,
                sampler_index: 9,
                descriptor_binding: 68,
            }],
            has_secondary_fragment_output: false,
        }
    }

    #[test]
    fn builds_sampled_image_layout_and_validates_tic_owner_identity_revision_and_layout() {
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let pair = sampled_texture_shader_pair();
        let layout = build_guest_descriptor_layout_bindings(&pair, &limits)
            .expect("sampled image descriptor layout");
        assert_eq!(layout.len(), 1);
        assert_eq!(layout[0].binding, 68);
        assert_eq!(layout[0].descriptor_type, vk::DescriptorType::SAMPLED_IMAGE);
        assert_eq!(layout[0].stage_flags, vk::ShaderStageFlags::FRAGMENT);

        let identity = GuestGpuBufferIdentity {
            memory_handle: 91,
            allocation_generation: 5,
            allocation_offset: 0x200,
        };
        let owner = TestGuestTextureImage {
            identity,
            revision: 42,
            view: vk::ImageView::from_raw(17),
            layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ready: true,
        };
        let binding = NativeGuestTextureBinding::new(7, identity, 42, &owner)
            .expect("revision-qualified ready TIC image");
        let native = [binding];
        let descriptors = VulkanGraphicsDrawExecutor::build_guest_sampled_image_descriptor_bindings(
            &pair, Some(&native), &limits,
        ).expect("validated TIC view");
        assert_eq!(descriptors.len(), 1);
        assert_eq!(descriptors[0].binding, 68);
        assert_eq!(descriptors[0].image_info.image_view, owner.view);
        assert_eq!(descriptors[0].image_info.image_layout, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        assert!(core::ptr::eq(descriptors[0].owner, &owner));

        let stale = [NativeGuestTextureBinding {
            texture_index: 7,
            guest_identity: identity,
            content_revision: 41,
            owner: &owner,
        }];
        assert!(matches!(
            VulkanGraphicsDrawExecutor::build_guest_sampled_image_descriptor_bindings(
                &pair, Some(&stale), &limits,
            ),
            Err(VulkanGraphicsExecutorError::InvalidNativeTextureBinding),
        ));
        let duplicate = [binding, binding];
        assert!(matches!(
            VulkanGraphicsDrawExecutor::build_guest_sampled_image_descriptor_bindings(
                &pair, Some(&duplicate), &limits,
            ),
            Err(VulkanGraphicsExecutorError::InvalidNativeTextureBinding),
        ));
        assert!(matches!(
            VulkanGraphicsDrawExecutor::build_guest_sampled_image_descriptor_bindings(
                &pair, None, &limits,
            ),
            Err(VulkanGraphicsExecutorError::MissingNativeTextureBinding),
        ));
    }

    #[test]
    fn rejects_unretired_texture_upload_and_wrong_image_layout_before_descriptor_write() {
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let pair = sampled_texture_shader_pair();
        let identity = GuestGpuBufferIdentity {
            memory_handle: 92,
            allocation_generation: 6,
            allocation_offset: 0,
        };
        let not_ready = TestGuestTextureImage {
            identity,
            revision: 1,
            view: vk::ImageView::from_raw(18),
            layout: vk::ImageLayout::UNDEFINED,
            ready: false,
        };
        assert!(NativeGuestTextureBinding::new(7, identity, 1, &not_ready).is_none());
        let wrong_layout = TestGuestTextureImage {
            layout: vk::ImageLayout::GENERAL,
            ready: true,
            ..not_ready
        };
        assert!(NativeGuestTextureBinding::new(7, identity, 1, &wrong_layout).is_none());
        let mismatched_identity = TestGuestTextureImage {
            identity: GuestGpuBufferIdentity {
                memory_handle: 93,
                allocation_generation: 6,
                allocation_offset: 0,
            },
            revision: 1,
            view: vk::ImageView::from_raw(19),
            layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ready: true,
        };
        assert!(NativeGuestTextureBinding::new(7, identity, 1, &mismatched_identity).is_none());

        assert!(build_guest_descriptor_layout_bindings(
            &pair,
            &GraphicsDeviceLimits {
                max_per_stage_descriptor_sampled_images: 0,
                ..limits
            },
        ).is_err());
    }

    #[test]
    fn validates_stage_distinct_native_uniform_buffer_descriptor_bindings() {
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let fixture = MaxwellBringupTriangleFixture::new();
        let batch = fixture.decode_and_stage(&limits).unwrap();
        let mut plan = batch.draws[0].plan.clone();

        let vertex_identity = GuestGpuBufferIdentity {
            memory_handle: 71,
            allocation_generation: 3,
            allocation_offset: 0,
        };
        let fragment_identity = GuestGpuBufferIdentity {
            memory_handle: 72,
            allocation_generation: 4,
            allocation_offset: 0,
        };
        plan.constant_buffer_uploads = vec![
            GuestBufferUploadSpec {
                binding_id: None,
                descriptor_binding: Some(1),
                gpu_address: 0x1000,
                byte_len: 48,
                staging_offset: 0,
                identity: vertex_identity,
                content_revision: 7,
            },
            GuestBufferUploadSpec {
                binding_id: None,
                descriptor_binding: Some(19),
                gpu_address: 0x2000,
                byte_len: 80,
                staging_offset: 48,
                identity: fragment_identity,
                content_revision: 9,
            },
        ];
        let pair = CompiledGuestGraphicsShaderPair {
            vertex_spirv: emit_bootstrap_graphics_shader_pair().unwrap().vertex,
            fragment_spirv: emit_bootstrap_graphics_shader_pair().unwrap().fragment,
            vertex_digest: [1; 32],
            fragment_digest: [2; 32],
            vertex_inputs: HashMap::new(),
            constant_buffers: HashMap::from([(1, 48), (19, 80)]),
            texture_bindings: Vec::new(),
            has_secondary_fragment_output: false,
        };
        let native_buffers = [
            NativeGpuBufferBinding::from_native_parts(
                GpuAllocationIdentity {
                    resource_id: 71,
                    gpu_virtual_address: 0x1000,
                    byte_len: 48,
                    generation: 3,
                    access: crate::parallel_runtime_contracts::ResourceAccess::ReadOnly,
                },
                vertex_identity,
                48,
                7,
                11,
                0,
                48,
            ).unwrap(),
            NativeGpuBufferBinding::from_native_parts(
                GpuAllocationIdentity {
                    resource_id: 72,
                    gpu_virtual_address: 0x2000,
                    byte_len: 80,
                    generation: 4,
                    access: crate::parallel_runtime_contracts::ResourceAccess::ReadOnly,
                },
                fragment_identity,
                80,
                9,
                12,
                0,
                80,
            ).unwrap(),
        ];

        let descriptors = VulkanGraphicsDrawExecutor::build_guest_uniform_buffer_descriptor_bindings(
            &pair,
            &plan,
            &native_buffers,
            &limits,
        ).unwrap();

        assert_eq!(descriptors.len(), 2);
        assert_eq!(descriptors[0].binding, 1);
        assert_eq!(descriptors[0].buffer_info.buffer, vk::Buffer::from_raw(11));
        assert_eq!(descriptors[0].buffer_info.offset, 0);
        assert_eq!(descriptors[0].buffer_info.range, 48);
        assert_eq!(descriptors[1].binding, 19);
        assert_eq!(descriptors[1].buffer_info.buffer, vk::Buffer::from_raw(12));
        assert_eq!(descriptors[1].buffer_info.offset, 0);
        assert_eq!(descriptors[1].buffer_info.range, 80);
    }

    #[test]
    fn rejects_missing_duplicate_misaligned_and_oversized_native_ubo_bindings() {
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let fixture = MaxwellBringupTriangleFixture::new();
        let batch = fixture.decode_and_stage(&limits).unwrap();
        let identity = GuestGpuBufferIdentity {
            memory_handle: 71,
            allocation_generation: 3,
            allocation_offset: 0,
        };
        let mut plan = batch.draws[0].plan.clone();
        let upload = GuestBufferUploadSpec {
            binding_id: None,
            descriptor_binding: Some(1),
            gpu_address: 0x1000,
            byte_len: 48,
            staging_offset: 0,
            identity,
            content_revision: 7,
        };
        plan.constant_buffer_uploads = vec![upload];
        let pair = CompiledGuestGraphicsShaderPair {
            vertex_spirv: emit_bootstrap_graphics_shader_pair().unwrap().vertex,
            fragment_spirv: emit_bootstrap_graphics_shader_pair().unwrap().fragment,
            vertex_digest: [1; 32],
            fragment_digest: [2; 32],
            vertex_inputs: HashMap::new(),
            constant_buffers: HashMap::from([(1, 48)]),
            texture_bindings: Vec::new(),
            has_secondary_fragment_output: false,
        };
        let native = NativeGpuBufferBinding::from_native_parts(
            GpuAllocationIdentity {
                resource_id: 71,
                gpu_virtual_address: 0x1000,
                byte_len: 48,
                generation: 3,
                access: crate::parallel_runtime_contracts::ResourceAccess::ReadOnly,
            },
            identity,
            48,
            7,
            11,
            0,
            48,
        ).unwrap();

        assert!(matches!(
            VulkanGraphicsDrawExecutor::build_guest_uniform_buffer_descriptor_bindings(
                &pair, &plan, &[], &limits,
            ),
            Err(VulkanGraphicsExecutorError::MissingNativeResourceBinding)
        ));

        let mut duplicate_plan = plan.clone();
        duplicate_plan.constant_buffer_uploads.push(upload);
        assert!(matches!(
            VulkanGraphicsDrawExecutor::build_guest_uniform_buffer_descriptor_bindings(
                &pair, &duplicate_plan, &[native], &limits,
            ),
            Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor)
        ));

        let misaligned = NativeGpuBufferBinding::from_native_parts(
            GpuAllocationIdentity {
                resource_id: 71,
                gpu_virtual_address: 0x1000,
                byte_len: 48,
                generation: 3,
                access: crate::parallel_runtime_contracts::ResourceAccess::ReadOnly,
            },
            identity,
            48,
            7,
            11,
            4,
            52,
        ).unwrap();
        assert!(matches!(
            VulkanGraphicsDrawExecutor::build_guest_uniform_buffer_descriptor_bindings(
                &pair, &plan, &[misaligned], &limits,
            ),
            Err(VulkanGraphicsExecutorError::InvalidNativeResourceBinding)
        ));

        let mut oversized_pair = pair.clone();
        oversized_pair.constant_buffers.insert(
            1,
            u64::from(limits.max_uniform_buffer_range) + 1,
        );
        assert!(matches!(
            VulkanGraphicsDrawExecutor::build_guest_uniform_buffer_descriptor_bindings(
                &oversized_pair, &plan, &[native], &limits,
            ),
            Err(VulkanGraphicsExecutorError::InvalidUniformBufferDescriptor)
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
    fn staging_memory_budget_covers_driver_requirements_and_atom_padding() {
        assert_eq!(
            checked_staging_allocation_size(1024, 1024, 256).unwrap(),
            1024,
        );
        assert_eq!(
            checked_staging_allocation_size(1025, 1024, 256).unwrap(),
            1280,
        );
        assert!(matches!(
            checked_staging_allocation_size(
                MAX_GRAPHICS_DRAW_UPLOAD_BYTES + 1,
                MAX_GRAPHICS_DRAW_UPLOAD_BYTES,
                256,
            ).unwrap_err(),
            VulkanGraphicsExecutorError::UploadBudgetExceeded,
        ));
        assert_eq!(
            checked_staging_allocation_size(
                MAX_GRAPHICS_DRAW_UPLOAD_BYTES - 127,
                MAX_GRAPHICS_DRAW_UPLOAD_BYTES - 127,
                256,
            ).unwrap(),
            MAX_GRAPHICS_DRAW_UPLOAD_BYTES,
            "alignment padding may consume the final bytes but must stay within the 16 MiB cap",
        );
        assert!(matches!(
            checked_staging_allocation_size(1, 1, 0).unwrap_err(),
            VulkanGraphicsExecutorError::ArithmeticOverflow,
        ));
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
    fn stages_constant_buffer_bytes_and_zeroes_stale_revision_ranges() {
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
        let mut plan = build_vulkan_draw_command_plan(
            &description,
            &GraphicsDeviceLimits::vulkan_1_1_minimum(),
        )
        .unwrap();

        // Reuse a small verified range inside the fixture's vertex allocation
        // as a test constant-buffer range; it exercises the same reader contract.
        let cbuf_address = fixture.vertex_gpu_va + 4;
        let cbuf_len = 16usize;
        let (identity, content_revision) =
            reader.identity_and_revision(cbuf_address, cbuf_len).unwrap();
        let staging_offset = align_up_u64(
            plan.total_staging_bytes,
            DRAW_STAGING_ALIGNMENT_BYTES,
        )
        .unwrap();
        let byte_len = cbuf_len as u64;
        plan.constant_buffer_uploads.push(GuestBufferUploadSpec {
            binding_id: None,
            descriptor_binding: Some(19),
            gpu_address: cbuf_address,
            byte_len,
            staging_offset,
            identity,
            content_revision,
        });
        plan.total_staging_bytes = staging_offset + byte_len;

        let mut staging = vec![0xAA; plan.total_staging_bytes as usize];
        stage_draw_buffers(&plan, &reader, &mut staging).unwrap();
        let start = staging_offset as usize;
        let end = start + cbuf_len;
        assert_eq!(
            &staging[start..end],
            &fixture.vertex_bytes[4..4 + cbuf_len]
        );

        let mut stale_plan = plan.clone();
        stale_plan.constant_buffer_uploads[0].content_revision += 1;
        let mut stale_staging = vec![0xAA; stale_plan.total_staging_bytes as usize];
        assert_eq!(
            stage_draw_buffers(&stale_plan, &reader, &mut stale_staging),
            Err(VulkanGraphicsPlanError::GuestMemoryChanged)
        );
        assert!(stale_staging[start..end].iter().all(|byte| *byte == 0));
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
    fn pipeline_cache_key_changes_for_blend_equations_and_component_masks() {
        let disabled = GuestColorBlendAttachment::disabled();
        let enabled = GuestColorBlendAttachment {
            enabled: true,
            source_color: vk::BlendFactor::SRC_ALPHA,
            destination_color: vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
            color_operation: vk::BlendOp::ADD,
            source_alpha: vk::BlendFactor::ONE,
            destination_alpha: vk::BlendFactor::ZERO,
            alpha_operation: vk::BlendOp::ADD,
            write_mask: vk::ColorComponentFlags::RGBA,
            blend_constant_bits: [0; 4],
        };
        let base = compute_pipeline_cache_key_with_blend(
            42, vk::Format::R8G8B8A8_UNORM, [1; 32], [2; 32], disabled,
        );
        let blended = compute_pipeline_cache_key_with_blend(
            42, vk::Format::R8G8B8A8_UNORM, [1; 32], [2; 32], enabled,
        );
        let masked = compute_pipeline_cache_key_with_blend(
            42,
            vk::Format::R8G8B8A8_UNORM,
            [1; 32],
            [2; 32],
            GuestColorBlendAttachment {
                write_mask: vk::ColorComponentFlags::R | vk::ColorComponentFlags::B,
                ..disabled
            },
        );
        assert_ne!(base, blended);
        assert_ne!(base, masked);
        assert_ne!(blended, masked);
    }

    #[test]
    fn validates_logic_op_feature_blend_and_format_requirements() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.logic_op.enable = crate::maxwell_render_state::RawMethodValue {
            raw: 1,
            valid: 1,
        };
        snapshot.logic_op.operation = crate::maxwell_render_state::RawMethodValue {
            raw: 0x1506,
            valid: 1,
        };
        let blend = GuestColorBlendAttachment::disabled();
        let no_feature = GraphicsDeviceLimits::vulkan_1_1_minimum();

        assert!(matches!(
            validate_guest_logic_op_state(
                &snapshot,
                blend,
                &no_feature,
                vk::Format::R8G8B8A8_UNORM,
            ),
            Err(VulkanGraphicsExecutorError::GuestLogicOpUnsupported),
        ));

        let limits = no_feature.with_logic_op_feature(true);
        let decoded = validate_guest_logic_op_state(
            &snapshot,
            blend,
            &limits,
            vk::Format::R8G8B8A8_UNORM,
        )
        .expect("enabled XOR logic-op request is supported");
        assert_eq!(
            decoded,
            GuestLogicOpState {
                enabled: true,
                operation: vk::LogicOp::XOR,
            },
        );
        assert!(matches!(
            validate_guest_logic_op_state(
                &snapshot,
                GuestColorBlendAttachment {
                    enabled: true,
                    ..blend
                },
                &limits,
                vk::Format::R8G8B8A8_UNORM,
            ),
            Err(VulkanGraphicsExecutorError::GuestLogicOpBlendConflict),
        ));
        assert!(matches!(
            validate_guest_logic_op_state(
                &snapshot,
                blend,
                &limits,
                vk::Format::R32G32B32A32_SFLOAT,
            ),
            Err(VulkanGraphicsExecutorError::GuestLogicOpFormatUnsupported(
                vk::Format::R32G32B32A32_SFLOAT
            )),
        ));

        snapshot.logic_op.enable.raw = 2;
        assert!(matches!(
            validate_guest_logic_op_state(
                &snapshot,
                blend,
                &limits,
                vk::Format::R8G8B8A8_UNORM,
            ),
            Err(VulkanGraphicsExecutorError::GuestLogicOpState(
                MaxwellLogicOpStateError::InvalidEnable(2)
            )),
        ));
    }

    #[test]
    fn pipeline_cache_key_changes_for_logic_op_enable_and_operation() {
        let blend = GuestColorBlendAttachment::disabled();
        let disabled = GuestLogicOpState::disabled();
        let xor = GuestLogicOpState {
            enabled: true,
            operation: vk::LogicOp::XOR,
        };
        let invert = GuestLogicOpState {
            enabled: true,
            operation: vk::LogicOp::INVERT,
        };
        let key = |logic| {
            compute_pipeline_cache_key_with_blend_and_logic(
                42,
                vk::Format::R8G8B8A8_UNORM,
                [1; 32],
                [2; 32],
                blend,
                logic,
            )
        };
        assert_ne!(key(disabled), key(xor));
        assert_ne!(key(xor), key(invert));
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
        // Equal guest bank indices are distinct descriptor bindings: VS c1
        // requires 48 bytes at binding 1; FS c1 requires 80 bytes at binding 19.
        assert_eq!(pair.constant_buffers.get(&1), Some(&48));
        assert_eq!(pair.constant_buffers.get(&19), Some(&80));
        assert_eq!(pair.constant_buffers.len(), 2);
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}


#[cfg(test)]
mod device_aspect_viewport_tests {
    use super::*;

    #[test]
    fn wide_phone_landscape_uses_centered_sixteen_nine_content() {
        let (viewport, scissor) = select_16_9_viewport(vk::Extent2D {
            width: 2392,
            height: 1084,
        }).expect("nonzero landscape extent");
        assert_eq!(scissor.extent.width, 1927);
        assert_eq!(scissor.extent.height, 1084);
        assert_eq!(scissor.offset.x, 232);
        assert_eq!(scissor.offset.y, 0);
        assert_eq!(viewport.x, 232.0);
        assert_eq!(viewport.y, 0.0);
        assert_eq!(viewport.width, 1927.0);
        assert_eq!(viewport.height, 1084.0);
    }

    #[test]
    fn standard_sixteen_nine_surface_uses_full_extent() {
        let (viewport, scissor) = select_16_9_viewport(vk::Extent2D {
            width: 1920,
            height: 1080,
        }).expect("nonzero extent");
        assert_eq!(scissor.offset, vk::Offset2D { x: 0, y: 0 });
        assert_eq!(scissor.extent, vk::Extent2D { width: 1920, height: 1080 });
        assert_eq!(viewport.width, 1920.0);
        assert_eq!(viewport.height, 1080.0);
    }

    #[test]
    fn portrait_surface_letterboxes_vertically_without_stretching() {
        let (_, scissor) = select_16_9_viewport(vk::Extent2D {
            width: 1084,
            height: 2392,
        }).expect("nonzero portrait extent");
        assert_eq!(scissor.extent.width, 1084);
        assert_eq!(scissor.extent.height, 609);
        assert_eq!(scissor.offset.x, 0);
        assert_eq!(scissor.offset.y, 891);
    }

    #[test]
    fn zero_sized_surface_has_no_content_viewport() {
        assert!(select_16_9_viewport(vk::Extent2D { width: 0, height: 1080 }).is_none());
        assert!(select_16_9_viewport(vk::Extent2D { width: 1920, height: 0 }).is_none());
    }
}
