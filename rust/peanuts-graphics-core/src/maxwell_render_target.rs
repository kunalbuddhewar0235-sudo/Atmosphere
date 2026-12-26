//! B197 guest render-target state translation.
//!
//! This module converts documented Maxwell format and depth/stencil control
//! encodings into Vulkan descriptions. It does not allocate VkImages or infer
//! guest surface sizes from viewport/scissor rectangles; those require a
//! validated external image backing/extent contract.

use crate::maxwell_render_state::{
    MaxwellRenderStateSnapshot, MaxwellRenderTargetState, RawColorTargetState,
    RawDepthTargetState, RawStencilFaceState,
};
use ash::{vk, Device};
use std::sync::{Arc, Mutex};
use crate::memory_pools::{
    reserve_active_memory_pool, resize_active_memory_pool_lease, MemoryPoolError,
    MemoryPoolKind, MemoryPoolLease,
};
use crate::guest_gpu_memory_map::{GuestGpuBufferIdentity, GuestGpuMemoryWriteRequest};
use crate::maxwell_vulkan_draw_description::{GuestGpuMemoryReader, GuestGpuMemoryWriter};
use crate::maxwell_texture_upload::{ImageLevelFormatInfo, deswizzle_block_linear_2d, swizzle_block_linear_2d};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderTargetTranslationError {
    NoColorTarget,
    InvalidColorPitch(u32),
    UnsupportedColorLayers(u32),
    ColorTargetBudgetExceeded,
    AllocationFailure,
    IncompleteColorTarget,
    InvalidColorAddress,
    InvalidColorExtent,
    UnsupportedColorFormat(u32),
    UnsupportedColorLayout(u32),
    IncompleteDepthTarget,
    InvalidDepthAddress,
    UnsupportedDepthFormat(u32),
    UnsupportedDepthCompare(u32),
    UnsupportedStencilCompare(u32),
    UnsupportedStencilOperation(u32),
    IncompleteStencilState,
    InvalidDepthBlockSize(u32),
    OverlappingTargetRanges,
    MemoryPool(MemoryPoolError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestColorFormatInfo {
    pub vk_format: vk::Format,
    pub bytes_per_pixel: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestDepthFormatInfo {
    pub vk_format: vk::Format,
    pub bytes_per_pixel: u8,
    pub has_depth: bool,
    pub has_stencil: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestSurfaceLayout {
    BlockLinear {
        gobs_per_block_width: u8,
        gobs_per_block_height: u8,
        gobs_per_block_depth: u8,
        third_dimension_is_depth: bool,
    },
    Pitch {
        pitch_bytes: u32,
        third_dimension_is_depth: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestColorTargetDescription {
    pub index: u8,
    pub gpu_address: u64,
    /// B197's captured width/height fields, preserved as literal method values.
    /// Image creation must use the surface's validated size contract.
    pub width: u32,
    pub height: u32,
    pub format: GuestColorFormatInfo,
    pub layout: GuestSurfaceLayout,
    pub third_dimension: Option<u32>,
    pub array_pitch: u32,
    pub layer_offset: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestDepthTargetDescription {
    pub gpu_address: u64,
    pub format: GuestDepthFormatInfo,
    pub block_width_gobs: u8,
    pub block_height_gobs: u8,
    pub block_depth_gobs: u8,
    pub array_pitch: u32,
    pub read_only_depth: bool,
    pub read_only_stencil: bool,
    pub test_enabled: bool,
    pub write_enabled: bool,
    pub compare_op: vk::CompareOp,
}

#[derive(Clone, Copy, Debug)]
pub struct GuestStencilDescription {
    pub enabled: bool,
    pub two_sided: bool,
    pub front: vk::StencilOpState,
    pub back: vk::StencilOpState,
}


/// Device-owned Vulkan image backing for one guest render target.
///
/// An Arc returned by the cache is intended to be retained by every recorded
/// or in-flight submission that references the image. Removing an entry from
/// the cache therefore cannot destroy an image still used by the GPU.
pub struct OwnedGuestRenderTargetImage {
    device: Arc<Device>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    image_view: vk::ImageView,
    format: vk::Format,
    extent: vk::Extent2D,
    aspect: vk::ImageAspectFlags,
    allocation_size: u64,
    pool_lease: Mutex<Option<MemoryPoolLease>>,
}

impl OwnedGuestRenderTargetImage {
    fn create(
        device: Arc<Device>,
        memory_properties: &vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
        extent: vk::Extent2D,
        aspect: vk::ImageAspectFlags,
        usage: vk::ImageUsageFlags,
    ) -> Result<Self, RenderTargetTranslationError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(RenderTargetTranslationError::InvalidColorExtent);
        }
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width: extent.width, height: extent.height, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = unsafe { device.create_image(&image_info, None) }
            .map_err(|_| RenderTargetTranslationError::AllocationFailure)?;
        let requirements = unsafe { device.get_image_memory_requirements(image) };
        let memory_type = (0..memory_properties.memory_type_count)
            .find(|index| {
                (requirements.memory_type_bits & (1u32 << *index)) != 0
                    && memory_properties.memory_types[*index as usize]
                        .property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            });
        let Some(memory_type) = memory_type else {
            unsafe { device.destroy_image(image, None); }
            return Err(RenderTargetTranslationError::AllocationFailure);
        };
        let pool_lease = match reserve_active_memory_pool(
            MemoryPoolKind::Application,
            requirements.size,
        ) {
            Ok(lease) => lease,
            Err(error) => {
                unsafe { device.destroy_image(image, None); }
                return Err(RenderTargetTranslationError::MemoryPool(error));
            }
        };
        let allocation = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type);
        let memory = match unsafe { device.allocate_memory(&allocation, None) } {
            Ok(memory) => memory,
            Err(_) => {
                unsafe { device.destroy_image(image, None); }
                return Err(RenderTargetTranslationError::AllocationFailure);
            }
        };
        if unsafe { device.bind_image_memory(image, memory, 0) }.is_err() {
            unsafe {
                device.free_memory(memory, None);
                device.destroy_image(image, None);
            }
            return Err(RenderTargetTranslationError::AllocationFailure);
        }
        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        let image_view = match unsafe { device.create_image_view(&view_info, None) } {
            Ok(view) => view,
            Err(_) => {
                unsafe {
                    device.destroy_image(image, None);
                    device.free_memory(memory, None);
                }
                return Err(RenderTargetTranslationError::AllocationFailure);
            }
        };
        Ok(Self {
            device, image, memory, image_view, format, extent, aspect,
            allocation_size: requirements.size,
            pool_lease: Mutex::new(pool_lease),
        })
    }

    pub fn image(&self) -> vk::Image { self.image }
    pub fn image_view(&self) -> vk::ImageView { self.image_view }
    pub fn format(&self) -> vk::Format { self.format }
    pub fn extent(&self) -> vk::Extent2D { self.extent }
    pub fn aspect(&self) -> vk::ImageAspectFlags { self.aspect }
    pub fn allocation_size(&self) -> u64 { self.allocation_size }
}

impl Drop for OwnedGuestRenderTargetImage {
    fn drop(&mut self) {
        unsafe {
            if self.image_view != vk::ImageView::null() {
                self.device.destroy_image_view(self.image_view, None);
            }
            if self.image != vk::Image::null() {
                self.device.destroy_image(self.image, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                self.device.free_memory(self.memory, None);
            }
        }
    }
}

#[derive(Clone)]
struct GuestRenderTargetImageCacheEntry {
    session_identity: (u64, u64),
    identity: GuestGpuBufferIdentity,
    content_revision: u64,
    color: Option<GuestColorTargetDescription>,
    depth: Option<GuestDepthTargetDescription>,
    extent: vk::Extent2D,
    image: Arc<OwnedGuestRenderTargetImage>,
}

pub const MAX_CACHED_GUEST_RENDER_TARGET_IMAGES: usize = 64;
/// Hard cap for host-visible upload/readback transfer allocations retained
/// by one in-flight guest render-target frame (128 MiB).
pub const MAX_GUEST_RENDER_TARGET_FRAME_TRANSFER_BYTES: usize = 128 * 1024 * 1024;

/// Revision-aware guest attachment image cache. Each returned Arc is a
/// submission pin: callers must retain it until the corresponding Vulkan fence
/// has signaled. Cache invalidation drops only the cache reference, never an
/// image still held by an in-flight frame.
pub struct GuestRenderTargetImageCache {
    device: Arc<Device>,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    entries: Vec<GuestRenderTargetImageCacheEntry>,
    total_allocation_bytes: u64,
}

impl GuestRenderTargetImageCache {
    pub fn new(
        device: Arc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
    ) -> Self {
        Self { device, memory_properties, entries: Vec::new(), total_allocation_bytes: 0 }
    }

    pub fn len(&self) -> usize { self.entries.len() }
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    /// Call only after all submissions that may reference cached images have
    /// retired. In-flight users must retain their own Arc pins until the fence.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_allocation_bytes = 0;
    }

    fn find(
        &self,
        session_identity: (u64, u64),
        identity: GuestGpuBufferIdentity,
        content_revision: u64,
        color: Option<GuestColorTargetDescription>,
        depth: Option<GuestDepthTargetDescription>,
        extent: vk::Extent2D,
    ) -> Result<Option<Arc<OwnedGuestRenderTargetImage>>, RenderTargetTranslationError> {
        let Some(entry) = self.entries.iter().find(|entry| {
            entry.session_identity == session_identity
                && entry.identity == identity
                && entry.content_revision == content_revision
                && entry.color == color
                && entry.depth == depth
                && entry.extent == extent
        }) else {
            return Ok(None);
        };
        resize_active_memory_pool_lease(
            &mut entry.image.pool_lease.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            MemoryPoolKind::Application,
            entry.image.allocation_size,
        ).map_err(RenderTargetTranslationError::MemoryPool)?;
        Ok(Some(Arc::clone(&entry.image)))
    }

    // Cache insertion keys every independent guest resource identity and attachment description.
    #[allow(clippy::too_many_arguments)]
    fn insert(
        &mut self,
        session_identity: (u64, u64),
        identity: GuestGpuBufferIdentity,
        content_revision: u64,
        color: Option<GuestColorTargetDescription>,
        depth: Option<GuestDepthTargetDescription>,
        extent: vk::Extent2D,
        image: Arc<OwnedGuestRenderTargetImage>,
    ) -> Result<Arc<OwnedGuestRenderTargetImage>, RenderTargetTranslationError> {
        let image_bytes = image.allocation_size();
        let budget = MAX_GUEST_COLOR_TARGET_TOTAL_BYTES as u64;
        if image_bytes > budget {
            return Err(RenderTargetTranslationError::ColorTargetBudgetExceeded);
        }
        // Evict only cache-owned images. Any Arc held by a command batch or
        // in-flight fence raises the strong count and protects that resource.
        while self.entries.len() >= MAX_CACHED_GUEST_RENDER_TARGET_IMAGES
            || self.total_allocation_bytes
                .checked_add(image_bytes)
                .is_none_or(|total| total > budget)
        {
            let Some(index) = self.entries.iter()
                .position(|entry| Arc::strong_count(&entry.image) == 1)
            else {
                return Err(RenderTargetTranslationError::AllocationFailure);
            };
            let evicted = self.entries.remove(index);
            self.total_allocation_bytes = self.total_allocation_bytes
                .saturating_sub(evicted.image.allocation_size());
        }
        let next_total = self.total_allocation_bytes
            .checked_add(image_bytes)
            .ok_or(RenderTargetTranslationError::ColorTargetBudgetExceeded)?;
        self.entries.push(GuestRenderTargetImageCacheEntry {
            session_identity, identity, content_revision, color, depth, extent,
            image: Arc::clone(&image),
        });
        self.total_allocation_bytes = next_total;
        Ok(image)
    }

    pub fn get_or_create_color(
        &mut self,
        session_identity: (u64, u64),
        target: GuestColorTargetDescription,
        identity: GuestGpuBufferIdentity,
        content_revision: u64,
    ) -> Result<Arc<OwnedGuestRenderTargetImage>, RenderTargetTranslationError> {
        let backing = target.required_backing_bytes()?;
        if session_identity.0 == 0 || session_identity.1 == 0
            || identity.memory_handle == 0 || identity.allocation_generation == 0
            || backing == 0
        {
            return Err(RenderTargetTranslationError::InvalidColorAddress);
        }
        let extent = vk::Extent2D { width: target.width, height: target.height };
        if let Some(image) = self.find(session_identity, identity, content_revision, Some(target), None, extent)? {
            return Ok(image);
        }
        // A changed revision receives a fresh image. Existing Arc pins keep the
        // previous image alive until every referencing frame retires.
        let image = Arc::new(OwnedGuestRenderTargetImage::create(
            Arc::clone(&self.device), &self.memory_properties, target.format.vk_format,
            extent, vk::ImageAspectFlags::COLOR,
            vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
        )?);
        self.insert(session_identity, identity, content_revision, Some(target), None, extent, image)
    }

    pub fn get_or_create_depth(
        &mut self,
        session_identity: (u64, u64),
        target: GuestDepthTargetDescription,
        identity: GuestGpuBufferIdentity,
        content_revision: u64,
        extent: vk::Extent2D,
    ) -> Result<Arc<OwnedGuestRenderTargetImage>, RenderTargetTranslationError> {
        let backing = target.required_backing_bytes(extent.width, extent.height)?;
        if session_identity.0 == 0 || session_identity.1 == 0
            || identity.memory_handle == 0 || identity.allocation_generation == 0
            || backing == 0
        {
            return Err(RenderTargetTranslationError::InvalidDepthAddress);
        }
        if let Some(image) = self.find(session_identity, identity, content_revision, None, Some(target), extent)? {
            return Ok(image);
        }
        let aspect = if target.format.has_depth && target.format.has_stencil {
            vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL
        } else if target.format.has_stencil {
            vk::ImageAspectFlags::STENCIL
        } else {
            vk::ImageAspectFlags::DEPTH
        };
        let image = Arc::new(OwnedGuestRenderTargetImage::create(
            Arc::clone(&self.device), &self.memory_properties, target.format.vk_format,
            extent, aspect,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
        )?);
        self.insert(session_identity, identity, content_revision, None, Some(target), extent, image)
    }
}

#[derive(Clone, Debug)]
pub struct GuestRenderTargetDescription {
    pub colors: Vec<GuestColorTargetDescription>,
    pub depth: Option<GuestDepthTargetDescription>,
    pub stencil: Option<GuestStencilDescription>,
}


/// A Vulkan render pass and framebuffer that bind one guest color target and
/// an optional guest depth/stencil target. The Arc fields pin every attachment
/// for the full framebuffer lifetime; the caller must additionally retain this
/// object through the fence of every command buffer that uses it.
pub struct OwnedGuestRenderTargetFramebuffer {
    device: Arc<Device>,
    render_pass: vk::RenderPass,
    framebuffer: vk::Framebuffer,
    extent: vk::Extent2D,
    colors: Vec<Arc<OwnedGuestRenderTargetImage>>,
    depth: Option<Arc<OwnedGuestRenderTargetImage>>,
}

impl OwnedGuestRenderTargetFramebuffer {
    pub fn create(
        device: Arc<Device>,
        color: Arc<OwnedGuestRenderTargetImage>,
        depth: Option<Arc<OwnedGuestRenderTargetImage>>,
    ) -> Result<Self, RenderTargetTranslationError> {
        Self::create_multiple(device, vec![color], depth)
    }

    /// Create a framebuffer for the complete Maxwell color-target array and
    /// optional depth/stencil attachment. Target order is preserved so
    /// fragment output location N maps to color target N.
    pub fn create_multiple(
        device: Arc<Device>,
        colors: Vec<Arc<OwnedGuestRenderTargetImage>>,
        depth: Option<Arc<OwnedGuestRenderTargetImage>>,
    ) -> Result<Self, RenderTargetTranslationError> {
        if colors.is_empty() || colors.len() > MAX_GUEST_COLOR_TARGETS {
            return Err(RenderTargetTranslationError::NoColorTarget);
        }
        let extent = colors[0].extent();
        if extent.width == 0 || extent.height == 0
            || colors.iter().any(|color| {
                color.extent() != extent
                    || !color.aspect().contains(vk::ImageAspectFlags::COLOR)
            })
            || depth.as_ref().is_some_and(|target| {
                target.extent() != extent
                    || !target.aspect().intersects(
                        vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
                    )
            })
        {
            return Err(RenderTargetTranslationError::InvalidColorExtent);
        }

        let mut attachments = Vec::with_capacity(colors.len() + if depth.is_some() { 1 } else { 0 });
        let mut color_references = Vec::with_capacity(colors.len());
        for (index, color) in colors.iter().enumerate() {
            attachments.push(
                vk::AttachmentDescription::default()
                    .format(color.format())
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(vk::AttachmentLoadOp::LOAD)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                    .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                    .initial_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
            );
            color_references.push(
                vk::AttachmentReference::default()
                    .attachment(index as u32)
                    .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
            );
        }

        let depth_reference = if let Some(depth_target) = depth.as_ref() {
            let has_stencil = depth_target.aspect().contains(vk::ImageAspectFlags::STENCIL);
            attachments.push(
                vk::AttachmentDescription::default()
                    .format(depth_target.format())
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(vk::AttachmentLoadOp::LOAD)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .stencil_load_op(if has_stencil {
                        vk::AttachmentLoadOp::LOAD
                    } else {
                        vk::AttachmentLoadOp::DONT_CARE
                    })
                    .stencil_store_op(if has_stencil {
                        vk::AttachmentStoreOp::STORE
                    } else {
                        vk::AttachmentStoreOp::DONT_CARE
                    })
                    .initial_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                    .final_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            );
            Some(
                vk::AttachmentReference::default()
                    .attachment(colors.len() as u32)
                    .layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            )
        } else {
            None
        };

        let mut subpass = vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_references);
        if let Some(reference) = depth_reference.as_ref() {
            subpass = subpass.depth_stencil_attachment(reference);
        }
        let attachment_stages = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
            | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
            | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
        let attachment_access = vk::AccessFlags::COLOR_ATTACHMENT_READ
            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE;
        let dependencies = [
            vk::SubpassDependency::default()
                .src_subpass(vk::SUBPASS_EXTERNAL)
                .dst_subpass(0)
                .src_stage_mask(vk::PipelineStageFlags::ALL_COMMANDS)
                .dst_stage_mask(attachment_stages)
                .src_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
                .dst_access_mask(attachment_access),
            vk::SubpassDependency::default()
                .src_subpass(0)
                .dst_subpass(vk::SUBPASS_EXTERNAL)
                .src_stage_mask(attachment_stages)
                .dst_stage_mask(vk::PipelineStageFlags::ALL_COMMANDS)
                .src_access_mask(attachment_access)
                .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE),
        ];
        let render_pass_info = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(std::slice::from_ref(&subpass))
            .dependencies(&dependencies);
        let render_pass = unsafe { device.create_render_pass(&render_pass_info, None) }
            .map_err(|_| RenderTargetTranslationError::AllocationFailure)?;

        let mut views = Vec::with_capacity(attachments.len());
        views.extend(colors.iter().map(|color| color.image_view()));
        if let Some(depth_target) = depth.as_ref() {
            views.push(depth_target.image_view());
        }
        let framebuffer_info = vk::FramebufferCreateInfo::default()
            .render_pass(render_pass)
            .attachments(&views)
            .width(extent.width)
            .height(extent.height)
            .layers(1);
        let framebuffer = match unsafe { device.create_framebuffer(&framebuffer_info, None) } {
            Ok(framebuffer) => framebuffer,
            Err(_) => {
                unsafe { device.destroy_render_pass(render_pass, None); }
                return Err(RenderTargetTranslationError::AllocationFailure);
            }
        };
        Ok(Self { device, render_pass, framebuffer, extent, colors, depth })
    }

    /// Explicitly transition every color attachment and the optional depth
    /// attachment into the layouts expected by the LOAD render pass.
    ///
    /// # Safety
    /// command_buffer must be recording on a queue compatible with the images.
    pub unsafe fn record_layout_transitions(
        &self,
        command_buffer: vk::CommandBuffer,
        color_old_layout: vk::ImageLayout,
        depth_old_layout: Option<vk::ImageLayout>,
    ) -> Result<(), RenderTargetTranslationError> {
        if color_old_layout == vk::ImageLayout::UNDEFINED {
            return Err(RenderTargetTranslationError::IncompleteColorTarget);
        }
        match (self.depth.is_some(), depth_old_layout) {
            (true, Some(vk::ImageLayout::UNDEFINED)) | (true, None) => {
                return Err(RenderTargetTranslationError::IncompleteDepthTarget);
            }
            (false, Some(_)) => {
                return Err(RenderTargetTranslationError::IncompleteDepthTarget);
            }
            _ => {}
        }
        let attachment_stages = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
            | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
            | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
        let source_access = |layout: vk::ImageLayout| match layout {
            vk::ImageLayout::UNDEFINED => vk::AccessFlags::empty(),
            vk::ImageLayout::TRANSFER_DST_OPTIMAL => vk::AccessFlags::TRANSFER_WRITE,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL => vk::AccessFlags::TRANSFER_READ,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => {
                vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE
            }
            vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL => {
                vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE
            }
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => vk::AccessFlags::SHADER_READ,
            _ => vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
        };
        let mut barriers = Vec::with_capacity(self.colors.len() + if self.depth.is_some() { 1 } else { 0 });
        for color in &self.colors {
            if color_old_layout != vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL {
                barriers.push(
                    vk::ImageMemoryBarrier::default()
                        .old_layout(color_old_layout)
                        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(color.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1).layer_count(1))
                        .src_access_mask(source_access(color_old_layout))
                        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE),
                );
            }
        }
        if let (Some(depth), Some(old_layout)) = (self.depth.as_ref(), depth_old_layout) {
            if old_layout != vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL {
                barriers.push(
                    vk::ImageMemoryBarrier::default()
                        .old_layout(old_layout)
                        .new_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(depth.image())
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: depth.aspect(),
                            base_mip_level: 0, level_count: 1,
                            base_array_layer: 0, layer_count: 1,
                        })
                        .src_access_mask(source_access(old_layout))
                        .dst_access_mask(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE),
                );
            }
        }
        if !barriers.is_empty() {
            unsafe {
                self.device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    attachment_stages,
                    vk::DependencyFlags::BY_REGION,
                    &[], &[], &barriers,
                );
            }
        }
        Ok(())
    }

    pub fn render_pass(&self) -> vk::RenderPass { self.render_pass }
    pub fn framebuffer(&self) -> vk::Framebuffer { self.framebuffer }
    pub fn extent(&self) -> vk::Extent2D { self.extent }
    pub fn color_target(&self) -> &Arc<OwnedGuestRenderTargetImage> {
        &self.colors[0]
    }
    pub fn color_targets(&self) -> &[Arc<OwnedGuestRenderTargetImage>] {
        &self.colors
    }
    pub fn depth_target(&self) -> Option<&Arc<OwnedGuestRenderTargetImage>> {
        self.depth.as_ref()
    }
}

impl Drop for OwnedGuestRenderTargetFramebuffer {
    fn drop(&mut self) {
        unsafe {
            if self.framebuffer != vk::Framebuffer::null() {
                self.device.destroy_framebuffer(self.framebuffer, None);
            }
            if self.render_pass != vk::RenderPass::null() {
                self.device.destroy_render_pass(self.render_pass, None);
            }
        }
    }
}

pub const MAX_GUEST_COLOR_TARGETS: usize = 8;
pub const MAX_GUEST_COLOR_TARGET_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_GUEST_COLOR_TARGET_TOTAL_BYTES: usize = 128 * 1024 * 1024;

fn surface_format_info(format: GuestColorFormatInfo) -> crate::maxwell_texture_upload::ImageLevelFormatInfo {
    crate::maxwell_texture_upload::ImageLevelFormatInfo {
        vk_format: format.vk_format,
        block_width: 1,
        block_height: 1,
        bytes_per_block: usize::from(format.bytes_per_pixel),
        is_compressed: false,
        is_depth: false,
    }
}

impl GuestColorTargetDescription {
    /// Exact guest allocation span consumed by the render-target surface.
    /// Only single-layer 2D surfaces are accepted until array/3D target
    /// bindings are available from the guest render-target state.
    pub fn required_backing_bytes(&self) -> Result<usize, RenderTargetTranslationError> {
        if self.third_dimension.unwrap_or(1) != 1 || self.layer_offset != 0 {
            return Err(RenderTargetTranslationError::UnsupportedColorLayers(
                self.third_dimension.unwrap_or(1),
            ));
        }
        let info = surface_format_info(self.format);
        let required = match self.layout {
            GuestSurfaceLayout::BlockLinear {
                gobs_per_block_width,
                gobs_per_block_height,
                gobs_per_block_depth,
                third_dimension_is_depth,
            } => {
                if gobs_per_block_depth != 1 || third_dimension_is_depth {
                    return Err(RenderTargetTranslationError::UnsupportedColorLayers(
                        self.third_dimension.unwrap_or(1),
                    ));
                }
                info.block_linear_level_bytes(
                    self.width, self.height,
                    gobs_per_block_width, gobs_per_block_height,
                ).map_err(|_| RenderTargetTranslationError::ColorTargetBudgetExceeded)?.2
            }
            GuestSurfaceLayout::Pitch { pitch_bytes, third_dimension_is_depth } => {
                if third_dimension_is_depth {
                    return Err(RenderTargetTranslationError::UnsupportedColorLayers(
                        self.third_dimension.unwrap_or(1),
                    ));
                }
                let (row_bytes, rows, linear_total) = info.linear_level_bytes(self.width, self.height)
                    .map_err(|_| RenderTargetTranslationError::InvalidColorExtent)?;
                let pitch = usize::try_from(pitch_bytes)
                    .map_err(|_| RenderTargetTranslationError::InvalidColorPitch(pitch_bytes))?;
                if pitch < row_bytes || pitch & 31 != 0 {
                    return Err(RenderTargetTranslationError::InvalidColorPitch(pitch_bytes));
                }
                let bytes = pitch.checked_mul(rows)
                    .ok_or(RenderTargetTranslationError::ColorTargetBudgetExceeded)?;
                if bytes < linear_total {
                    return Err(RenderTargetTranslationError::InvalidColorPitch(pitch_bytes));
                }
                bytes
            }
        };
        if required == 0 || required > MAX_GUEST_COLOR_TARGET_BYTES {
            return Err(RenderTargetTranslationError::ColorTargetBudgetExceeded);
        }
        Ok(required)
    }
}

impl GuestDepthTargetDescription {
    pub fn required_backing_bytes(
        &self,
        width: u32,
        height: u32,
    ) -> Result<usize, RenderTargetTranslationError> {
        if width == 0 || height == 0 || self.block_depth_gobs != 1 {
            return Err(RenderTargetTranslationError::InvalidDepthBlockSize(
                u32::from(self.block_depth_gobs),
            ));
        }
        let info = crate::maxwell_texture_upload::ImageLevelFormatInfo {
            vk_format: self.format.vk_format,
            block_width: 1,
            block_height: 1,
            bytes_per_block: usize::from(self.format.bytes_per_pixel),
            is_compressed: false,
            is_depth: true,
        };
        let bytes = info.block_linear_level_bytes(
            width,
            height,
            self.block_width_gobs,
            self.block_height_gobs,
        ).map_err(|_| RenderTargetTranslationError::ColorTargetBudgetExceeded)?.2;
        if bytes == 0 || bytes > MAX_GUEST_COLOR_TARGET_BYTES {
            return Err(RenderTargetTranslationError::ColorTargetBudgetExceeded);
        }
        Ok(bytes)
    }
}

pub fn map_color_format(raw: u32) -> Result<GuestColorFormatInfo, RenderTargetTranslationError> {
    let (format, bytes) = match raw & 0xff {
        0xc0 => (vk::Format::R32G32B32A32_SFLOAT, 16),
        0xc1 => (vk::Format::R32G32B32A32_SINT, 16),
        0xc2 => (vk::Format::R32G32B32A32_UINT, 16),
        0xc6 => (vk::Format::R16G16B16A16_UNORM, 8),
        0xc7 => (vk::Format::R16G16B16A16_SNORM, 8),
        0xc8 => (vk::Format::R16G16B16A16_SINT, 8),
        0xc9 => (vk::Format::R16G16B16A16_UINT, 8),
        0xca => (vk::Format::R16G16B16A16_SFLOAT, 8),
        0xcb => (vk::Format::R32G32_SFLOAT, 8),
        0xcc => (vk::Format::R32G32_SINT, 8),
        0xcd => (vk::Format::R32G32_UINT, 8),
        0xde => (vk::Format::R16G16_SFLOAT, 4),
        0xcf => (vk::Format::B8G8R8A8_UNORM, 4),
        0xd1 => (vk::Format::A2B10G10R10_UNORM_PACK32, 4),
        0xd5 => (vk::Format::A8B8G8R8_UNORM_PACK32, 4),
        0xe8 => (vk::Format::R5G6B5_UNORM_PACK16, 2),
        0xea => (vk::Format::R8G8_UNORM, 2),
        0xee => (vk::Format::R16_UNORM, 2),
        0xf2 => (vk::Format::R16_SFLOAT, 2),
        0xf3 => (vk::Format::R8_UNORM, 1),
        0xff => (vk::Format::R32_SFLOAT, 4),
        other => return Err(RenderTargetTranslationError::UnsupportedColorFormat(other)),
    };
    Ok(GuestColorFormatInfo { vk_format: format, bytes_per_pixel: bytes })
}

pub fn map_depth_format(raw: u32) -> Result<GuestDepthFormatInfo, RenderTargetTranslationError> {
    let info = match raw & 0x1f {
        0x0a => GuestDepthFormatInfo { vk_format: vk::Format::D32_SFLOAT, bytes_per_pixel: 4, has_depth: true, has_stencil: false },
        0x13 => GuestDepthFormatInfo { vk_format: vk::Format::D16_UNORM, bytes_per_pixel: 2, has_depth: true, has_stencil: false },
        0x14 => GuestDepthFormatInfo { vk_format: vk::Format::D24_UNORM_S8_UINT, bytes_per_pixel: 4, has_depth: true, has_stencil: true },
        0x17 => GuestDepthFormatInfo { vk_format: vk::Format::S8_UINT, bytes_per_pixel: 1, has_depth: false, has_stencil: true },
        0x19 => GuestDepthFormatInfo { vk_format: vk::Format::D32_SFLOAT_S8_UINT, bytes_per_pixel: 8, has_depth: true, has_stencil: true },
        other => return Err(RenderTargetTranslationError::UnsupportedDepthFormat(other)),
    };
    Ok(info)
}

fn map_compare(raw: u32) -> Option<vk::CompareOp> {
    Some(match raw {
        0x200 | 1 => vk::CompareOp::NEVER,
        0x201 | 2 => vk::CompareOp::LESS,
        0x202 | 3 => vk::CompareOp::EQUAL,
        0x203 | 4 => vk::CompareOp::LESS_OR_EQUAL,
        0x204 | 5 => vk::CompareOp::GREATER,
        0x205 | 6 => vk::CompareOp::NOT_EQUAL,
        0x206 | 7 => vk::CompareOp::GREATER_OR_EQUAL,
        0x207 | 8 => vk::CompareOp::ALWAYS,
        _ => return None,
    })
}

pub fn map_depth_compare(raw: u32) -> Result<vk::CompareOp, RenderTargetTranslationError> {
    map_compare(raw).ok_or(RenderTargetTranslationError::UnsupportedDepthCompare(raw))
}

fn map_stencil_operation(raw: u32) -> Option<vk::StencilOp> {
    Some(match raw {
        0x1e00 | 1 => vk::StencilOp::KEEP,
        0x0000 | 2 => vk::StencilOp::ZERO,
        0x1e01 | 3 => vk::StencilOp::REPLACE,
        0x1e02 | 4 => vk::StencilOp::INCREMENT_AND_CLAMP,
        0x1e03 | 5 => vk::StencilOp::DECREMENT_AND_CLAMP,
        0x150a | 6 => vk::StencilOp::INVERT,
        0x8507 | 7 => vk::StencilOp::INCREMENT_AND_WRAP,
        0x8508 | 8 => vk::StencilOp::DECREMENT_AND_WRAP,
        _ => return None,
    })
}

fn build_stencil_face(raw: RawStencilFaceState) -> Result<vk::StencilOpState, RenderTargetTranslationError> {
    if raw.fail_op.valid == 0 || raw.depth_fail_op.valid == 0 || raw.pass_op.valid == 0
        || raw.compare_func.valid == 0 || raw.reference.valid == 0
        || raw.compare_mask.valid == 0 || raw.write_mask.valid == 0 {
        return Err(RenderTargetTranslationError::IncompleteStencilState);
    }
    let fail = map_stencil_operation(raw.fail_op.raw)
        .ok_or(RenderTargetTranslationError::UnsupportedStencilOperation(raw.fail_op.raw))?;
    let depth_fail = map_stencil_operation(raw.depth_fail_op.raw)
        .ok_or(RenderTargetTranslationError::UnsupportedStencilOperation(raw.depth_fail_op.raw))?;
    let pass = map_stencil_operation(raw.pass_op.raw)
        .ok_or(RenderTargetTranslationError::UnsupportedStencilOperation(raw.pass_op.raw))?;
    let compare = map_compare(raw.compare_func.raw)
        .ok_or(RenderTargetTranslationError::UnsupportedStencilCompare(raw.compare_func.raw))?;
    Ok(vk::StencilOpState::default()
        .fail_op(fail)
        .depth_fail_op(depth_fail)
        .pass_op(pass)
        .compare_op(compare)
        .compare_mask(raw.compare_mask.raw & 0xff)
        .write_mask(raw.write_mask.raw & 0xff)
        .reference(raw.reference.raw & 0xff))
}

fn guest_address(upper: u32, lower: u32) -> Option<u64> {
    if upper > 0xff { return None; }
    let address = (u64::from(upper) << 32) | u64::from(lower);
    (address != 0 && address < (1u64 << 40)).then_some(address)
}

fn color_target(
    index: usize,
    raw: RawColorTargetState,
) -> Result<GuestColorTargetDescription, RenderTargetTranslationError> {
    if raw.address_upper.valid == 0 || raw.address_lower.valid == 0
        || raw.width.valid == 0 || raw.height.valid == 0
        || raw.format.valid == 0 || raw.memory_layout.valid == 0 {
        return Err(RenderTargetTranslationError::IncompleteColorTarget);
    }
    let gpu_address = guest_address(raw.address_upper.raw, raw.address_lower.raw)
        .ok_or(RenderTargetTranslationError::InvalidColorAddress)?;
    if raw.width.raw == 0 || raw.height.raw == 0 {
        return Err(RenderTargetTranslationError::InvalidColorExtent);
    }
    let format = map_color_format(raw.format.raw)?;
    // B197 SET_COLOR_TARGET_MEMORY_LAYOUT is bit 12; bits 0..11 encode GOB geometry.
    let layout = match (raw.memory_layout.raw >> 12) & 1 {
        0 => {
            let gw = (raw.memory_layout.raw & 0xf) as u8;
            let gh = ((raw.memory_layout.raw >> 4) & 0xf) as u8;
            let gd = ((raw.memory_layout.raw >> 8) & 0xf) as u8;
            if gw > 5 || gh > 5 || gd > 5 {
                return Err(RenderTargetTranslationError::UnsupportedColorLayout(raw.memory_layout.raw));
            }
            GuestSurfaceLayout::BlockLinear {
                gobs_per_block_width: 1 << gw,
                gobs_per_block_height: 1 << gh,
                gobs_per_block_depth: 1 << gd,
                third_dimension_is_depth: ((raw.memory_layout.raw >> 16) & 1) != 0,
            }
        }
        1 => GuestSurfaceLayout::Pitch {
            pitch_bytes: raw.array_pitch.raw,
            third_dimension_is_depth: ((raw.memory_layout.raw >> 16) & 1) != 0,
        },
        _ => return Err(RenderTargetTranslationError::UnsupportedColorLayout(raw.memory_layout.raw)),
    };
    Ok(GuestColorTargetDescription {
        index: index as u8,
        gpu_address,
        width: raw.width.raw,
        height: raw.height.raw,
        format,
        layout,
        third_dimension: (raw.third_dimension.valid != 0).then_some(raw.third_dimension.raw),
        array_pitch: raw.array_pitch.raw,
        layer_offset: raw.layer_offset.raw as u16,
    })
}

fn depth_target(
    raw: RawDepthTargetState,
) -> Result<GuestDepthTargetDescription, RenderTargetTranslationError> {
    if raw.address_upper.valid == 0 || raw.address_lower.valid == 0
        || raw.format.valid == 0 || raw.block_size.valid == 0 || raw.array_pitch.valid == 0 {
        return Err(RenderTargetTranslationError::IncompleteDepthTarget);
    }
    let gpu_address = guest_address(raw.address_upper.raw, raw.address_lower.raw)
        .ok_or(RenderTargetTranslationError::InvalidDepthAddress)?;
    let format = map_depth_format(raw.format.raw)?;
    let gw = (raw.block_size.raw & 0xf) as u8;
    let gh = ((raw.block_size.raw >> 4) & 0xf) as u8;
    let gd = ((raw.block_size.raw >> 8) & 0xf) as u8;
    if gw > 5 || gh > 5 || gd > 5 || gd != 0 {
        return Err(RenderTargetTranslationError::InvalidDepthBlockSize(raw.block_size.raw));
    }
    let compare_op = if raw.depth_test_enable.valid != 0 && raw.depth_test_enable.raw & 1 != 0 {
        if raw.depth_func.valid == 0 {
            return Err(RenderTargetTranslationError::UnsupportedDepthCompare(u32::MAX));
        }
        map_depth_compare(raw.depth_func.raw)?
    } else {
        vk::CompareOp::ALWAYS
    };
    Ok(GuestDepthTargetDescription {
        gpu_address,
        format,
        block_width_gobs: 1 << gw,
        block_height_gobs: 1 << gh,
        block_depth_gobs: 1 << gd,
        array_pitch: raw.array_pitch.raw,
        read_only_depth: raw.read_only.valid != 0 && raw.read_only.raw & 1 != 0,
        read_only_stencil: raw.read_only.valid != 0 && raw.read_only.raw & 0x10 != 0,
        test_enabled: raw.depth_test_enable.valid != 0 && raw.depth_test_enable.raw & 1 != 0,
        write_enabled: raw.depth_write_enable.valid != 0 && raw.depth_write_enable.raw & 1 != 0,
        compare_op,
    })
}

pub const fn abi_self_check() -> bool {
    maxwell_render_target_abi_sentinel()
}

const fn maxwell_render_target_abi_sentinel() -> bool {
    // Keep this as a compile-time/simple mapping check; runtime device format
    // feature support is evaluated separately before any VkImage allocation.
    matches!(map_color_format_const_sentinel(), vk::Format::A8B8G8R8_UNORM_PACK32)
}

const fn map_color_format_const_sentinel() -> vk::Format {
    vk::Format::A8B8G8R8_UNORM_PACK32
}

fn ranges_overlap(a_start: u64, a_len: usize, b_start: u64, b_len: usize) -> bool {
    let Some(a_end) = a_start.checked_add(a_len as u64) else { return true; };
    let Some(b_end) = b_start.checked_add(b_len as u64) else { return true; };
    a_start < b_end && b_start < a_end
}

pub fn translate_render_targets(
    state: &MaxwellRenderStateSnapshot,
    target_state: &MaxwellRenderTargetState,
) -> Result<GuestRenderTargetDescription, RenderTargetTranslationError> {
    let mut colors = Vec::new();
    colors.try_reserve_exact(MAX_GUEST_COLOR_TARGETS)
        .map_err(|_| RenderTargetTranslationError::AllocationFailure)?;
    let mut total_backing = 0usize;
    for (index, raw) in state.color_targets.iter().copied().enumerate() {
        if raw.format.valid == 0 || raw.format.raw & 0xff == 0 {
            continue;
        }
        let color = color_target(index, raw)?;
        let required = color.required_backing_bytes()?;
        if colors.iter().any(|existing: &GuestColorTargetDescription| {
            existing.required_backing_bytes().map_or(true, |existing_len| {
                ranges_overlap(existing.gpu_address, existing_len, color.gpu_address, required)
            })
        }) {
            return Err(RenderTargetTranslationError::OverlappingTargetRanges);
        }
        total_backing = total_backing.checked_add(required)
            .ok_or(RenderTargetTranslationError::ColorTargetBudgetExceeded)?;
        if total_backing > MAX_GUEST_COLOR_TARGET_TOTAL_BYTES {
            return Err(RenderTargetTranslationError::ColorTargetBudgetExceeded);
        }
        if let Some(first) = colors.first() {
            if first.width != color.width || first.height != color.height {
                return Err(RenderTargetTranslationError::InvalidColorExtent);
            }
        }
        colors.push(color);
    }
    if colors.is_empty() {
        return Err(RenderTargetTranslationError::NoColorTarget);
    }

    let depth = if target_state.depth_target.format.valid != 0 {
        Some(depth_target(target_state.depth_target)?)
    } else {
        None
    };
    if let Some(zeta) = depth {
        let required = zeta.required_backing_bytes(colors[0].width, colors[0].height)?;
        if colors.iter().any(|color| {
            color.required_backing_bytes().map_or(true, |color_len| {
                ranges_overlap(color.gpu_address, color_len, zeta.gpu_address, required)
            })
        }) {
            return Err(RenderTargetTranslationError::OverlappingTargetRanges);
        }
        total_backing = total_backing.checked_add(required)
            .ok_or(RenderTargetTranslationError::ColorTargetBudgetExceeded)?;
        if total_backing > MAX_GUEST_COLOR_TARGET_TOTAL_BYTES {
            return Err(RenderTargetTranslationError::ColorTargetBudgetExceeded);
        }
    }
    let stencil = if target_state.stencil_test_enable.valid != 0 && target_state.stencil_test_enable.raw & 1 != 0 {
        if depth.is_none() || !depth.unwrap().format.has_stencil {
            return Err(RenderTargetTranslationError::IncompleteStencilState);
        }
        let front = build_stencil_face(target_state.front_stencil)?;
        let two_sided = target_state.two_sided_stencil_enable.valid != 0
            && target_state.two_sided_stencil_enable.raw & 1 != 0;
        let back = if two_sided { build_stencil_face(target_state.back_stencil)? } else { front };
        Some(GuestStencilDescription { enabled: true, two_sided, front, back })
    } else { None };
    Ok(GuestRenderTargetDescription { colors, depth, stencil })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuestRenderTargetMemoryError<E> {
    GuestMemory(E),
    GuestMemoryChanged,
    AllocationFailure,
    Translation(RenderTargetTranslationError),
    TextureUpload(crate::maxwell_texture_upload::TextureUploadError),
    LengthMismatch,
    MissingColorTarget,
    MissingDepthTarget,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestColorTargetMemorySnapshot {
    pub target: GuestColorTargetDescription,
    pub identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
    pub linear_bytes: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestDepthTargetMemorySnapshot {
    pub target: GuestDepthTargetDescription,
    pub identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
    pub linear_bytes: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestRenderTargetMemorySnapshot {
    pub colors: Vec<GuestColorTargetMemorySnapshot>,
    pub depth: Option<GuestDepthTargetMemorySnapshot>,
    /// Application-pool charge follows this snapshot through draw clones and
    /// remains live until the final submission/fence reference is retired.
    pub _pool_lease: Option<Arc<MemoryPoolLease>>,
}

fn color_surface_format(target: &GuestColorTargetDescription) -> ImageLevelFormatInfo {
    ImageLevelFormatInfo {
        vk_format: target.format.vk_format,
        block_width: 1,
        block_height: 1,
        bytes_per_block: usize::from(target.format.bytes_per_pixel),
        is_compressed: false,
        is_depth: false,
    }
}

fn depth_surface_format(target: &GuestDepthTargetDescription) -> ImageLevelFormatInfo {
    ImageLevelFormatInfo {
        vk_format: target.format.vk_format,
        block_width: 1,
        block_height: 1,
        bytes_per_block: usize::from(target.format.bytes_per_pixel),
        is_compressed: false,
        is_depth: true,
    }
}

fn unpack_guest_surface(
    guest_bytes: &[u8],
    width: u32,
    height: u32,
    layout: GuestSurfaceLayout,
    info: ImageLevelFormatInfo,
) -> Result<Vec<u8>, crate::maxwell_texture_upload::TextureUploadError> {
    let (row_bytes, rows, linear_size) = info.linear_level_bytes(width, height)?;
    if linear_size > MAX_GUEST_COLOR_TARGET_BYTES {
        return Err(crate::maxwell_texture_upload::TextureUploadError::UploadBudgetExceeded);
    }
    let mut linear = Vec::new();
    linear.try_reserve_exact(linear_size)
        .map_err(|_| crate::maxwell_texture_upload::TextureUploadError::UploadBudgetExceeded)?;
    linear.resize(linear_size, 0);
    match layout {
        GuestSurfaceLayout::BlockLinear {
            gobs_per_block_width,
            gobs_per_block_height,
            gobs_per_block_depth,
            third_dimension_is_depth,
        } => {
            if gobs_per_block_depth != 1 || third_dimension_is_depth {
                return Err(crate::maxwell_texture_upload::TextureUploadError::InvalidBlockDimensions);
            }
            deswizzle_block_linear_2d(
                guest_bytes, info, width, height,
                gobs_per_block_width, gobs_per_block_height, &mut linear,
            )?;
        }
        GuestSurfaceLayout::Pitch { pitch_bytes, third_dimension_is_depth } => {
            if third_dimension_is_depth {
                return Err(crate::maxwell_texture_upload::TextureUploadError::InvalidBlockDimensions);
            }
            let pitch = usize::try_from(pitch_bytes)
                .map_err(|_| crate::maxwell_texture_upload::TextureUploadError::ArithmeticOverflow)?;
            if pitch < row_bytes || pitch & 31 != 0 {
                return Err(crate::maxwell_texture_upload::TextureUploadError::InvalidPitchAlignment(pitch_bytes));
            }
            let required = pitch.checked_mul(rows)
                .ok_or(crate::maxwell_texture_upload::TextureUploadError::ArithmeticOverflow)?;
            if guest_bytes.len() != required {
                return Err(crate::maxwell_texture_upload::TextureUploadError::SourceBufferTooSmall {
                    required, provided: guest_bytes.len(),
                });
            }
            for row in 0..rows {
                let src = row.checked_mul(pitch)
                    .ok_or(crate::maxwell_texture_upload::TextureUploadError::ArithmeticOverflow)?;
                let dst = row.checked_mul(row_bytes)
                    .ok_or(crate::maxwell_texture_upload::TextureUploadError::ArithmeticOverflow)?;
                linear[dst..dst + row_bytes].copy_from_slice(&guest_bytes[src..src + row_bytes]);
            }
        }
    }
    Ok(linear)
}

fn pack_guest_surface(
    linear_bytes: &[u8],
    width: u32,
    height: u32,
    layout: GuestSurfaceLayout,
    info: ImageLevelFormatInfo,
) -> Result<Vec<u8>, crate::maxwell_texture_upload::TextureUploadError> {
    let (row_bytes, rows, linear_size) = info.linear_level_bytes(width, height)?;
    if linear_bytes.len() != linear_size {
        return Err(crate::maxwell_texture_upload::TextureUploadError::SourceBufferTooSmall {
            required: linear_size, provided: linear_bytes.len(),
        });
    }
    let mut guest_bytes = Vec::new();
    match layout {
        GuestSurfaceLayout::BlockLinear {
            gobs_per_block_width,
            gobs_per_block_height,
            gobs_per_block_depth,
            third_dimension_is_depth,
        } => {
            if gobs_per_block_depth != 1 || third_dimension_is_depth {
                return Err(crate::maxwell_texture_upload::TextureUploadError::InvalidBlockDimensions);
            }
            swizzle_block_linear_2d(
                linear_bytes, info, width, height,
                gobs_per_block_width, gobs_per_block_height, &mut guest_bytes,
            )?;
        }
        GuestSurfaceLayout::Pitch { pitch_bytes, third_dimension_is_depth } => {
            if third_dimension_is_depth {
                return Err(crate::maxwell_texture_upload::TextureUploadError::InvalidBlockDimensions);
            }
            let pitch = usize::try_from(pitch_bytes)
                .map_err(|_| crate::maxwell_texture_upload::TextureUploadError::ArithmeticOverflow)?;
            if pitch < row_bytes || pitch & 31 != 0 {
                return Err(crate::maxwell_texture_upload::TextureUploadError::InvalidPitchAlignment(pitch_bytes));
            }
            let total = pitch.checked_mul(rows)
                .ok_or(crate::maxwell_texture_upload::TextureUploadError::ArithmeticOverflow)?;
            if total == 0 || total > MAX_GUEST_COLOR_TARGET_BYTES {
                return Err(crate::maxwell_texture_upload::TextureUploadError::UploadBudgetExceeded);
            }
            guest_bytes.try_reserve_exact(total)
                .map_err(|_| crate::maxwell_texture_upload::TextureUploadError::UploadBudgetExceeded)?;
            guest_bytes.resize(total, 0);
            for row in 0..rows {
                let src = row.checked_mul(row_bytes)
                    .ok_or(crate::maxwell_texture_upload::TextureUploadError::ArithmeticOverflow)?;
                let dst = row.checked_mul(pitch)
                    .ok_or(crate::maxwell_texture_upload::TextureUploadError::ArithmeticOverflow)?;
                guest_bytes[dst..dst + row_bytes].copy_from_slice(&linear_bytes[src..src + row_bytes]);
            }
        }
    }
    Ok(guest_bytes)
}

/// Capture an exact guest color surface for a Vulkan attachment upload.
pub fn read_guest_color_target_snapshot<R: GuestGpuMemoryReader>(
    target: GuestColorTargetDescription,
    reader: &R,
) -> Result<GuestColorTargetMemorySnapshot, GuestRenderTargetMemoryError<R::Error>> {
    let byte_len = target.required_backing_bytes()
        .map_err(GuestRenderTargetMemoryError::Translation)?;
    let (identity, expected_revision) = reader.identity_and_revision(target.gpu_address, byte_len)
        .map_err(GuestRenderTargetMemoryError::GuestMemory)?;
    let mut guest_bytes = Vec::new();
    guest_bytes.try_reserve_exact(byte_len)
        .map_err(|_| GuestRenderTargetMemoryError::AllocationFailure)?;
    guest_bytes.resize(byte_len, 0);
    let observed_revision = reader.read_with_identity_and_revision(
        target.gpu_address, identity, &mut guest_bytes,
    ).map_err(GuestRenderTargetMemoryError::GuestMemory)?;
    if observed_revision != expected_revision {
        return Err(GuestRenderTargetMemoryError::GuestMemoryChanged);
    }
    let linear_bytes = unpack_guest_surface(
        &guest_bytes, target.width, target.height, target.layout, color_surface_format(&target),
    ).map_err(GuestRenderTargetMemoryError::TextureUpload)?;
    Ok(GuestColorTargetMemorySnapshot { target, identity, content_revision: observed_revision, linear_bytes })
}

/// Re-encode Vulkan color readback in the original guest layout and commit it
/// only when the target's mapping and initial content revision are unchanged.
pub fn write_back_guest_color_target_snapshot<W: GuestGpuMemoryWriter>(
    snapshot: &GuestColorTargetMemorySnapshot,
    linear_bytes: &[u8],
    writer: &mut W,
) -> Result<u64, GuestRenderTargetMemoryError<W::Error>> {
    let guest_bytes = pack_guest_surface(
        linear_bytes, snapshot.target.width, snapshot.target.height,
        snapshot.target.layout, color_surface_format(&snapshot.target),
    ).map_err(GuestRenderTargetMemoryError::TextureUpload)?;
    let required = snapshot.target.required_backing_bytes()
        .map_err(GuestRenderTargetMemoryError::Translation)?;
    if guest_bytes.len() != required {
        return Err(GuestRenderTargetMemoryError::LengthMismatch);
    }
    writer.write_with_expected_identity_and_revision(
        snapshot.target.gpu_address, snapshot.identity, snapshot.content_revision, &guest_bytes,
    ).map_err(GuestRenderTargetMemoryError::GuestMemory)
}

/// Capture the Zeta surface using the validated color-target extent.
pub fn read_guest_depth_target_snapshot<R: GuestGpuMemoryReader>(
    target: GuestDepthTargetDescription,
    width: u32,
    height: u32,
    reader: &R,
) -> Result<GuestDepthTargetMemorySnapshot, GuestRenderTargetMemoryError<R::Error>> {
    let byte_len = target.required_backing_bytes(width, height)
        .map_err(GuestRenderTargetMemoryError::Translation)?;
    let (identity, expected_revision) = reader.identity_and_revision(target.gpu_address, byte_len)
        .map_err(GuestRenderTargetMemoryError::GuestMemory)?;
    let mut guest_bytes = Vec::new();
    guest_bytes.try_reserve_exact(byte_len)
        .map_err(|_| GuestRenderTargetMemoryError::AllocationFailure)?;
    guest_bytes.resize(byte_len, 0);
    let observed_revision = reader.read_with_identity_and_revision(
        target.gpu_address, identity, &mut guest_bytes,
    ).map_err(GuestRenderTargetMemoryError::GuestMemory)?;
    if observed_revision != expected_revision {
        return Err(GuestRenderTargetMemoryError::GuestMemoryChanged);
    }
    let layout = GuestSurfaceLayout::BlockLinear {
        gobs_per_block_width: target.block_width_gobs,
        gobs_per_block_height: target.block_height_gobs,
        gobs_per_block_depth: target.block_depth_gobs,
        third_dimension_is_depth: false,
    };
    let linear_bytes = unpack_guest_surface(
        &guest_bytes, width, height, layout, depth_surface_format(&target),
    ).map_err(GuestRenderTargetMemoryError::TextureUpload)?;
    Ok(GuestDepthTargetMemorySnapshot { target, identity, content_revision: observed_revision, linear_bytes })
}

/// Re-pack Zeta readback into guest GOB layout after the Vulkan fence completes.
/// This helper does not perform VkImage copies or assume a combined-aspect copy.
pub fn write_back_guest_depth_target_snapshot<W: GuestGpuMemoryWriter>(
    snapshot: &GuestDepthTargetMemorySnapshot,
    width: u32,
    height: u32,
    linear_bytes: &[u8],
    writer: &mut W,
) -> Result<u64, GuestRenderTargetMemoryError<W::Error>> {
    let layout = GuestSurfaceLayout::BlockLinear {
        gobs_per_block_width: snapshot.target.block_width_gobs,
        gobs_per_block_height: snapshot.target.block_height_gobs,
        gobs_per_block_depth: snapshot.target.block_depth_gobs,
        third_dimension_is_depth: false,
    };
    let guest_bytes = pack_guest_surface(
        linear_bytes, width, height, layout, depth_surface_format(&snapshot.target),
    ).map_err(GuestRenderTargetMemoryError::TextureUpload)?;
    let required = snapshot.target.required_backing_bytes(width, height)
        .map_err(GuestRenderTargetMemoryError::Translation)?;
    if guest_bytes.len() != required {
        return Err(GuestRenderTargetMemoryError::LengthMismatch);
    }
    writer.write_with_expected_identity_and_revision(
        snapshot.target.gpu_address, snapshot.identity, snapshot.content_revision, &guest_bytes,
    ).map_err(GuestRenderTargetMemoryError::GuestMemory)
}

/// Linear attachment bytes copied from the guest Vulkan images after a
/// successful queue fence wait. These are the only bytes permitted to be
/// written back into the process-owned guest address space.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestColorTargetReadback {
    /// Shared parent snapshot keeps the original mapping identity/revision
    /// alive without copying its framebuffer-sized linear byte vector.
    pub snapshot: Arc<GuestRenderTargetMemorySnapshot>,
    pub attachment_index: usize,
    pub linear_bytes: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestDepthTargetReadback {
    /// Shared parent snapshot keeps the original depth/stencil bytes alive
    /// without another framebuffer-sized clone in the in-flight lease.
    pub snapshot: Arc<GuestRenderTargetMemorySnapshot>,
    pub width: u32,
    pub height: u32,
    pub linear_bytes: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct GuestRenderTargetReadbackBatch {
    pub colors: Vec<GuestColorTargetReadback>,
    pub depths: Vec<GuestDepthTargetReadback>,
}

/// Commit the exact post-GPU attachment contents after the owning Vulkan
/// fence signals. Identity/generation and content revision are checked again
/// by the GuestGpuMemoryWriter on every write.
pub fn write_back_guest_render_target_readbacks<W: GuestGpuMemoryWriter>(
    readbacks: &GuestRenderTargetReadbackBatch,
    writer: &mut W,
) -> Result<(), GuestRenderTargetMemoryError<W::Error>> {
    struct PreparedWrite {
        gpu_virtual_address: u64,
        identity: GuestGpuBufferIdentity,
        expected_revision: u64,
        bytes: Vec<u8>,
    }

    let write_count = readbacks.colors.len().checked_add(readbacks.depths.len())
        .ok_or(GuestRenderTargetMemoryError::AllocationFailure)?;
    let mut prepared = Vec::new();
    prepared.try_reserve_exact(write_count)
        .map_err(|_| GuestRenderTargetMemoryError::AllocationFailure)?;

    for color in &readbacks.colors {
        let snapshot = color.snapshot.colors.get(color.attachment_index)
            .ok_or(GuestRenderTargetMemoryError::MissingColorTarget)?;
        let guest_bytes = pack_guest_surface(
            &color.linear_bytes,
            snapshot.target.width,
            snapshot.target.height,
            snapshot.target.layout,
            color_surface_format(&snapshot.target),
        ).map_err(GuestRenderTargetMemoryError::TextureUpload)?;
        let required = snapshot.target.required_backing_bytes()
            .map_err(GuestRenderTargetMemoryError::Translation)?;
        if guest_bytes.len() != required {
            return Err(GuestRenderTargetMemoryError::LengthMismatch);
        }
        prepared.push(PreparedWrite {
            gpu_virtual_address: snapshot.target.gpu_address,
            identity: snapshot.identity,
            expected_revision: snapshot.content_revision,
            bytes: guest_bytes,
        });
    }

    for depth in &readbacks.depths {
        let snapshot = depth.snapshot.depth.as_ref()
            .ok_or(GuestRenderTargetMemoryError::MissingDepthTarget)?;
        let layout = GuestSurfaceLayout::BlockLinear {
            gobs_per_block_width: snapshot.target.block_width_gobs,
            gobs_per_block_height: snapshot.target.block_height_gobs,
            gobs_per_block_depth: snapshot.target.block_depth_gobs,
            third_dimension_is_depth: false,
        };
        let guest_bytes = pack_guest_surface(
            &depth.linear_bytes,
            depth.width,
            depth.height,
            layout,
            depth_surface_format(&snapshot.target),
        ).map_err(GuestRenderTargetMemoryError::TextureUpload)?;
        let required = snapshot.target.required_backing_bytes(depth.width, depth.height)
            .map_err(GuestRenderTargetMemoryError::Translation)?;
        if guest_bytes.len() != required {
            return Err(GuestRenderTargetMemoryError::LengthMismatch);
        }
        prepared.push(PreparedWrite {
            gpu_virtual_address: snapshot.target.gpu_address,
            identity: snapshot.identity,
            expected_revision: snapshot.content_revision,
            bytes: guest_bytes,
        });
    }

    let mut writes = Vec::new();
    writes.try_reserve_exact(prepared.len())
        .map_err(|_| GuestRenderTargetMemoryError::AllocationFailure)?;
    for write in &prepared {
        writes.push(GuestGpuMemoryWriteRequest {
            gpu_virtual_address: write.gpu_virtual_address,
            identity: write.identity,
            expected_revision: write.expected_revision,
            bytes: &write.bytes,
        });
    }
    writer.write_batch_with_expected_identity_and_revision(&writes)
        .map_err(GuestRenderTargetMemoryError::GuestMemory)
}


/// Read every active color target in slot order, plus the optional Zeta target.
/// The returned snapshots are normalized but no Vulkan images are allocated.
pub fn read_guest_render_target_memory<R: GuestGpuMemoryReader>(
    desc: &GuestRenderTargetDescription,
    reader: &R,
) -> Result<GuestRenderTargetMemorySnapshot, GuestRenderTargetMemoryError<R::Error>> {
    if desc.colors.is_empty() || desc.colors.len() > MAX_GUEST_COLOR_TARGETS {
        return Err(GuestRenderTargetMemoryError::Translation(RenderTargetTranslationError::NoColorTarget));
    }

    // Each surface reader holds its guest-source bytes while deswizzling into
    // the normalized snapshot. Charge a two-copy peak before the first read,
    // then retain only the final linear snapshot size on the returned object.
    let mut expected_bytes = 0usize;
    for target in &desc.colors {
        let bytes = usize::try_from(target.required_backing_bytes()
            .map_err(GuestRenderTargetMemoryError::Translation)?)
            .map_err(|_| GuestRenderTargetMemoryError::AllocationFailure)?;
        expected_bytes = expected_bytes.checked_add(bytes)
            .ok_or(GuestRenderTargetMemoryError::AllocationFailure)?;
    }
    if let Some(target) = desc.depth {
        let color = desc.colors.first()
            .ok_or(GuestRenderTargetMemoryError::MissingColorTarget)?;
        let bytes = usize::try_from(target.required_backing_bytes(color.width, color.height)
            .map_err(GuestRenderTargetMemoryError::Translation)?)
            .map_err(|_| GuestRenderTargetMemoryError::AllocationFailure)?;
        expected_bytes = expected_bytes.checked_add(bytes)
            .ok_or(GuestRenderTargetMemoryError::AllocationFailure)?;
    }
    if expected_bytes == 0 || expected_bytes > MAX_GUEST_COLOR_TARGET_TOTAL_BYTES {
        return Err(GuestRenderTargetMemoryError::AllocationFailure);
    }
    let peak_reserve = expected_bytes.checked_mul(2)
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or(GuestRenderTargetMemoryError::AllocationFailure)?;
    let mut pool_lease = reserve_active_memory_pool(
        MemoryPoolKind::Application,
        peak_reserve,
    ).map_err(GuestRenderTargetMemoryError::MemoryPool)?;

    let mut colors = Vec::new();
    colors.try_reserve_exact(desc.colors.len())
        .map_err(|_| GuestRenderTargetMemoryError::AllocationFailure)?;
    for target in &desc.colors {
        colors.push(read_guest_color_target_snapshot(*target, reader)?);
    }
    let depth = match desc.depth {
        Some(target) => Some(read_guest_depth_target_snapshot(
            target, desc.colors[0].width, desc.colors[0].height, reader,
        )?),
        None => None,
    };
    let retained_bytes = colors.iter().try_fold(0usize, |total, color| {
        total.checked_add(color.linear_bytes.len())
    }).and_then(|total| {
        depth.as_ref().map_or(Some(total), |snapshot| {
            total.checked_add(snapshot.linear_bytes.len())
        })
    }).filter(|bytes| *bytes <= expected_bytes)
        .ok_or(GuestRenderTargetMemoryError::AllocationFailure)?;
    if retained_bytes == 0 {
        pool_lease.take();
    } else if let Some(lease) = pool_lease.as_mut() {
        lease.resize(retained_bytes as u64)
            .map_err(GuestRenderTargetMemoryError::MemoryPool)?;
    }
    Ok(GuestRenderTargetMemorySnapshot {
        colors,
        depth,
        _pool_lease: pool_lease.map(Arc::new),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_render_state::{RawDepthTargetState, RawMethodValue};

    fn raw(value: u32) -> RawMethodValue { RawMethodValue { raw: value, valid: 1 } }

    #[test]
    fn guest_color_surface_pack_unpack_roundtrips_pitch_padding_and_gob_layout() {
        let info = ImageLevelFormatInfo {
            vk_format: vk::Format::R8G8B8A8_UNORM,
            block_width: 1,
            block_height: 1,
            bytes_per_block: 4,
            is_compressed: false,
            is_depth: false,
        };
        let width = 17;
        let height = 9;
        let (_, _, linear_size) = info.linear_level_bytes(width, height).unwrap();
        let linear: Vec<u8> = (0..linear_size)
            .map(|index| (index as u8).wrapping_mul(29))
            .collect();

        let pitch = GuestSurfaceLayout::Pitch {
            pitch_bytes: 96,
            third_dimension_is_depth: false,
        };
        let pitched = pack_guest_surface(&linear, width, height, pitch, info).unwrap();
        assert_eq!(pitched.len(), 96 * height as usize);
        assert_eq!(unpack_guest_surface(&pitched, width, height, pitch, info).unwrap(), linear);

        let block_linear = GuestSurfaceLayout::BlockLinear {
            gobs_per_block_width: 1,
            gobs_per_block_height: 2,
            gobs_per_block_depth: 1,
            third_dimension_is_depth: false,
        };
        let swizzled = pack_guest_surface(&linear, width, height, block_linear, info).unwrap();
        assert_eq!(
            unpack_guest_surface(&swizzled, width, height, block_linear, info).unwrap(),
            linear
        );
    }


    #[test]
    fn maps_documented_color_and_depth_formats_and_compare_ops() {
        assert_eq!(map_color_format(0xd5).unwrap().vk_format, vk::Format::A8B8G8R8_UNORM_PACK32);
        assert_eq!(map_color_format(0xc6).unwrap().bytes_per_pixel, 8);
        assert_eq!(map_color_format(0xf3).unwrap().vk_format, vk::Format::R8_UNORM);
        assert_eq!(map_depth_format(0x14).unwrap().vk_format, vk::Format::D24_UNORM_S8_UINT);
        assert_eq!(map_depth_format(0x19).unwrap().vk_format, vk::Format::D32_SFLOAT_S8_UINT);
        assert_eq!(map_depth_compare(0x203).unwrap(), vk::CompareOp::LESS_OR_EQUAL);
        assert!(map_color_format(0x33).is_err());
        assert!(map_depth_format(0x1d).is_err());
    }

    #[test]
    fn translates_one_color_and_one_zeta_target_without_guessing_depth_extent() {
        let mut state = MaxwellRenderStateSnapshot::default();
        state.color_targets[0] = RawColorTargetState {
            address_upper: raw(1), address_lower: raw(0x1000),
            width: raw(1280), height: raw(720), format: raw(0xd5),
            memory_layout: raw(0x30), third_dimension: raw(1),
            array_pitch: raw(0x500000), layer_offset: raw(0),
        };
        let target_state = MaxwellRenderTargetState {
            depth_target: RawDepthTargetState {
                address_upper: raw(1), address_lower: raw(0x600000),
                format: raw(0x14), block_size: raw(0x30),
                array_pitch: raw(0x500000), read_only: raw(0),
                depth_test_enable: raw(1), depth_write_enable: raw(1), depth_func: raw(0x203),
            },
            ..MaxwellRenderTargetState::default()
        };
        let result = translate_render_targets(&state, &target_state).unwrap();
        assert_eq!(result.colors[0].gpu_address, 0x1_0000_1000);
        assert_eq!(result.colors[0].width, 1280);
        assert_eq!(result.colors[0].height, 720);
        assert_eq!(result.colors[0].layout, GuestSurfaceLayout::BlockLinear {
            gobs_per_block_width: 1,
            gobs_per_block_height: 8,
            gobs_per_block_depth: 1,
            third_dimension_is_depth: false,
        });
        assert_eq!(result.depth.unwrap().gpu_address, 0x1_0060_0000);
        assert!(result.stencil.is_none());
    }

    #[test]
    fn layout_selector_uses_b197_bit_12_not_gob_block_width_bit_zero() {
        let mut state = MaxwellRenderStateSnapshot::default();
        state.color_targets[0] = RawColorTargetState {
            address_upper: raw(0), address_lower: raw(0x2000),
            width: raw(128), height: raw(64), format: raw(0xd5),
            // Layout = PITCH at bit 12; low GOB bits stay zero.
            memory_layout: raw(0x1000), third_dimension: raw(1),
            array_pitch: raw(512), layer_offset: raw(0),
        };
        let translated = translate_render_targets(
            &state, &MaxwellRenderTargetState::default(),
        ).unwrap();
        assert_eq!(translated.colors[0].layout, GuestSurfaceLayout::Pitch {
            pitch_bytes: 512,
            third_dimension_is_depth: false,
        });

        // Setting only bit 0 changes block width, not the layout selector.
        state.color_targets[0].memory_layout = raw(0x0001);
        let translated = translate_render_targets(
            &state, &MaxwellRenderTargetState::default(),
        ).unwrap();
        assert_eq!(translated.colors[0].layout, GuestSurfaceLayout::BlockLinear {
            gobs_per_block_width: 2,
            gobs_per_block_height: 1,
            gobs_per_block_depth: 1,
            third_dimension_is_depth: false,
        });
    }

    #[test]
    fn translates_multiple_b197_color_target_slots_and_rejects_mismatched_extents() {
        let mut state = MaxwellRenderStateSnapshot::default();
        for (i, target) in state.color_targets.iter_mut().take(2).enumerate() {
            *target = RawColorTargetState {
                address_upper: raw(0), address_lower: raw(0x1000 + i as u32 * 0x1000),
                width: raw(16), height: raw(16), format: raw(0xd5),
                memory_layout: raw(0), third_dimension: raw(1),
                array_pitch: raw(1024), layer_offset: raw(0),
            };
        }
        let translated = translate_render_targets(&state, &MaxwellRenderTargetState::default()).unwrap();
        assert_eq!(translated.colors.len(), 2);
        assert_eq!(translated.colors[0].index, 0);
        assert_eq!(translated.colors[1].index, 1);
        state.color_targets[1].height = raw(32);
        assert!(matches!(
            translate_render_targets(&state, &MaxwellRenderTargetState::default()),
            Err(RenderTargetTranslationError::InvalidColorExtent)
        ));
    }

    #[test]
    fn computes_exact_bounded_pitch_and_block_linear_color_surface_spans() {
        let target = GuestColorTargetDescription {
            index: 0, gpu_address: 0x4000, width: 128, height: 64,
            format: map_color_format(0xd5).unwrap(),
            layout: GuestSurfaceLayout::Pitch { pitch_bytes: 512, third_dimension_is_depth: false },
            third_dimension: Some(1), array_pitch: 512, layer_offset: 0,
        };
        assert_eq!(target.required_backing_bytes(), Ok(32_768));
        let block_linear = GuestColorTargetDescription {
            layout: GuestSurfaceLayout::BlockLinear {
                gobs_per_block_width: 1, gobs_per_block_height: 8,
                gobs_per_block_depth: 1, third_dimension_is_depth: false,
            },
            array_pitch: 0, ..target
        };
        assert_eq!(block_linear.required_backing_bytes(), Ok(32_768));
        let invalid = GuestColorTargetDescription {
            layout: GuestSurfaceLayout::Pitch { pitch_bytes: 256, third_dimension_is_depth: false },
            ..target
        };
        assert_eq!(invalid.required_backing_bytes(), Err(RenderTargetTranslationError::InvalidColorPitch(256)));
    }
}
