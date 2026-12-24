//! Android Vulkan instance, surface, device and bounded frame path owned by Rust.
//!
//! This module owns the Android surface swapchain, Ash buffer-memory backend,
//! one-frame command/fence/semaphore resources and a FIFO clear-only acquire,
//! record, submit and present loop. Guest Maxwell/NVN command execution and
//! game rendering are still separate, unimplemented integration layers.

use ash::vk;

/// Pixel output read from a guest render target after its Vulkan submission fence.
#[derive(Clone, Debug)]
pub struct GuestRenderTargetReadback {
    /// Active guest color-target readbacks in the captured target-list order.
    pub color_outputs: Vec<Vec<u8>>,
    pub depth_bytes: Option<Vec<u8>>,
}

pub fn queue_supports_graphics_compute_present(
    flags: vk::QueueFlags,
    supports_present: bool,
) -> bool {
    flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
        && supports_present
}

/// Selects a supported 8-bit UNORM surface format, preferring BGRA.
///
/// If the implementation reports the single-format UNDEFINED sentinel, the
/// caller may choose a concrete format in the advertised color space.
pub fn select_surface_format(
    formats: &[vk::SurfaceFormatKHR],
) -> Option<vk::SurfaceFormatKHR> {
    if formats.is_empty() {
        return None;
    }
    if formats.len() == 1 && formats[0].format == vk::Format::UNDEFINED {
        return Some(vk::SurfaceFormatKHR {
            format: vk::Format::B8G8R8A8_UNORM,
            color_space: formats[0].color_space,
        });
    }

    let preferred_color_space = vk::ColorSpaceKHR::SRGB_NONLINEAR;
    for format in [vk::Format::B8G8R8A8_UNORM, vk::Format::R8G8B8A8_UNORM] {
        if let Some(choice) = formats.iter().copied().find(|candidate| {
            candidate.format == format && candidate.color_space == preferred_color_space
        }) {
            return Some(choice);
        }
    }
    formats.first().copied()
}

/// Resolves the surface extent using the fixed current extent or a clamped
/// requested window size when the surface leaves the extent variable.
pub fn select_surface_extent(
    current: vk::Extent2D,
    minimum: vk::Extent2D,
    maximum: vk::Extent2D,
    requested_width: u32,
    requested_height: u32,
) -> Option<vk::Extent2D> {
    if requested_width == 0 || requested_height == 0 {
        return None;
    }
    if current.width != u32::MAX && current.height != u32::MAX {
        if current.width == 0 || current.height == 0 {
            return None;
        }
        return Some(current);
    }
    if minimum.width > maximum.width || minimum.height > maximum.height {
        return None;
    }
    let width = requested_width.clamp(minimum.width, maximum.width);
    let height = requested_height.clamp(minimum.height, maximum.height);
    if width == 0 || height == 0 {
        return None;
    }
    Some(vk::Extent2D { width, height })
}

/// Uses minImageCount + 1 while respecting a nonzero surface maximum.
pub fn choose_swapchain_image_count(minimum: u32, maximum: u32) -> Option<u32> {
    let preferred = minimum.checked_add(1)?;
    if maximum != 0 && maximum < minimum {
        return None;
    }
    Some(if maximum == 0 {
        preferred
    } else {
        preferred.min(maximum)
    })
}

pub fn choose_composite_alpha(
    supported: vk::CompositeAlphaFlagsKHR,
) -> Option<vk::CompositeAlphaFlagsKHR> {
    [
        vk::CompositeAlphaFlagsKHR::OPAQUE,
        vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
        vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
        vk::CompositeAlphaFlagsKHR::INHERIT,
    ]
    .into_iter()
    .find(|candidate| supported.contains(*candidate))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SwapchainInfo {
    pub format: vk::Format,
    pub color_space: vk::ColorSpaceKHR,
    pub extent: vk::Extent2D,
    pub image_count: u32,
    pub present_mode: vk::PresentModeKHR,
}

/// Outcome of a real acquire -> render-pass -> submit -> present cycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SwapchainPresentStatus {
    Presented,
    Suboptimal,
    OutOfDate,
}

/// Result of a tracked frame cycle; `submitted` is true iff `vkQueueSubmit`
/// succeeded with `in_flight_fence` attached.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SwapchainPresentOutcome {
    pub status: SwapchainPresentStatus,
    pub submitted: bool,
}

/// Error from a tracked frame cycle; `submitted` tells callers whether the
/// GPU already accepted the frame command buffer before presentation failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SwapchainPresentError {
    pub error: vk::Result,
    pub submitted: bool,
}

pub fn abi_self_check() -> bool {
    queue_supports_graphics_compute_present(
        vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
        true,
    ) && !queue_supports_graphics_compute_present(vk::QueueFlags::GRAPHICS, true)
        && !queue_supports_graphics_compute_present(
            vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
            false,
        )
        && choose_swapchain_image_count(2, 3) == Some(3)
        && choose_swapchain_image_count(2, 2) == Some(2)
        && choose_swapchain_image_count(0, 0) == Some(1)
        && choose_swapchain_image_count(u32::MAX, 0).is_none()
        && select_surface_extent(
            vk::Extent2D { width: u32::MAX, height: u32::MAX },
            vk::Extent2D { width: 100, height: 50 },
            vk::Extent2D { width: 1000, height: 800 },
            1600,
            900,
        ) == Some(vk::Extent2D { width: 1000, height: 800 })
        && select_surface_extent(
            vk::Extent2D { width: 640, height: 480 },
            vk::Extent2D { width: 100, height: 50 },
            vk::Extent2D { width: 1000, height: 800 },
            800,
            600,
        ) == Some(vk::Extent2D { width: 640, height: 480 })
        && select_surface_extent(
            vk::Extent2D { width: u32::MAX, height: u32::MAX },
            vk::Extent2D { width: 0, height: 0 },
            vk::Extent2D { width: 1000, height: 800 },
            0,
            600,
        ).is_none()
        && choose_composite_alpha(
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED | vk::CompositeAlphaFlagsKHR::INHERIT,
        ) == Some(vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED)
}

#[cfg(target_os = "android")]
mod android {
    use super::{
        choose_composite_alpha, choose_swapchain_image_count,
        queue_supports_graphics_compute_present, select_surface_extent,
        select_surface_format, SwapchainInfo,
    };
    use crate::ash_vulkan_memory::{
        create_ash_vulkan_tegra_gpu_memory_manager,
        AshVulkanBufferMemoryBackend, AshVulkanMemoryError,
    };
    use crate::maxwell_vulkan_graphics_pipeline::{
        GraphicsDeviceLimits, StagedGraphicsDrawBatch, VulkanGraphicsDrawExecutor,
        VulkanGraphicsExecutorError,
    };
    use crate::maxwell_texture_upload::{
        OwnedDepthStencilTarget, OwnedGuestColorTarget,
        TextureDeviceCapabilities, TextureUploadError, VulkanTextureCache,
    };
    use crate::maxwell_render_target::{
        GuestColorTargetDescription, GuestDepthFormatInfo, GuestDepthTargetDescription,
        GuestRenderTargetMemorySnapshot,
    };
    use crate::tegra_gpu_memory::TegraGpuMemoryManager;
    use super::GuestRenderTargetReadback;
    use ash::{vk, Device, Entry, Instance};
    use core::ffi::c_void;
    use std::ffi::CStr;
    use std::marker::PhantomData;
    use std::ops::Deref;
    use std::ptr::NonNull;
    use std::sync::Arc;

    #[derive(Debug)]
    pub enum VulkanAndroidBootstrapError {
        Vulkan(vk::Result),
        MissingInstanceExtension(&'static str),
        NoCompatiblePhysicalDevice,
        MemoryBackend(AshVulkanMemoryError),
        NoSurfaceFormats,
        NoFifoPresentMode,
        NoColorAttachmentUsage,
        InvalidWindowExtent,
        NoCompositeAlphaMode,
    }

    impl From<vk::Result> for VulkanAndroidBootstrapError {
        fn from(error: vk::Result) -> Self {
            Self::Vulkan(error)
        }
    }

    fn has_extension(properties: &[vk::ExtensionProperties], name: &CStr) -> bool {
        properties.iter().any(|property| unsafe {
            CStr::from_ptr(property.extension_name.as_ptr()) == name
        })
    }

    struct PartialVulkan {
        instance: Option<Instance>,
        surface_loader: Option<ash::khr::surface::Instance>,
        surface: Option<vk::SurfaceKHR>,
        device: Option<Arc<Device>>,
    }

    impl PartialVulkan {
        fn new() -> Self {
            Self {
                instance: None,
                surface_loader: None,
                surface: None,
                device: None,
            }
        }
    }

    impl Drop for PartialVulkan {
        fn drop(&mut self) {
            unsafe {
                if let Some(device) = self.device.as_ref() {
                    let _ = device.device_wait_idle();
                    device.destroy_device(None);
                }
                if let (Some(loader), Some(surface)) =
                    (self.surface_loader.as_ref(), self.surface.take())
                {
                    loader.destroy_surface(surface, None);
                }
                if let Some(instance) = self.instance.as_ref() {
                    instance.destroy_instance(None);
                }
            }
        }
    }

    struct PhysicalDeviceChoice {
        physical_device: vk::PhysicalDevice,
        graphics_family: u32,
        present_family: u32,
        properties: vk::PhysicalDeviceProperties,
    }

    fn choose_physical_device(
        instance: &Instance,
        surface_loader: &ash::khr::surface::Instance,
        surface: vk::SurfaceKHR,
    ) -> Result<PhysicalDeviceChoice, VulkanAndroidBootstrapError> {
        let devices = unsafe { instance.enumerate_physical_devices()? };
        let mut best: Option<(u32, PhysicalDeviceChoice)> = None;

        for physical_device in devices {
            let properties =
                unsafe { instance.get_physical_device_properties(physical_device) };
            // This backend uses core Vulkan 1.1 requirements2 entry points.
            // Do not select a 1.0 physical device just because the instance
            // requested a 1.1 API version.
            if properties.api_version < vk::API_VERSION_1_1 {
                continue;
            }

            let extensions =
                unsafe { instance.enumerate_device_extension_properties(physical_device)? };
            if !has_extension(&extensions, ash::khr::swapchain::NAME) {
                continue;
            }

            let families =
                unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
            let mut graphics_family = None;
            let mut present_family = None;

            for (index, family) in families.iter().enumerate() {
                if family.queue_count == 0 {
                    continue;
                }
                let index = index as u32;
                let present = unsafe {
                    surface_loader.get_physical_device_surface_support(
                        physical_device,
                        index,
                        surface,
                    )?
                };

                if queue_supports_graphics_compute_present(family.queue_flags, present) {
                    graphics_family = Some(index);
                    present_family = Some(index);
                    break;
                }
                if present && present_family.is_none() {
                    present_family = Some(index);
                }
                if family.queue_flags.contains(
                    vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
                ) && graphics_family.is_none()
                {
                    graphics_family = Some(index);
                }
            }

            let (Some(graphics_family), Some(present_family)) =
                (graphics_family, present_family)
            else {
                continue;
            };

            // Prefer integrated GPUs for this Android handheld target, but keep
            // other Vulkan-capable device types eligible as a fallback.
            let score = match properties.device_type {
                vk::PhysicalDeviceType::INTEGRATED_GPU => 4,
                vk::PhysicalDeviceType::DISCRETE_GPU => 3,
                vk::PhysicalDeviceType::VIRTUAL_GPU => 2,
                _ => 1,
            };
            let choice = PhysicalDeviceChoice {
                physical_device,
                graphics_family,
                present_family,
                properties,
            };
            if best.as_ref().map_or(true, |(best_score, _)| score > *best_score) {
                best = Some((score, choice));
            }
        }

        best.map(|(_, choice)| choice)
            .ok_or(VulkanAndroidBootstrapError::NoCompatiblePhysicalDevice)
    }

    struct AndroidVulkanSwapchain {
        device: Arc<Device>,
        loader: ash::khr::swapchain::Device,
        handle: vk::SwapchainKHR,
        images: Vec<vk::Image>,
        image_views: Vec<vk::ImageView>,
        render_pass: vk::RenderPass,
        framebuffers: Vec<vk::Framebuffer>,
        // One render-finished semaphore per swapchain image. Reacquiring an
        // image guarantees its previous presentation wait has consumed it.
        render_finished_semaphores: Vec<vk::Semaphore>,
        supports_transfer_dst: bool,
        info: SwapchainInfo,
    }

    impl Drop for AndroidVulkanSwapchain {
        fn drop(&mut self) {
            unsafe {
                for semaphore in self.render_finished_semaphores.drain(..) {
                    self.device.destroy_semaphore(semaphore, None);
                }
                for framebuffer in self.framebuffers.drain(..) {
                    self.device.destroy_framebuffer(framebuffer, None);
                }
                self.device.destroy_render_pass(self.render_pass, None);
                for view in self.image_views.drain(..) {
                    self.device.destroy_image_view(view, None);
                }
                self.loader.destroy_swapchain(self.handle, None);
            }
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct GuestDepthStorageKey {
        gpu_address: u64,
        format: GuestDepthFormatInfo,
        block_width_gobs: u8,
        block_height_gobs: u8,
        block_depth_gobs: u8,
        array_pitch: u32,
    }

    impl From<GuestDepthTargetDescription> for GuestDepthStorageKey {
        fn from(target: GuestDepthTargetDescription) -> Self {
            Self {
                gpu_address: target.gpu_address,
                format: target.format,
                block_width_gobs: target.block_width_gobs,
                block_height_gobs: target.block_height_gobs,
                block_depth_gobs: target.block_depth_gobs,
                array_pitch: target.array_pitch,
            }
        }
    }

    const MAX_CACHED_GUEST_TARGET_SETS: usize = 4;
    const MAX_CACHED_GUEST_TARGET_TRANSFER_BYTES: u64 = 32 * 1024 * 1024;

    struct GuestTargetFrameResources {
        device: Arc<Device>,
        colors: Vec<OwnedGuestColorTarget>,
        color_targets: Vec<GuestColorTargetDescription>,
        /// Vulkan color formats indexed by Maxwell RT location, retaining holes.
        color_formats: Vec<vk::Format>,
        color_offsets: Vec<usize>,
        color_lengths: Vec<usize>,
        depth: Option<OwnedDepthStencilTarget>,
        render_pass: vk::RenderPass,
        framebuffer: vk::Framebuffer,
        transfer_buffer: vk::Buffer,
        transfer_memory: vk::DeviceMemory,
        transfer_size: vk::DeviceSize,
        extent: vk::Extent2D,
        depth_storage: Option<GuestDepthStorageKey>,
        initialized: bool,
        depth_info: Option<GuestDepthFormatInfo>,
        depth_offset: usize,
        depth_copy_len: usize,
        stencil_offset: usize,
        stencil_copy_len: usize,
        depth_upload_bytes: Vec<u8>,
        stencil_upload_bytes: Vec<u8>,
    }

    fn align_transfer_offset(value: usize) -> Option<usize> {
        align_transfer_offset_to(value, 4)
    }

    fn align_transfer_offset_to(value: usize, requested_alignment: usize) -> Option<usize> {
        let alignment = requested_alignment.max(4).checked_next_power_of_two()?;
        value.checked_add(alignment - 1).map(|value| value & !(alignment - 1))
    }

    fn depth_aspect_bytes(format: vk::Format) -> Option<usize> {
        match format {
            vk::Format::D16_UNORM => Some(2),
            vk::Format::D32_SFLOAT
            | vk::Format::D24_UNORM_S8_UINT
            | vk::Format::S8_UINT
            | vk::Format::D32_SFLOAT_S8_UINT => Some(4),
            _ => None,
        }
    }

    fn split_guest_depth_transfer_into(
        info: GuestDepthFormatInfo,
        input: &[u8],
        pixels: usize,
        depth: &mut Vec<u8>,
        stencil: &mut Vec<u8>,
    ) -> Result<(), vk::Result> {
        let depth_bytes_per_pixel = depth_aspect_bytes(info.vk_format)
            .ok_or(vk::Result::ERROR_FORMAT_NOT_SUPPORTED)?;
        let depth_len = if info.has_depth {
            pixels.checked_mul(depth_bytes_per_pixel)
                .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?
        } else {
            0
        };
        let stencil_len = if info.has_stencil { pixels } else { 0 };
        let expected_len = if info.has_depth && info.has_stencil {
            let bytes_per_pixel = match info.vk_format {
                vk::Format::D24_UNORM_S8_UINT => 4usize,
                vk::Format::D32_SFLOAT_S8_UINT => 8usize,
                _ => return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED),
            };
            pixels.checked_mul(bytes_per_pixel)
                .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?
        } else {
            depth_len.checked_add(stencil_len)
                .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?
        };
        if input.len() != expected_len {
            return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
        }
        depth.clear();
        stencil.clear();
        depth.try_reserve_exact(depth_len).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
        stencil.try_reserve_exact(stencil_len).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
        if info.has_depth && info.has_stencil {
            let stride = if info.vk_format == vk::Format::D24_UNORM_S8_UINT { 4 } else { 8 };
            for texel in input.chunks_exact(stride) {
                depth.extend_from_slice(&texel[..depth_bytes_per_pixel]);
                // D24S8 stores depth and stencil in one four-byte texel:
                // the stencil byte replaces the undefined high byte on readback.
                let stencil_offset = if info.vk_format == vk::Format::D24_UNORM_S8_UINT {
                    3
                } else {
                    4
                };
                stencil.push(texel[stencil_offset]);
            }
        } else if info.has_depth {
            depth.extend_from_slice(input);
        } else if info.has_stencil {
            stencil.extend_from_slice(input);
        } else {
            return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED);
        }
        Ok(())
    }

    fn split_guest_depth_transfer(
        info: GuestDepthFormatInfo,
        input: &[u8],
        pixels: usize,
    ) -> Result<(Vec<u8>, Vec<u8>), vk::Result> {
        let mut depth = Vec::new();
        let mut stencil = Vec::new();
        split_guest_depth_transfer_into(info, input, pixels, &mut depth, &mut stencil)?;
        Ok((depth, stencil))
    }

    impl GuestTargetFrameResources {
        fn target_matches(&self, snapshot: &GuestRenderTargetMemorySnapshot) -> bool {
            snapshot.colors.len() == self.color_targets.len()
                && self.color_targets.iter().zip(&snapshot.colors)
                    .all(|(expected, observed)| *expected == observed.target)
                && self.depth_storage
                    == snapshot.depth.as_ref().map(|depth| GuestDepthStorageKey::from(depth.target))
        }

        fn update_upload_data(
            &mut self,
            snapshot: &GuestRenderTargetMemorySnapshot,
        ) -> Result<(), vk::Result> {
            if !self.target_matches(snapshot) {
                return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
            }
            for (index, color) in snapshot.colors.iter().enumerate() {
                let required = usize::try_from(
                    u64::from(color.target.width) * u64::from(color.target.height),
                ).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?
                    .checked_mul(usize::from(color.target.format.bytes_per_pixel))
                    .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
                if color.linear_bytes.len() != required
                    || color.linear_bytes.len() != self.color_lengths[index]
                {
                    return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
                }
            }

            let pixels = usize::try_from(
                u64::from(self.extent.width) * u64::from(self.extent.height),
            ).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            match (self.depth_info, snapshot.depth.as_ref()) {
                (Some(info), Some(depth)) => {
                    if depth.target.format != info {
                        return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
                    }
                    split_guest_depth_transfer_into(
                        info, &depth.linear_bytes, pixels,
                        &mut self.depth_upload_bytes, &mut self.stencil_upload_bytes,
                    )?;
                }
                (None, None) => {
                    self.depth_upload_bytes.clear();
                    self.stencil_upload_bytes.clear();
                }
                _ => return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT),
            }
            if self.depth_upload_bytes.len() != self.depth_copy_len
                || self.stencil_upload_bytes.len() != self.stencil_copy_len
            {
                return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
            }

            let mapped = unsafe {
                self.device.map_memory(self.transfer_memory, 0, self.transfer_size, vk::MemoryMapFlags::empty())?
            };
            let destination = mapped.cast::<u8>();
            unsafe {
                for (index, color) in snapshot.colors.iter().enumerate() {
                    core::ptr::copy_nonoverlapping(
                        color.linear_bytes.as_ptr(),
                        destination.add(self.color_offsets[index]),
                        self.color_lengths[index],
                    );
                }
                if self.depth_copy_len != 0 {
                    core::ptr::copy_nonoverlapping(
                        self.depth_upload_bytes.as_ptr(),
                        destination.add(self.depth_offset),
                        self.depth_copy_len,
                    );
                }
                if self.stencil_copy_len != 0 {
                    core::ptr::copy_nonoverlapping(
                        self.stencil_upload_bytes.as_ptr(),
                        destination.add(self.stencil_offset),
                        self.stencil_copy_len,
                    );
                }
                self.device.unmap_memory(self.transfer_memory);
            }
            Ok(())
        }

        fn create(
            device: Arc<Device>,
            memory_properties: &vk::PhysicalDeviceMemoryProperties,
            snapshot: &GuestRenderTargetMemorySnapshot,
        ) -> Result<Self, vk::Result> {
            if snapshot.colors.is_empty() || snapshot.colors.len() > 8 {
                return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED);
            }
            let first_target = snapshot.colors[0].target;
            if first_target.width == 0 || first_target.height == 0 {
                return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
            }
            let highest_slot = snapshot.colors.iter().map(|color| color.target.index)
                .max().ok_or(vk::Result::ERROR_VALIDATION_FAILED_EXT)?;
            if highest_slot >= 8 {
                return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED);
            }
            let mut color_formats = vec![vk::Format::UNDEFINED; usize::from(highest_slot) + 1];
            let mut seen_slots = [false; 8];
            let mut colors = Vec::new();
            let mut color_targets = Vec::new();
            let mut color_offsets = Vec::new();
            let mut color_lengths = Vec::new();
            colors.try_reserve_exact(snapshot.colors.len()).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            color_targets.try_reserve_exact(snapshot.colors.len()).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            color_offsets.try_reserve_exact(snapshot.colors.len()).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            color_lengths.try_reserve_exact(snapshot.colors.len()).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;

            let extent = vk::Extent2D { width: first_target.width, height: first_target.height };
            let mut transfer_len = 0usize;
            for snapshot_color in &snapshot.colors {
                let target = snapshot_color.target;
                let slot = usize::from(target.index);
                if slot >= 8 || slot >= color_formats.len() || seen_slots[slot]
                    || target.width != extent.width || target.height != extent.height
                {
                    return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
                }
                seen_slots[slot] = true;
                color_formats[slot] = target.format.vk_format;
                let expected = usize::try_from(
                    u64::from(target.width) * u64::from(target.height),
                ).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?
                    .checked_mul(usize::from(target.format.bytes_per_pixel))
                    .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
                if expected == 0 || snapshot_color.linear_bytes.len() != expected {
                    return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
                }
                transfer_len = align_transfer_offset_to(
                    transfer_len,
                    usize::from(target.format.bytes_per_pixel),
                ).ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
                color_offsets.push(transfer_len);
                color_lengths.push(expected);
                transfer_len = transfer_len.checked_add(expected)
                    .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
                let image = OwnedGuestColorTarget::create(
                    Arc::clone(&device), memory_properties, extent, target.format.vk_format,
                ).map_err(|error| match error {
                    TextureUploadError::Vulkan(result) => result,
                    _ => vk::Result::ERROR_FORMAT_NOT_SUPPORTED,
                })?;
                colors.push(image);
                color_targets.push(target);
            }

            let (depth_info, depth_data, stencil_data) = if let Some(depth_snapshot) = snapshot.depth.as_ref() {
                let info = depth_snapshot.target.format;
                let pixels = usize::try_from(
                    u64::from(extent.width) * u64::from(extent.height),
                ).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
                let expected = pixels.checked_mul(usize::from(info.bytes_per_pixel))
                    .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
                if depth_snapshot.linear_bytes.len() != expected {
                    return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
                }
                let (depth, stencil) = split_guest_depth_transfer(info, &depth_snapshot.linear_bytes, pixels)?;
                (Some(info), depth, stencil)
            } else {
                (None, Vec::new(), Vec::new())
            };
            let depth_offset = align_transfer_offset(transfer_len)
                .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            let depth_copy_len = depth_data.len();
            transfer_len = depth_offset.checked_add(depth_copy_len)
                .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            let stencil_offset = align_transfer_offset(transfer_len)
                .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            let stencil_copy_len = stencil_data.len();
            transfer_len = stencil_offset.checked_add(stencil_copy_len)
                .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            let transfer_size = u64::try_from(transfer_len)
                .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            if transfer_size == 0 || transfer_size > 128 * 1024 * 1024 {
                return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
            }
            let depth = if let Some(info) = depth_info {
                Some(OwnedDepthStencilTarget::create(
                    Arc::clone(&device), memory_properties, extent, info.vk_format,
                ).map_err(|error| match error {
                    TextureUploadError::Vulkan(result) => result,
                    _ => vk::Result::ERROR_FORMAT_NOT_SUPPORTED,
                })?)
            } else {
                None
            };

            let mut resources = Self {
                device: Arc::clone(&device),
                colors,
                color_targets,
                color_formats,
                color_offsets,
                color_lengths,
                depth,
                render_pass: vk::RenderPass::null(),
                framebuffer: vk::Framebuffer::null(),
                transfer_buffer: vk::Buffer::null(),
                transfer_memory: vk::DeviceMemory::null(),
                transfer_size,
                extent,
                depth_storage: snapshot.depth.as_ref().map(|depth| GuestDepthStorageKey::from(depth.target)),
                initialized: false,
                depth_info,
                depth_offset,
                depth_copy_len,
                stencil_offset,
                stencil_copy_len,
                depth_upload_bytes: depth_data,
                stencil_upload_bytes: stencil_data,
            };

            let mut attachments = Vec::with_capacity(
                resources.colors.len() + usize::from(resources.depth.is_some()),
            );
            for color in &resources.colors {
                attachments.push(vk::AttachmentDescription::default()
                    .format(color.format())
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(vk::AttachmentLoadOp::LOAD)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                    .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                    .initial_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .final_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL));
            }
            if let Some(info) = resources.depth_info {
                attachments.push(vk::AttachmentDescription::default()
                    .format(info.vk_format)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(if info.has_depth { vk::AttachmentLoadOp::LOAD } else { vk::AttachmentLoadOp::DONT_CARE })
                    .store_op(if info.has_depth { vk::AttachmentStoreOp::STORE } else { vk::AttachmentStoreOp::DONT_CARE })
                    .stencil_load_op(if info.has_stencil { vk::AttachmentLoadOp::LOAD } else { vk::AttachmentLoadOp::DONT_CARE })
                    .stencil_store_op(if info.has_stencil { vk::AttachmentStoreOp::STORE } else { vk::AttachmentStoreOp::DONT_CARE })
                    .initial_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                    .final_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL));
            }

            let mut color_attachment_indices = vec![vk::ATTACHMENT_UNUSED; resources.color_formats.len()];
            for (attachment_index, target) in resources.color_targets.iter().enumerate() {
                color_attachment_indices[usize::from(target.index)] = attachment_index as u32;
            }
            let color_references: Vec<vk::AttachmentReference> = color_attachment_indices.iter()
                .map(|&attachment| vk::AttachmentReference::default()
                    .attachment(attachment)
                    .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL))
                .collect();
            let depth_reference = vk::AttachmentReference::default()
                .attachment(resources.colors.len() as u32)
                .layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
            let mut subpass = vk::SubpassDescription::default()
                .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
                .color_attachments(&color_references);
            if resources.depth.is_some() {
                subpass = subpass.depth_stencil_attachment(&depth_reference);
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
                    .src_stage_mask(vk::PipelineStageFlags::TRANSFER)
                    .dst_stage_mask(attachment_stages)
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(attachment_access),
                vk::SubpassDependency::default()
                    .src_subpass(0)
                    .dst_subpass(vk::SUBPASS_EXTERNAL)
                    .src_stage_mask(attachment_stages)
                    .dst_stage_mask(vk::PipelineStageFlags::TRANSFER)
                    .src_access_mask(attachment_access)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ),
            ];
            let render_pass_info = vk::RenderPassCreateInfo::default()
                .attachments(&attachments)
                .subpasses(std::slice::from_ref(&subpass))
                .dependencies(&dependencies);
            resources.render_pass = unsafe { device.create_render_pass(&render_pass_info, None)? };

            let mut views: Vec<vk::ImageView> = resources.colors.iter()
                .map(OwnedGuestColorTarget::image_view)
                .collect();
            if let Some(depth) = resources.depth.as_ref() {
                views.push(depth.image_view());
            }
            let framebuffer_info = vk::FramebufferCreateInfo::default()
                .render_pass(resources.render_pass)
                .attachments(&views)
                .width(extent.width)
                .height(extent.height)
                .layers(1);
            resources.framebuffer = unsafe { device.create_framebuffer(&framebuffer_info, None)? };

            let buffer_info = vk::BufferCreateInfo::default()
                .size(transfer_size)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            resources.transfer_buffer = unsafe { device.create_buffer(&buffer_info, None)? };
            let requirements = unsafe { device.get_buffer_memory_requirements(resources.transfer_buffer) };
            let memory_type = (0..memory_properties.memory_type_count)
                .find(|&index| {
                    let flags = memory_properties.memory_types[index as usize].property_flags;
                    (requirements.memory_type_bits & (1u32 << index)) != 0
                        && flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT)
                })
                .ok_or(vk::Result::ERROR_FEATURE_NOT_PRESENT)?;
            let allocation = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type);
            resources.transfer_memory = unsafe { device.allocate_memory(&allocation, None)? };
            unsafe {
                device.bind_buffer_memory(resources.transfer_buffer, resources.transfer_memory, 0)?;
                let mapped = device.map_memory(resources.transfer_memory, 0, transfer_size, vk::MemoryMapFlags::empty())?;
                let destination = mapped.cast::<u8>();
                for (index, color) in snapshot.colors.iter().enumerate() {
                    core::ptr::copy_nonoverlapping(
                        color.linear_bytes.as_ptr(),
                        destination.add(resources.color_offsets[index]),
                        resources.color_lengths[index],
                    );
                }
                if depth_copy_len != 0 {
                    core::ptr::copy_nonoverlapping(
                        resources.depth_upload_bytes.as_ptr(),
                        destination.add(depth_offset),
                        depth_copy_len,
                    );
                }
                if stencil_copy_len != 0 {
                    core::ptr::copy_nonoverlapping(
                        resources.stencil_upload_bytes.as_ptr(),
                        destination.add(stencil_offset),
                        stencil_copy_len,
                    );
                }
                device.unmap_memory(resources.transfer_memory);
            }
            Ok(resources)
        }

        fn record_upload(&self, command_buffer: vk::CommandBuffer) {
            unsafe {
                let (old_layout, source_access, source_stage) = if self.initialized {
                    (
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        vk::AccessFlags::TRANSFER_READ,
                        vk::PipelineStageFlags::TRANSFER,
                    )
                } else {
                    (
                        vk::ImageLayout::UNDEFINED,
                        vk::AccessFlags::empty(),
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                    )
                };
                let host_to_transfer = [vk::BufferMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::HOST_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .buffer(self.transfer_buffer)
                    .offset(0)
                    .size(self.transfer_size)];
                self.device.cmd_pipeline_barrier(
                    command_buffer, vk::PipelineStageFlags::HOST, vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(), &[], &host_to_transfer, &[],
                );

                let color_to_dst: Vec<vk::ImageMemoryBarrier> = self.colors.iter()
                    .map(|color| vk::ImageMemoryBarrier::default()
                        .old_layout(old_layout).new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(color.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .base_mip_level(0).level_count(1).base_array_layer(0).layer_count(1))
                        .src_access_mask(source_access)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE))
                    .collect();
                self.device.cmd_pipeline_barrier(
                    command_buffer, source_stage, vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(), &[], &[], &color_to_dst,
                );
                if let (Some(depth), Some(info)) = (self.depth.as_ref(), self.depth_info) {
                    let aspects = (if info.has_depth { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::empty() })
                        | (if info.has_stencil { vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::empty() });
                    let barrier = [vk::ImageMemoryBarrier::default()
                        .old_layout(old_layout).new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(depth.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(aspects).base_mip_level(0).level_count(1)
                            .base_array_layer(0).layer_count(1))
                        .src_access_mask(source_access)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)];
                    self.device.cmd_pipeline_barrier(
                        command_buffer, source_stage, vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(), &[], &[], &barrier,
                    );
                }

                let extent = vk::Extent3D { width: self.extent.width, height: self.extent.height, depth: 1 };
                for (index, color) in self.colors.iter().enumerate() {
                    let region = [vk::BufferImageCopy::default()
                        .buffer_offset(self.color_offsets[index] as u64)
                        .image_subresource(vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .mip_level(0).base_array_layer(0).layer_count(1))
                        .image_extent(extent)];
                    self.device.cmd_copy_buffer_to_image(
                        command_buffer, self.transfer_buffer, color.image(),
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL, &region,
                    );
                }
                if let (Some(depth), Some(info)) = (self.depth.as_ref(), self.depth_info) {
                    if info.has_depth {
                        let region = [vk::BufferImageCopy::default()
                            .buffer_offset(self.depth_offset as u64)
                            .image_subresource(vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::DEPTH)
                                .mip_level(0).base_array_layer(0).layer_count(1))
                            .image_extent(extent)];
                        self.device.cmd_copy_buffer_to_image(command_buffer, self.transfer_buffer, depth.image(), vk::ImageLayout::TRANSFER_DST_OPTIMAL, &region);
                    }
                    if info.has_stencil {
                        let region = [vk::BufferImageCopy::default()
                            .buffer_offset(self.stencil_offset as u64)
                            .image_subresource(vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::STENCIL)
                                .mip_level(0).base_array_layer(0).layer_count(1))
                            .image_extent(extent)];
                        self.device.cmd_copy_buffer_to_image(command_buffer, self.transfer_buffer, depth.image(), vk::ImageLayout::TRANSFER_DST_OPTIMAL, &region);
                    }
                }

                let color_to_attachment: Vec<vk::ImageMemoryBarrier> = self.colors.iter()
                    .map(|color| vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(color.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .base_mip_level(0).level_count(1).base_array_layer(0).layer_count(1))
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE))
                    .collect();
                self.device.cmd_pipeline_barrier(
                    command_buffer, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::DependencyFlags::empty(), &[], &[], &color_to_attachment,
                );
                if let (Some(depth), Some(info)) = (self.depth.as_ref(), self.depth_info) {
                    let aspects = (if info.has_depth { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::empty() })
                        | (if info.has_stencil { vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::empty() });
                    let barrier = [vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .new_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(depth.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(aspects).base_mip_level(0).level_count(1)
                            .base_array_layer(0).layer_count(1))
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE)];
                    self.device.cmd_pipeline_barrier(
                        command_buffer, vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
                        vk::DependencyFlags::empty(), &[], &[], &barrier,
                    );
                }
            }
        }

        /// Re-enter an attachment set after an earlier render pass in the
        /// same command buffer. The prior pass stores its images in
        /// TRANSFER_SRC_OPTIMAL; transition them back for LOAD/STORE rendering.
        fn record_resume_attachment(&self, command_buffer: vk::CommandBuffer) {
            unsafe {
                let color_barriers: Vec<vk::ImageMemoryBarrier> = self.colors.iter()
                    .map(|color| vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(color.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .base_mip_level(0).level_count(1)
                            .base_array_layer(0).layer_count(1))
                        .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE))
                    .collect();
                let mut depth_barriers = Vec::new();
                if let (Some(depth), Some(info)) = (self.depth.as_ref(), self.depth_info) {
                    let aspects = (if info.has_depth { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::empty() })
                        | (if info.has_stencil { vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::empty() });
                    depth_barriers.push(vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .new_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(depth.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(aspects).base_mip_level(0).level_count(1)
                            .base_array_layer(0).layer_count(1))
                        .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                        .dst_access_mask(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE));
                }
                self.device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                        | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                        | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &color_barriers,
                );
                if !depth_barriers.is_empty() {
                    self.device.cmd_pipeline_barrier(
                        command_buffer,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                            | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &depth_barriers,
                    );
                }
            }
        }

        fn record_readback(&self, command_buffer: vk::CommandBuffer) {
            unsafe {
                let extent = vk::Extent3D { width: self.extent.width, height: self.extent.height, depth: 1 };
                for (index, color) in self.colors.iter().enumerate() {
                    let region = [vk::BufferImageCopy::default()
                        .buffer_offset(self.color_offsets[index] as u64)
                        .image_subresource(vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .mip_level(0).base_array_layer(0).layer_count(1))
                        .image_extent(extent)];
                    self.device.cmd_copy_image_to_buffer(
                        command_buffer, color.image(), vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        self.transfer_buffer, &region,
                    );
                }
                if let (Some(depth), Some(info)) = (self.depth.as_ref(), self.depth_info) {
                    if info.has_depth {
                        let region = [vk::BufferImageCopy::default()
                            .buffer_offset(self.depth_offset as u64)
                            .image_subresource(vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::DEPTH)
                                .mip_level(0).base_array_layer(0).layer_count(1))
                            .image_extent(extent)];
                        self.device.cmd_copy_image_to_buffer(command_buffer, depth.image(), vk::ImageLayout::TRANSFER_SRC_OPTIMAL, self.transfer_buffer, &region);
                    }
                    if info.has_stencil {
                        let region = [vk::BufferImageCopy::default()
                            .buffer_offset(self.stencil_offset as u64)
                            .image_subresource(vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::STENCIL)
                                .mip_level(0).base_array_layer(0).layer_count(1))
                            .image_extent(extent)];
                        self.device.cmd_copy_image_to_buffer(command_buffer, depth.image(), vk::ImageLayout::TRANSFER_SRC_OPTIMAL, self.transfer_buffer, &region);
                    }
                }
                let host_read_barrier = [vk::BufferMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::HOST_READ)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .buffer(self.transfer_buffer).offset(0).size(self.transfer_size)];
                self.device.cmd_pipeline_barrier(
                    command_buffer, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST,
                    vk::DependencyFlags::empty(), &[], &host_read_barrier, &[],
                );
            }
        }

        fn readback(&self) -> Result<GuestRenderTargetReadback, vk::Result> {
            let pixels = usize::try_from(
                u64::from(self.extent.width) * u64::from(self.extent.height),
            ).map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            let depth_capacity = if let Some(info) = self.depth_info {
                if !info.has_depth && !info.has_stencil {
                    return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED);
                }
                if info.has_depth && info.has_stencil
                    && !matches!(info.vk_format, vk::Format::D24_UNORM_S8_UINT | vk::Format::D32_SFLOAT_S8_UINT)
                {
                    return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED);
                }
                Some(pixels.checked_mul(usize::from(info.bytes_per_pixel))
                    .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?)
            } else {
                None
            };
            let mut color_outputs = Vec::new();
            color_outputs.try_reserve_exact(self.color_lengths.len())
                .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            for length in &self.color_lengths {
                let mut output = Vec::new();
                output.try_reserve_exact(*length)
                    .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
                color_outputs.push(output);
            }
            let mut depth_output = Vec::new();
            if let Some(capacity) = depth_capacity {
                depth_output.try_reserve_exact(capacity)
                    .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            }
            let mapped = unsafe {
                self.device.map_memory(self.transfer_memory, 0, self.transfer_size, vk::MemoryMapFlags::empty())?
            };
            let raw = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), self.transfer_size as usize) };
            for (index, output) in color_outputs.iter_mut().enumerate() {
                output.extend_from_slice(&raw[
                    self.color_offsets[index]..self.color_offsets[index] + self.color_lengths[index]
                ]);
            }
            let depth_bytes = if let Some(info) = self.depth_info {
                let depth_part = &raw[self.depth_offset..self.depth_offset + self.depth_copy_len];
                let stencil_part = &raw[self.stencil_offset..self.stencil_offset + self.stencil_copy_len];
                if info.has_depth && info.has_stencil {
                    match info.vk_format {
                        vk::Format::D24_UNORM_S8_UINT => {
                            for pixel in 0..pixels {
                                let offset = pixel * 4;
                                depth_output.extend_from_slice(&depth_part[offset..offset + 4]);
                                depth_output[offset + 3] = stencil_part[pixel];
                            }
                        }
                        vk::Format::D32_SFLOAT_S8_UINT => {
                            for pixel in 0..pixels {
                                let offset = pixel * 4;
                                depth_output.extend_from_slice(&depth_part[offset..offset + 4]);
                                depth_output.push(stencil_part[pixel]);
                                depth_output.extend_from_slice(&[0, 0, 0]);
                            }
                        }
                        _ => unreachable!("combined depth/stencil format validated before mapping"),
                    }
                } else if info.has_depth {
                    depth_output.extend_from_slice(depth_part);
                } else {
                    depth_output.extend_from_slice(stencil_part);
                }
                Some(depth_output)
            } else {
                None
            };
            unsafe { self.device.unmap_memory(self.transfer_memory); }
            Ok(GuestRenderTargetReadback { color_outputs, depth_bytes })
        }
    }

    impl Drop for GuestTargetFrameResources {
        fn drop(&mut self) {
            unsafe {
                if self.framebuffer != vk::Framebuffer::null() {
                    self.device.destroy_framebuffer(self.framebuffer, None);
                }
                if self.render_pass != vk::RenderPass::null() {
                    self.device.destroy_render_pass(self.render_pass, None);
                }
                if self.transfer_buffer != vk::Buffer::null() {
                    self.device.destroy_buffer(self.transfer_buffer, None);
                }
                if self.transfer_memory != vk::DeviceMemory::null() {
                    self.device.free_memory(self.transfer_memory, None);
                }
            }
        }
    }

    /// Single-frame-in-flight synchronization and command resources.
    /// The fence starts signaled so the first frame can enter the same path.
    struct AndroidFrameSync {
        device: Arc<Device>,
        command_pool: vk::CommandPool,
        command_buffer: vk::CommandBuffer,
        image_available: vk::Semaphore,
        in_flight_fence: vk::Fence,
    }

    impl AndroidFrameSync {
        fn new(device: Arc<Device>, graphics_family: u32) -> Result<Self, vk::Result> {
            let pool_info = vk::CommandPoolCreateInfo::default()
                .queue_family_index(graphics_family)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
            let command_pool = unsafe { device.create_command_pool(&pool_info, None)? };
            let allocate_info = vk::CommandBufferAllocateInfo::default()
                .command_pool(command_pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            let command_buffer = match unsafe { device.allocate_command_buffers(&allocate_info) } {
                Ok(commands) => commands[0],
                Err(error) => {
                    unsafe { device.destroy_command_pool(command_pool, None); }
                    return Err(error);
                }
            };
            let semaphore_info = vk::SemaphoreCreateInfo::default();
            let image_available = match unsafe { device.create_semaphore(&semaphore_info, None) } {
                Ok(semaphore) => semaphore,
                Err(error) => {
                    unsafe { device.destroy_command_pool(command_pool, None); }
                    return Err(error);
                }
            };
            let fence_info = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
            let in_flight_fence = match unsafe { device.create_fence(&fence_info, None) } {
                Ok(fence) => fence,
                Err(error) => {
                    unsafe {
                        device.destroy_semaphore(image_available, None);
                        device.destroy_command_pool(command_pool, None);
                    }
                    return Err(error);
                }
            };
            Ok(Self {
                device, command_pool, command_buffer, image_available, in_flight_fence,
            })
        }

        /// Recover after a successful acquire that could not be submitted.
        /// The acquire semaphore may remain signaled and the fence may already
        /// have been reset, so both objects are replaced only after device idle.
        fn recover_after_acquire_failure(&mut self) -> Result<(), vk::Result> {
            unsafe { self.device.device_wait_idle()?; }

            let semaphore_info = vk::SemaphoreCreateInfo::default();
            let replacement_semaphore = unsafe {
                self.device.create_semaphore(&semaphore_info, None)?
            };
            let fence_info = vk::FenceCreateInfo::default()
                .flags(vk::FenceCreateFlags::SIGNALED);
            let replacement_fence = match unsafe {
                self.device.create_fence(&fence_info, None)
            } {
                Ok(fence) => fence,
                Err(error) => {
                    unsafe { self.device.destroy_semaphore(replacement_semaphore, None); }
                    return Err(error);
                }
            };

            unsafe {
                if self.image_available != vk::Semaphore::null() {
                    self.device.destroy_semaphore(self.image_available, None);
                }
                if self.in_flight_fence != vk::Fence::null() {
                    self.device.destroy_fence(self.in_flight_fence, None);
                }
            }
            self.image_available = replacement_semaphore;
            self.in_flight_fence = replacement_fence;
            Ok(())
        }
    }

    impl Drop for AndroidFrameSync {
        fn drop(&mut self) {
            unsafe {
                if self.in_flight_fence != vk::Fence::null() {
                    self.device.destroy_fence(self.in_flight_fence, None);
                }
                if self.image_available != vk::Semaphore::null() {
                    self.device.destroy_semaphore(self.image_available, None);
                }
                if self.command_pool != vk::CommandPool::null() {
                    self.device.destroy_command_pool(self.command_pool, None);
                }
            }
        }
    }

    /// Owns one Android Vulkan surface and a graphics/compute-capable device.
    ///
    /// The caller must release this object before the Activity relinquishes the
    /// associated NativeWindow. Drop waits for device idle and destroys the
    /// surface before destroying the device and instance.
    /// A renderer memory manager borrowing its Vulkan device owner. The
    /// lifetime prevents VulkanAndroidDevice from destroying VkDevice before
    /// all buffer allocations and fence leases are retired.
    pub struct VulkanAndroidGpuMemoryManager<'device> {
        manager: TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
        _device_owner: PhantomData<&'device VulkanAndroidDevice>,
    }

    impl Deref for VulkanAndroidGpuMemoryManager<'_> {
        type Target = TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>;
        fn deref(&self) -> &Self::Target { &self.manager }
    }

    pub struct VulkanAndroidDevice {
        _entry: Entry,
        instance: Instance,
        surface_loader: ash::khr::surface::Instance,
        surface: vk::SurfaceKHR,
        device: Arc<Device>,
        graphics_queue: vk::Queue,
        present_queue: vk::Queue,
        graphics_queue_family: u32,
        present_queue_family: u32,
        physical_device: vk::PhysicalDevice,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        graphics_limits: GraphicsDeviceLimits,
        texture_capabilities: TextureDeviceCapabilities,
        logic_op_supported: bool,
        physical_device_name: String,
        buffer_memory_backend: Option<AshVulkanBufferMemoryBackend>,
        gpu_memory_manager: Option<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>>,
        swapchain: Option<AndroidVulkanSwapchain>,
        frame_sync: Option<AndroidFrameSync>,
        in_flight_guest_targets: Vec<GuestTargetFrameResources>,
        cached_guest_targets: Vec<GuestTargetFrameResources>,
    }

    impl VulkanAndroidDevice {
        /// Creates a Vulkan instance, Android surface, compatible device and
        /// host-visible buffer backend from an acquired ANativeWindow.
        ///
        /// # Safety
        /// The pointer must refer to a live Android ANativeWindow acquired by
        /// the caller, and that window must remain valid until this function
        /// returns. The caller must keep the NativeWindow alive for the
        /// lifetime of this device object.
        pub unsafe fn create(
            native_window: NonNull<c_void>,
        ) -> Result<Self, VulkanAndroidBootstrapError> {
            let entry = Entry::linked();
            let available_instance_extensions =
                unsafe { entry.enumerate_instance_extension_properties(None)? };

            for (name, display_name) in [
                (ash::khr::surface::NAME, "VK_KHR_surface"),
                (ash::khr::android_surface::NAME, "VK_KHR_android_surface"),
            ] {
                if !has_extension(&available_instance_extensions, name) {
                    return Err(VulkanAndroidBootstrapError::MissingInstanceExtension(
                        display_name,
                    ));
                }
            }

            let instance_extensions = [
                ash::khr::surface::NAME.as_ptr(),
                ash::khr::android_surface::NAME.as_ptr(),
            ];
            let application = vk::ApplicationInfo::default()
                .application_name(c"Peanuts Atmosphere")
                .engine_name(c"Peanuts Rust Runtime")
                .api_version(vk::API_VERSION_1_1);
            let instance_info = vk::InstanceCreateInfo::default()
                .application_info(&application)
                .enabled_extension_names(&instance_extensions);

            let mut cleanup = PartialVulkan::new();
            cleanup.instance = Some(unsafe {
                entry.create_instance(&instance_info, None)?
            });

            let instance = cleanup.instance.as_ref().expect("instance was created");
            let surface_loader = ash::khr::surface::Instance::new(&entry, instance);
            let android_surface_loader =
                ash::khr::android_surface::Instance::new(&entry, instance);
            cleanup.surface_loader = Some(surface_loader);

            let surface_info = vk::AndroidSurfaceCreateInfoKHR::default()
                .window(native_window.as_ptr().cast());
            cleanup.surface = Some(unsafe {
                android_surface_loader.create_android_surface(&surface_info, None)?
            });
            let surface = cleanup.surface.expect("surface was created");
            let surface_loader = cleanup
                .surface_loader
                .as_ref()
                .expect("surface loader was created");

            let choice = choose_physical_device(instance, surface_loader, surface)?;
            let mut family_indices = vec![choice.graphics_family, choice.present_family];
            family_indices.sort_unstable();
            family_indices.dedup();
            let priority = [1.0_f32];
            let queue_infos: Vec<_> = family_indices
                .iter()
                .map(|&family| {
                    vk::DeviceQueueCreateInfo::default()
                        .queue_family_index(family)
                        .queue_priorities(&priority)
                })
                .collect();
            let device_extensions = [ash::khr::swapchain::NAME.as_ptr()];
            let supported_features = unsafe {
                instance.get_physical_device_features(choice.physical_device)
            };
            // Enable only features that the selected device actually reports.
            // Texture upload and sampler creation must never assume ASTC/BC/ETC2
            // or anisotropy support merely because this is an Adreno device.
            let texture_capabilities = TextureDeviceCapabilities::from_physical_device(
                &choice.properties,
                &supported_features,
            );
            let enabled_features = vk::PhysicalDeviceFeatures::default()
                .texture_compression_astc_ldr(texture_capabilities.texture_compression_astc_ldr)
                .texture_compression_bc(texture_capabilities.texture_compression_bc)
                .texture_compression_etc2(texture_capabilities.texture_compression_etc2)
                .sampler_anisotropy(texture_capabilities.sampler_anisotropy)
                .logic_op(supported_features.logic_op != 0);
            let device_info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queue_infos)
                .enabled_extension_names(&device_extensions)
                .enabled_features(&enabled_features);

            cleanup.device = Some(Arc::new(unsafe {
                instance.create_device(choice.physical_device, &device_info, None)?
            }));
            let device = Arc::clone(cleanup.device.as_ref().expect("device was created"));
            let graphics_queue =
                unsafe { device.get_device_queue(choice.graphics_family, 0) };
            let present_queue =
                unsafe { device.get_device_queue(choice.present_family, 0) };
            let memory_properties =
                unsafe { instance.get_physical_device_memory_properties(choice.physical_device) };
            let atom_size = choice.properties.limits.non_coherent_atom_size;
            let graphics_limits = GraphicsDeviceLimits::from_physical_device_properties(
                &choice.properties,
                false,
                true,
            );
            let buffer_memory_backend = AshVulkanBufferMemoryBackend::default_config(
                Arc::clone(&device),
                memory_properties,
                atom_size,
            )
            .map_err(VulkanAndroidBootstrapError::MemoryBackend)?;

            let frame_sync = AndroidFrameSync::new(Arc::clone(&device), choice.graphics_family)?;

            let physical_device_name = unsafe {
                CStr::from_ptr(choice.properties.device_name.as_ptr())
                    .to_string_lossy()
                    .into_owned()
            };

            let instance = cleanup.instance.take().expect("instance was created");
            let surface_loader = cleanup
                .surface_loader
                .take()
                .expect("surface loader was created");
            let surface = cleanup.surface.take().expect("surface was created");
            let device = cleanup.device.take().expect("device was created");

            Ok(Self {
                _entry: entry,
                instance,
                surface_loader,
                surface,
                device,
                graphics_queue,
                present_queue,
                graphics_queue_family: choice.graphics_family,
                present_queue_family: choice.present_family,
                physical_device: choice.physical_device,
                memory_properties,
                non_coherent_atom_size: atom_size,
                graphics_limits,
                texture_capabilities,
                logic_op_supported: supported_features.logic_op != 0,
                physical_device_name,
                buffer_memory_backend: Some(buffer_memory_backend),
                gpu_memory_manager: None,
                swapchain: None,
                frame_sync: Some(frame_sync),
                in_flight_guest_targets: Vec::new(),
                cached_guest_targets: Vec::new(),
            })
        }

        pub fn physical_device_name(&self) -> &str {
            &self.physical_device_name
        }

        pub fn graphics_queue(&self) -> vk::Queue {
            self.graphics_queue
        }

        pub fn present_queue(&self) -> vk::Queue {
            self.present_queue
        }

        pub fn graphics_queue_family(&self) -> u32 {
            self.graphics_queue_family
        }

        pub fn present_queue_family(&self) -> u32 {
            self.present_queue_family
        }

        pub fn device(&self) -> &Arc<Device> {
            &self.device
        }

        /// Creates the bounded TIC/TSC image and sampler cache using the
        /// features actually enabled on this physical device.
        pub fn create_texture_cache(&self) -> Result<VulkanTextureCache, TextureUploadError> {
            VulkanTextureCache::create(
                Arc::clone(&self.device),
                self.memory_properties,
                self.graphics_queue,
                self.graphics_queue_family,
                self.texture_capabilities,
            )
        }

        /// Create the live Tegra GPU memory manager using this exact VkDevice,
        /// the physical-device memory properties and the GPU VA geometry.
        /// The returned wrapper borrows this device so it cannot outlive the
        /// VkDevice owner; callers must still collect real queue fences before
        /// releasing allocations.
        pub fn create_tegra_gpu_memory_manager(
            &self,
            gpu_va_base: u64,
            page_size: u32,
            page_count: u64,
            budget_bytes: u64,
        ) -> Result<VulkanAndroidGpuMemoryManager<'_>, VulkanAndroidBootstrapError> {
            let manager = create_ash_vulkan_tegra_gpu_memory_manager(
                Arc::clone(&self.device),
                self.memory_properties,
                self.non_coherent_atom_size,
                gpu_va_base,
                page_size,
                page_count,
                budget_bytes,
            ).map_err(VulkanAndroidBootstrapError::MemoryBackend)?;
            Ok(VulkanAndroidGpuMemoryManager {
                manager,
                _device_owner: PhantomData,
            })
        }

        /// Install one device-owned Tegra GPU memory manager for the lifetime
        /// of this Vulkan device. Unlike a temporary manager returned by the
        /// diagnostic helper, this manager remains attached to the device and
        /// is retired before VkDevice teardown.
        pub fn create_owned_tegra_gpu_memory_manager(
            &mut self,
            gpu_va_base: u64,
            page_size: u32,
            page_count: u64,
            budget_bytes: u64,
        ) -> Result<(), VulkanAndroidBootstrapError> {
            if self.gpu_memory_manager.is_some() {
                return Err(VulkanAndroidBootstrapError::MemoryBackend(
                    AshVulkanMemoryError::InvalidConfiguration,
                ));
            }
            let manager = create_ash_vulkan_tegra_gpu_memory_manager(
                Arc::clone(&self.device),
                self.memory_properties,
                self.non_coherent_atom_size,
                gpu_va_base,
                page_size,
                page_count,
                budget_bytes,
            ).map_err(VulkanAndroidBootstrapError::MemoryBackend)?;
            self.gpu_memory_manager = Some(manager);
            Ok(())
        }

        pub fn tegra_gpu_memory_manager(
            &self,
        ) -> Option<&TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>> {
            self.gpu_memory_manager.as_ref()
        }

        /// Creates or replaces the window swapchain and its image views.
        ///
        /// FIFO is selected explicitly so the presentation queue applies the
        /// platform's display pacing. No frame is submitted by this method.
        pub fn create_or_resize_swapchain(
            &mut self,
            requested_width: u32,
            requested_height: u32,
        ) -> Result<SwapchainInfo, VulkanAndroidBootstrapError> {
            if requested_width == 0 || requested_height == 0 {
                return Err(VulkanAndroidBootstrapError::InvalidWindowExtent);
            }

            let capabilities = unsafe {
                self.surface_loader.get_physical_device_surface_capabilities(
                    self.physical_device,
                    self.surface,
                )?
            };
            if !capabilities
                .supported_usage_flags
                .contains(vk::ImageUsageFlags::COLOR_ATTACHMENT)
            {
                return Err(VulkanAndroidBootstrapError::NoColorAttachmentUsage);
            }

            let formats = unsafe {
                self.surface_loader.get_physical_device_surface_formats(
                    self.physical_device,
                    self.surface,
                )?
            };
            let surface_format =
                select_surface_format(&formats).ok_or(VulkanAndroidBootstrapError::NoSurfaceFormats)?;

            let present_modes = unsafe {
                self.surface_loader.get_physical_device_surface_present_modes(
                    self.physical_device,
                    self.surface,
                )?
            };
            if !present_modes.contains(&vk::PresentModeKHR::FIFO) {
                return Err(VulkanAndroidBootstrapError::NoFifoPresentMode);
            }

            let extent = select_surface_extent(
                capabilities.current_extent,
                capabilities.min_image_extent,
                capabilities.max_image_extent,
                requested_width,
                requested_height,
            )
            .ok_or(VulkanAndroidBootstrapError::InvalidWindowExtent)?;
            let image_count = choose_swapchain_image_count(
                capabilities.min_image_count,
                capabilities.max_image_count,
            )
            .ok_or(VulkanAndroidBootstrapError::InvalidWindowExtent)?;
            let composite_alpha = choose_composite_alpha(capabilities.supported_composite_alpha)
                .ok_or(VulkanAndroidBootstrapError::NoCompositeAlphaMode)?;

            if self.swapchain.is_some() {
                unsafe { self.device.device_wait_idle()?; }
            }

            let queue_family_indices = [
                self.graphics_queue_family,
                self.present_queue_family,
            ];
            let (sharing_mode, queue_indices): (vk::SharingMode, &[u32]) =
                if self.graphics_queue_family == self.present_queue_family {
                    (vk::SharingMode::EXCLUSIVE, &[])
                } else {
                    (vk::SharingMode::CONCURRENT, &queue_family_indices)
                };
            let old_swapchain = self
                .swapchain
                .as_ref()
                .map_or(vk::SwapchainKHR::null(), |current| current.handle);
            let supports_transfer_dst = capabilities.supported_usage_flags
                .contains(vk::ImageUsageFlags::TRANSFER_DST);
            let swapchain_usage = if supports_transfer_dst {
                vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST
            } else {
                vk::ImageUsageFlags::COLOR_ATTACHMENT
            };
            let create_info = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count(image_count)
                .image_format(surface_format.format)
                .image_color_space(surface_format.color_space)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(swapchain_usage)
                .image_sharing_mode(sharing_mode)
                .queue_family_indices(queue_indices)
                .pre_transform(capabilities.current_transform)
                .composite_alpha(composite_alpha)
                .present_mode(vk::PresentModeKHR::FIFO)
                .clipped(true)
                .old_swapchain(old_swapchain);

            let loader = ash::khr::swapchain::Device::new(&self.instance, &self.device);
            let handle = unsafe {
                loader.create_swapchain(&create_info, None)?
            };
            // A successful vkCreateSwapchainKHR call retires oldSwapchain even
            // if querying images or creating their views fails afterwards.
            // Waited-idle ownership lets us drop the retired resources now;
            // a later retry will build from a null oldSwapchain handle.
            drop(self.swapchain.take());
            let images = match unsafe { loader.get_swapchain_images(handle) } {
                Ok(images) => images,
                Err(error) => {
                    unsafe { loader.destroy_swapchain(handle, None); }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };

            let mut image_views = Vec::with_capacity(images.len());
            for image in images.iter().copied() {
                let view_info = vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(surface_format.format)
                    .components(vk::ComponentMapping::default())
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .base_mip_level(0)
                            .level_count(1)
                            .base_array_layer(0)
                            .layer_count(1),
                    );
                match unsafe { self.device.create_image_view(&view_info, None) } {
                    Ok(view) => image_views.push(view),
                    Err(error) => {
                        unsafe {
                            for created in image_views.drain(..) {
                                self.device.destroy_image_view(created, None);
                            }
                            loader.destroy_swapchain(handle, None);
                        }
                        return Err(VulkanAndroidBootstrapError::Vulkan(error));
                    }
                }
            }

            // Create the clear-only render pass used by the first connected
            // presentation path. Guest draw pipelines can later target the
            // same color attachment and swapchain framebuffers.
            let attachment = [vk::AttachmentDescription::default()
                .format(surface_format.format)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .final_layout(vk::ImageLayout::PRESENT_SRC_KHR)];
            let color_reference = vk::AttachmentReference::default()
                .attachment(0)
                .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
            let subpass = vk::SubpassDescription::default()
                .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
                .color_attachments(std::slice::from_ref(&color_reference));
            let dependency = [vk::SubpassDependency::default()
                .src_subpass(vk::SUBPASS_EXTERNAL)
                .dst_subpass(0)
                .src_stage_mask(vk::PipelineStageFlags::TOP_OF_PIPE)
                .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)];
            let render_pass_info = vk::RenderPassCreateInfo::default()
                .attachments(&attachment)
                .subpasses(std::slice::from_ref(&subpass))
                .dependencies(&dependency);
            let render_pass = match unsafe { self.device.create_render_pass(&render_pass_info, None) } {
                Ok(render_pass) => render_pass,
                Err(error) => {
                    unsafe {
                        for view in image_views.drain(..) { self.device.destroy_image_view(view, None); }
                        loader.destroy_swapchain(handle, None);
                    }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };

            let mut framebuffers = Vec::with_capacity(image_views.len());
            for view in image_views.iter().copied() {
                let attachments = [view];
                let framebuffer_info = vk::FramebufferCreateInfo::default()
                    .render_pass(render_pass)
                    .attachments(&attachments)
                    .width(extent.width)
                    .height(extent.height)
                    .layers(1);
                match unsafe { self.device.create_framebuffer(&framebuffer_info, None) } {
                    Ok(framebuffer) => framebuffers.push(framebuffer),
                    Err(error) => {
                        unsafe {
                            for framebuffer in framebuffers.drain(..) {
                                self.device.destroy_framebuffer(framebuffer, None);
                            }
                            self.device.destroy_render_pass(render_pass, None);
                            for view in image_views.drain(..) { self.device.destroy_image_view(view, None); }
                            loader.destroy_swapchain(handle, None);
                        }
                        return Err(VulkanAndroidBootstrapError::Vulkan(error));
                    }
                }
            }

            let semaphore_info = vk::SemaphoreCreateInfo::default();
            let mut render_finished_semaphores = Vec::with_capacity(images.len());
            for _ in 0..images.len() {
                match unsafe { self.device.create_semaphore(&semaphore_info, None) } {
                    Ok(semaphore) => render_finished_semaphores.push(semaphore),
                    Err(error) => {
                        unsafe {
                            for semaphore in render_finished_semaphores.drain(..) {
                                self.device.destroy_semaphore(semaphore, None);
                            }
                            for framebuffer in framebuffers.drain(..) {
                                self.device.destroy_framebuffer(framebuffer, None);
                            }
                            self.device.destroy_render_pass(render_pass, None);
                            for view in image_views.drain(..) { self.device.destroy_image_view(view, None); }
                            loader.destroy_swapchain(handle, None);
                        }
                        return Err(VulkanAndroidBootstrapError::Vulkan(error));
                    }
                }
            }

            let info = SwapchainInfo {
                format: surface_format.format,
                color_space: surface_format.color_space,
                extent,
                image_count: images.len() as u32,
                present_mode: vk::PresentModeKHR::FIFO,
            };
            let replacement = AndroidVulkanSwapchain {
                device: Arc::clone(&self.device),
                loader,
                handle,
                images,
                image_views,
                render_pass,
                framebuffers,
                render_finished_semaphores,
                supports_transfer_dst,
                info,
            };
            self.swapchain = Some(replacement);
            Ok(info)
        }

        pub fn swapchain_info(&self) -> Option<SwapchainInfo> {
            self.swapchain.as_ref().map(|swapchain| swapchain.info)
        }

        pub fn swapchain_images(&self) -> Option<&[vk::Image]> {
            self.swapchain.as_ref().map(|swapchain| swapchain.images.as_slice())
        }

        pub fn swapchain_image_views(&self) -> Option<&[vk::ImageView]> {
            self.swapchain.as_ref().map(|swapchain| swapchain.image_views.as_slice())
        }

        pub fn graphics_device_limits(&self) -> GraphicsDeviceLimits {
            self.graphics_limits
        }

        /// Creates a device-owned graphics executor bound to this VkDevice.
        /// Callers must drop the executor before dropping VulkanAndroidDevice.
        pub fn create_graphics_draw_executor(
            &self,
            initial_upload_capacity: u64,
        ) -> Result<VulkanGraphicsDrawExecutor, VulkanGraphicsExecutorError> {
            VulkanGraphicsDrawExecutor::create_with_logic_op_support(
                Arc::clone(&self.device),
                self.memory_properties,
                self.non_coherent_atom_size,
                initial_upload_capacity,
                self.logic_op_supported,
            )
        }

        /// Waits until the single in-flight frame fence has signaled on the GPU.
        /// Callers must call this before retiring any `nvdrv` syncpoints tied
        /// to the last submitted draw batch.
        pub fn wait_for_in_flight_frame(&self) -> Result<(), vk::Result> {
            let frame_sync = self.frame_sync.as_ref()
                .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
            if frame_sync.in_flight_fence == vk::Fence::null() {
                return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
            }
            unsafe {
                self.device.wait_for_fences(&[frame_sync.in_flight_fence], true, u64::MAX)
            }
        }

        /// Returns guest pixels only after the frame fence has signaled.
        pub fn clear_guest_render_target_cache(&mut self) {
            self.cached_guest_targets.clear();
        }

        /// Return every distinct guest attachment set's pixels after the
        /// shared frame fence signals. Resources are retained in a small
        /// device-local cache for reuse by the next guest frame.
        pub fn take_completed_guest_target_readbacks(
            &mut self,
        ) -> Result<Option<Vec<GuestRenderTargetReadback>>, vk::Result> {
            if self.in_flight_guest_targets.is_empty() {
                return Ok(None);
            }
            self.wait_for_in_flight_frame()?;

            // Read every resource before moving any out of the in-flight owner.
            // A failed mapping/invalidate must leave all VkImages pinned.
            let mut readbacks = Vec::new();
            readbacks.try_reserve_exact(self.in_flight_guest_targets.len())
                .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            for resources in &self.in_flight_guest_targets {
                readbacks.push(resources.readback()?);
            }
            let completed = core::mem::take(&mut self.in_flight_guest_targets);
            self.cached_guest_targets.extend(completed);
            while self.cached_guest_targets.len() > MAX_CACHED_GUEST_TARGET_SETS
                || self.cached_guest_targets.iter()
                    .map(|resource| resource.transfer_size)
                    .sum::<u64>() > MAX_CACHED_GUEST_TARGET_TRANSFER_BYTES
            {
                if self.cached_guest_targets.is_empty() {
                    break;
                }
                drop(self.cached_guest_targets.remove(0));
            }
            Ok(Some(readbacks))
        }

        /// Acquires one FIFO swapchain image, clears the color attachment,
        /// invokes `record_draws` inside the active render pass, submits on the
        /// graphics queue, and presents on the selected present queue, reporting
        /// explicitly whether `vkQueueSubmit` accepted the command buffer.
        pub fn present_frame_with_recorder_tracked<F>(
            &mut self,
            clear_color: [f32; 4],
            mut record_draws: F,
        ) -> Result<super::SwapchainPresentOutcome, super::SwapchainPresentError>
        where
            F: FnMut(
                vk::CommandBuffer,
                vk::Format,
                vk::RenderPass,
                vk::Extent2D,
            ) -> Result<(), vk::Result>,
        {
            let unsubmitted = |error: vk::Result| super::SwapchainPresentError {
                error,
                submitted: false,
            };
            if clear_color.iter().any(|component| !component.is_finite()) {
                return Err(unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT));
            }
            let frame_sync = self.frame_sync.as_mut()
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED))?;
            if frame_sync.in_flight_fence == vk::Fence::null() {
                return Err(unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED));
            }
            let swapchain = self.swapchain.as_ref()
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED))?;

            unsafe {
                self.device
                    .wait_for_fences(&[frame_sync.in_flight_fence], true, u64::MAX)
                    .map_err(unsubmitted)?;
            }

            let (image_index, acquire_suboptimal) = match unsafe {
                swapchain.loader.acquire_next_image(
                    swapchain.handle,
                    u64::MAX,
                    frame_sync.image_available,
                    vk::Fence::null(),
                )
            } {
                Ok(acquired) => acquired,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    return Ok(super::SwapchainPresentOutcome {
                        status: super::SwapchainPresentStatus::OutOfDate,
                        submitted: false,
                    });
                }
                Err(error) => return Err(unsubmitted(error)),
            };
            let image_index_usize = image_index as usize;
            let framebuffer = match swapchain.framebuffers.get(image_index_usize).copied() {
                Some(framebuffer) => framebuffer,
                None => {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(
                        recovery.err().unwrap_or(vk::Result::ERROR_VALIDATION_FAILED_EXT),
                    ));
                }
            };
            let render_finished = match swapchain.render_finished_semaphores
                .get(image_index_usize).copied()
            {
                Some(semaphore) => semaphore,
                None => {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(
                        recovery.err().unwrap_or(vk::Result::ERROR_VALIDATION_FAILED_EXT),
                    ));
                }
            };

            if let Err(error) = unsafe {
                self.device.reset_command_pool(
                    frame_sync.command_pool,
                    vk::CommandPoolResetFlags::empty(),
                )
            } {
                let recovery = frame_sync.recover_after_acquire_failure();
                return Err(unsubmitted(recovery.err().unwrap_or(error)));
            }
            if let Err(error) = unsafe {
                self.device.begin_command_buffer(
                    frame_sync.command_buffer,
                    &vk::CommandBufferBeginInfo::default(),
                )
            } {
                let recovery = frame_sync.recover_after_acquire_failure();
                return Err(unsubmitted(recovery.err().unwrap_or(error)));
            }

            unsafe {
                let clear_values = [vk::ClearValue {
                    color: vk::ClearColorValue { float32: clear_color },
                }];
                let render_pass_begin = vk::RenderPassBeginInfo::default()
                    .render_pass(swapchain.render_pass)
                    .framebuffer(framebuffer)
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: swapchain.info.extent,
                    })
                    .clear_values(&clear_values);
                self.device.cmd_begin_render_pass(
                    frame_sync.command_buffer,
                    &render_pass_begin,
                    vk::SubpassContents::INLINE,
                );
                let record_result = record_draws(
                    frame_sync.command_buffer,
                    swapchain.info.format,
                    swapchain.render_pass,
                    swapchain.info.extent,
                );
                self.device.cmd_end_render_pass(frame_sync.command_buffer);
                if let Err(record_error) = record_result {
                    let _ = self.device.end_command_buffer(frame_sync.command_buffer);
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(recovery.err().unwrap_or(record_error)));
                }
                if let Err(error) = self.device.end_command_buffer(frame_sync.command_buffer) {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(recovery.err().unwrap_or(error)));
                }
                if let Err(error) = self.device.reset_fences(&[frame_sync.in_flight_fence]) {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(recovery.err().unwrap_or(error)));
                }

                let wait_semaphores = [frame_sync.image_available];
                let wait_stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
                let command_buffers = [frame_sync.command_buffer];
                let signal_semaphores = [render_finished];
                let submit = [vk::SubmitInfo::default()
                    .wait_semaphores(&wait_semaphores)
                    .wait_dst_stage_mask(&wait_stages)
                    .command_buffers(&command_buffers)
                    .signal_semaphores(&signal_semaphores)];
                if let Err(submit_error) = self.device.queue_submit(
                    self.graphics_queue,
                    &submit,
                    frame_sync.in_flight_fence,
                ) {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(recovery.err().unwrap_or(submit_error)));
                }

                // From this point on, `in_flight_fence` tracks live GPU work.
                let swapchains = [swapchain.handle];
                let image_indices = [image_index];
                let present_waits = [render_finished];
                let present_info = vk::PresentInfoKHR::default()
                    .wait_semaphores(&present_waits)
                    .swapchains(&swapchains)
                    .image_indices(&image_indices);
                let present_suboptimal = match swapchain.loader.queue_present(
                    self.present_queue,
                    &present_info,
                ) {
                    Ok(suboptimal) => suboptimal,
                    Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                        return Ok(super::SwapchainPresentOutcome {
                            status: super::SwapchainPresentStatus::OutOfDate,
                            submitted: true,
                        });
                    }
                    Err(error) => {
                        return Err(super::SwapchainPresentError {
                            error,
                            submitted: true,
                        });
                    }
                };
                let status = if acquire_suboptimal || present_suboptimal {
                    super::SwapchainPresentStatus::Suboptimal
                } else {
                    super::SwapchainPresentStatus::Presented
                };
                Ok(super::SwapchainPresentOutcome {
                    status,
                    submitted: true,
                })
            }
        }

        /// Acquires one FIFO swapchain image, clears the color attachment,
        /// invokes `record_draws` inside the active render pass, submits on the
        /// graphics queue, and presents on the selected present queue.
        pub fn present_frame_with_recorder<F>(
            &mut self,
            clear_color: [f32; 4],
            record_draws: F,
        ) -> Result<super::SwapchainPresentStatus, vk::Result>
        where
            F: FnMut(
                vk::CommandBuffer,
                vk::Format,
                vk::RenderPass,
                vk::Extent2D,
            ) -> Result<(), vk::Result>,
        {
            self.present_frame_with_recorder_tracked(clear_color, record_draws)
                .map(|outcome| outcome.status)
                .map_err(|err| err.error)
        }

        /// Acquires one FIFO swapchain image, records a color clear, submits it
        /// on the graphics queue, and presents it on the selected present queue.
        pub fn present_clear_frame(
            &mut self,
            clear_color: [f32; 4],
        ) -> Result<super::SwapchainPresentStatus, vk::Result> {
            self.present_frame_with_recorder(clear_color, |_, _, _, _| Ok(()))
        }

        /// Tracked variant of `present_clear_frame` returning whether the GPU
        /// accepted the command buffer (`in_flight_fence` attached).
        pub fn present_clear_frame_tracked(
            &mut self,
            clear_color: [f32; 4],
        ) -> Result<super::SwapchainPresentOutcome, super::SwapchainPresentError> {
            self.present_frame_with_recorder_tracked(clear_color, |_, _, _, _| Ok(()))
        }

        /// Executes one validated, staged Maxwell graphics draw batch inside
        /// the swapchain color render pass and presents via FIFO, returning
        /// explicitly whether `vkQueueSubmit` accepted the batch.
        pub fn present_graphics_draws_tracked(
            &mut self,
            clear_color: [f32; 4],
            executor: &mut VulkanGraphicsDrawExecutor,
            batch: &StagedGraphicsDrawBatch,
        ) -> Result<super::SwapchainPresentOutcome, super::SwapchainPresentError> {
            let mut executor_error: Option<VulkanGraphicsExecutorError> = None;
            let status = self.present_frame_with_recorder_tracked(
                clear_color,
                |cmd, format, render_pass, extent| {
                    match executor.record_draws(cmd, format, render_pass, extent, batch) {
                        Ok(()) => Ok(()),
                        Err(error) => {
                            let vk_err = match &error {
                                VulkanGraphicsExecutorError::Vulkan(err) => *err,
                                _ => vk::Result::ERROR_VALIDATION_FAILED_EXT,
                            };
                            executor_error = Some(error);
                            Err(vk_err)
                        }
                    }
                },
            );
            match (status, executor_error) {
                (Ok(outcome), None) => Ok(outcome),
                (Err(err), _) => Err(err),
                (Ok(_), Some(VulkanGraphicsExecutorError::Vulkan(error))) => {
                    Err(super::SwapchainPresentError {
                        error,
                        submitted: false,
                    })
                }
                (Ok(_), Some(_)) => Err(super::SwapchainPresentError {
                    error: vk::Result::ERROR_VALIDATION_FAILED_EXT,
                    submitted: false,
                }),
            }
        }

        pub fn present_graphics_draws_with_native_buffers_tracked(
            &mut self,
            _clear_color: [f32; 4],
            executor: &mut VulkanGraphicsDrawExecutor,
            batch: &StagedGraphicsDrawBatch,
            native_buffers: &[crate::maxwell_vulkan_graphics_pipeline::NativeGpuBufferBinding],
        ) -> Result<super::SwapchainPresentOutcome, super::SwapchainPresentError> {
            let unsubmitted = |error| super::SwapchainPresentError { error, submitted: false };
            if !self.in_flight_guest_targets.is_empty() {
                return Err(unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED));
            }
            if batch.draws.is_empty() {
                return Err(unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT));
            }

            // Each draw points at the exact snapshot captured at its command
            // boundary. Build an ordered table of unique snapshots and retain
            // an index for every draw; this preserves A -> B -> A render-pass
            // ordering while allocating one native attachment set per unique A/B.
            let mut target_snapshots = Vec::<Arc<GuestRenderTargetMemorySnapshot>>::new();
            let mut draw_target_indices = Vec::<usize>::new();
            target_snapshots.try_reserve_exact(batch.draws.len())
                .map_err(|_| unsubmitted(vk::Result::ERROR_OUT_OF_HOST_MEMORY))?;
            draw_target_indices.try_reserve_exact(batch.draws.len())
                .map_err(|_| unsubmitted(vk::Result::ERROR_OUT_OF_HOST_MEMORY))?;
            for draw in &batch.draws {
                let target = draw.render_target.as_ref()
                    .ok_or_else(|| unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED))?;
                let snapshot = draw.render_target_memory.as_ref()
                    .ok_or_else(|| unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT))?;
                if target.colors.is_empty()
                    || target.colors.len() != snapshot.colors.len()
                    || target.colors.iter().zip(&snapshot.colors)
                        .any(|(target, memory)| *target != memory.target)
                    || target.depth != snapshot.depth.as_ref().map(|depth| depth.target)
                {
                    return Err(unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED));
                }
                let index = match target_snapshots.iter()
                    .position(|existing| Arc::ptr_eq(existing, snapshot))
                {
                    Some(index) => index,
                    None => {
                        let index = target_snapshots.len();
                        target_snapshots.push(Arc::clone(snapshot));
                        index
                    }
                };
                draw_target_indices.push(index);
            }

            let swapchain = self.swapchain.as_ref()
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED))?;
            if !swapchain.supports_transfer_dst {
                return Err(unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED));
            }
            let max_color_attachments = unsafe {
                self.instance.get_physical_device_properties(self.physical_device)
            }.limits.max_color_attachments as usize;

            // Validate every distinct attachment set before allocating Vulkan
            // objects or beginning command recording.
            for snapshot in &target_snapshots {
                let target = snapshot.colors.first()
                    .ok_or_else(|| unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED))?.target;
                let required_color_attachment_count = snapshot.colors.iter()
                    .map(|color| usize::from(color.target.index) + 1)
                    .max().unwrap_or(0);
                if required_color_attachment_count == 0
                    || required_color_attachment_count > max_color_attachments
                {
                    return Err(unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED));
                }
                for color in &snapshot.colors {
                    let color_features = unsafe {
                        self.instance.get_physical_device_format_properties(
                            self.physical_device, color.target.format.vk_format,
                        ).optimal_tiling_features
                    };
                    if !color_features.contains(
                        vk::FormatFeatureFlags::COLOR_ATTACHMENT
                            | vk::FormatFeatureFlags::TRANSFER_SRC
                            | vk::FormatFeatureFlags::TRANSFER_DST,
                    ) {
                        return Err(unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED));
                    }
                }
                if let Some(depth) = snapshot.depth.as_ref() {
                    let features = unsafe {
                        self.instance.get_physical_device_format_properties(
                            self.physical_device, depth.target.format.vk_format,
                        ).optimal_tiling_features
                    };
                    if !features.contains(
                        vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT
                            | vk::FormatFeatureFlags::TRANSFER_SRC
                            | vk::FormatFeatureFlags::TRANSFER_DST,
                    ) {
                        return Err(unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED));
                    }
                }
                if snapshot.colors.iter().any(|color| {
                    color.target.width != target.width || color.target.height != target.height
                }) {
                    return Err(unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED));
                }
            }

            // Take matching cached target sets or create them. The per-frame
            // working set is bounded by the staging layer's 128 MiB attachment
            // snapshot budget; excess long-lived cache entries are evicted on
            // fence retirement.
            let mut resources = Vec::<GuestTargetFrameResources>::new();
            resources.try_reserve_exact(target_snapshots.len())
                .map_err(|_| unsubmitted(vk::Result::ERROR_OUT_OF_HOST_MEMORY))?;
            for snapshot in &target_snapshots {
                let cached_index = self.cached_guest_targets.iter()
                    .position(|cached| cached.target_matches(snapshot));
                let resource = if let Some(index) = cached_index {
                    let mut cached = self.cached_guest_targets.remove(index);
                    cached.update_upload_data(snapshot).map_err(unsubmitted)?;
                    cached
                } else {
                    GuestTargetFrameResources::create(
                        Arc::clone(&self.device),
                        &self.memory_properties,
                        snapshot,
                    ).map_err(unsubmitted)?
                };
                resources.push(resource);
            }

            let frame_sync = self.frame_sync.as_mut()
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED))?;
            if frame_sync.in_flight_fence == vk::Fence::null() {
                return Err(unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED));
            }
            unsafe {
                self.device.wait_for_fences(&[frame_sync.in_flight_fence], true, u64::MAX)
                    .map_err(unsubmitted)?;
            }

            let (image_index, acquire_suboptimal) = match unsafe {
                swapchain.loader.acquire_next_image(
                    swapchain.handle, u64::MAX, frame_sync.image_available, vk::Fence::null(),
                )
            } {
                Ok(acquired) => acquired,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(super::SwapchainPresentOutcome {
                    status: super::SwapchainPresentStatus::OutOfDate,
                    submitted: false,
                }),
                Err(error) => return Err(unsubmitted(error)),
            };
            let image = match swapchain.images.get(image_index as usize).copied() {
                Some(image) => image,
                None => {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(recovery.err()
                        .unwrap_or(vk::Result::ERROR_VALIDATION_FAILED_EXT)));
                }
            };
            let render_finished = match swapchain.render_finished_semaphores.get(image_index as usize).copied() {
                Some(semaphore) => semaphore,
                None => {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(recovery.err()
                        .unwrap_or(vk::Result::ERROR_VALIDATION_FAILED_EXT)));
                }
            };
            if let Err(error) = unsafe {
                self.device.reset_command_pool(
                    frame_sync.command_pool,
                    vk::CommandPoolResetFlags::empty(),
                )
            } {
                let recovery = frame_sync.recover_after_acquire_failure();
                return Err(unsubmitted(recovery.err().unwrap_or(error)));
            }
            if let Err(error) = unsafe {
                self.device.begin_command_buffer(
                    frame_sync.command_buffer,
                    &vk::CommandBufferBeginInfo::default(),
                )
            } {
                let recovery = frame_sync.recover_after_acquire_failure();
                return Err(unsubmitted(recovery.err().unwrap_or(error)));
            }

            // Upload each unique guest surface once, then execute contiguous
            // target-specific draw ranges in original guest command order.
            for resource in &resources {
                resource.record_upload(frame_sync.command_buffer);
            }
            let mut used_target_sets = vec![false; resources.len()];
            let mut final_target_index = None;
            let mut start = 0usize;
            while start < batch.draws.len() {
                let target_index = draw_target_indices[start];
                let mut end = start + 1;
                while end < batch.draws.len()
                    && draw_target_indices[end] == target_index
                {
                    end += 1;
                }
                let resource = resources.get(target_index)
                    .ok_or_else(|| unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT))?;
                if used_target_sets[target_index] {
                    resource.record_resume_attachment(frame_sync.command_buffer);
                }
                let render_begin = vk::RenderPassBeginInfo::default()
                    .render_pass(resource.render_pass)
                    .framebuffer(resource.framebuffer)
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: resource.extent,
                    });
                unsafe {
                    self.device.cmd_begin_render_pass(
                        frame_sync.command_buffer,
                        &render_begin,
                        vk::SubpassContents::INLINE,
                    );
                }
                let depth_format = resource.depth_info.map(|info| info.vk_format);
                let draw_result = executor.record_draws_with_native_buffers_for_guest_target_range(
                    frame_sync.command_buffer,
                    &resource.color_formats,
                    depth_format,
                    resource.render_pass,
                    resource.extent,
                    batch,
                    start..end,
                    native_buffers,
                );
                unsafe { self.device.cmd_end_render_pass(frame_sync.command_buffer); }
                if let Err(error) = draw_result {
                    let error_code = match error {
                        VulkanGraphicsExecutorError::Vulkan(result) => result,
                        _ => vk::Result::ERROR_VALIDATION_FAILED_EXT,
                    };
                    let _ = unsafe { self.device.end_command_buffer(frame_sync.command_buffer) };
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(recovery.err().unwrap_or(error_code)));
                }
                used_target_sets[target_index] = true;
                final_target_index = Some(target_index);
                start = end;
            }

            for (resource, used) in resources.iter().zip(&used_target_sets) {
                if !used {
                    return Err(unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT));
                }
                resource.record_readback(frame_sync.command_buffer);
            }

            let swapchain_range = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .base_mip_level(0).level_count(1)
                .base_array_layer(0).layer_count(1);
            let to_transfer = [vk::ImageMemoryBarrier::default()
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(swapchain_range)
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)];
            unsafe {
                self.device.cmd_pipeline_barrier(
                    frame_sync.command_buffer,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[], &[], &to_transfer,
                );
            }

            let source_resource = resources.get(final_target_index
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT))?)
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT))?;
            let source_extent = source_resource.extent;
            let destination_extent = swapchain.info.extent;
            let presentation_color = source_resource.colors.first()
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED))?;
            if presentation_color.format() == swapchain.info.format && source_extent == destination_extent {
                let region = [vk::ImageCopy::default()
                    .src_subresource(vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(0).base_array_layer(0).layer_count(1))
                    .dst_subresource(vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(0).base_array_layer(0).layer_count(1))
                    .extent(vk::Extent3D {
                        width: source_extent.width,
                        height: source_extent.height,
                        depth: 1,
                    })];
                unsafe {
                    self.device.cmd_copy_image(
                        frame_sync.command_buffer,
                        presentation_color.image(),
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &region,
                    );
                }
            } else {
                let source_features = unsafe {
                    self.instance.get_physical_device_format_properties(
                        self.physical_device, presentation_color.format(),
                    ).optimal_tiling_features
                };
                let destination_features = unsafe {
                    self.instance.get_physical_device_format_properties(
                        self.physical_device, swapchain.info.format,
                    ).optimal_tiling_features
                };
                if !source_features.contains(vk::FormatFeatureFlags::BLIT_SRC)
                    || !destination_features.contains(vk::FormatFeatureFlags::BLIT_DST)
                {
                    let _ = unsafe { self.device.end_command_buffer(frame_sync.command_buffer) };
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(unsubmitted(recovery.err()
                        .unwrap_or(vk::Result::ERROR_FORMAT_NOT_SUPPORTED)));
                }
                let region = [vk::ImageBlit::default()
                    .src_subresource(vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(0).base_array_layer(0).layer_count(1))
                    .src_offsets([
                        vk::Offset3D { x: 0, y: 0, z: 0 },
                        vk::Offset3D {
                            x: source_extent.width as i32,
                            y: source_extent.height as i32,
                            z: 1,
                        },
                    ])
                    .dst_subresource(vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(0).base_array_layer(0).layer_count(1))
                    .dst_offsets([
                        vk::Offset3D { x: 0, y: 0, z: 0 },
                        vk::Offset3D {
                            x: destination_extent.width as i32,
                            y: destination_extent.height as i32,
                            z: 1,
                        },
                    ])];
                unsafe {
                    self.device.cmd_blit_image(
                        frame_sync.command_buffer,
                        presentation_color.image(),
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &region,
                        vk::Filter::NEAREST,
                    );
                }
            }
            let to_present = [vk::ImageMemoryBarrier::default()
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(swapchain_range)
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)];
            unsafe {
                self.device.cmd_pipeline_barrier(
                    frame_sync.command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    vk::DependencyFlags::empty(),
                    &[], &[], &to_present,
                );
            }

            if let Err(error) = unsafe { self.device.end_command_buffer(frame_sync.command_buffer) } {
                let recovery = frame_sync.recover_after_acquire_failure();
                return Err(unsubmitted(recovery.err().unwrap_or(error)));
            }
            if let Err(error) = unsafe { self.device.reset_fences(&[frame_sync.in_flight_fence]) } {
                let recovery = frame_sync.recover_after_acquire_failure();
                return Err(unsubmitted(recovery.err().unwrap_or(error)));
            }
            let wait_semaphores = [frame_sync.image_available];
            let wait_stages = [vk::PipelineStageFlags::TRANSFER];
            let command_buffers = [frame_sync.command_buffer];
            let signal_semaphores = [render_finished];
            let submit = [vk::SubmitInfo::default()
                .wait_semaphores(&wait_semaphores)
                .wait_dst_stage_mask(&wait_stages)
                .command_buffers(&command_buffers)
                .signal_semaphores(&signal_semaphores)];
            if let Err(error) = unsafe {
                self.device.queue_submit(self.graphics_queue, &submit, frame_sync.in_flight_fence)
            } {
                let recovery = frame_sync.recover_after_acquire_failure();
                return Err(unsubmitted(recovery.err().unwrap_or(error)));
            }
            for resource in &mut resources {
                resource.initialized = true;
            }
            self.in_flight_guest_targets = resources;

            let swapchains = [swapchain.handle];
            let image_indices = [image_index];
            let present_waits = [render_finished];
            let present_info = vk::PresentInfoKHR::default()
                .wait_semaphores(&present_waits)
                .swapchains(&swapchains)
                .image_indices(&image_indices);
            let present_suboptimal = match unsafe {
                swapchain.loader.queue_present(self.present_queue, &present_info)
            } {
                Ok(suboptimal) => suboptimal,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(super::SwapchainPresentOutcome {
                    status: super::SwapchainPresentStatus::OutOfDate,
                    submitted: true,
                }),
                Err(error) => return Err(super::SwapchainPresentError { error, submitted: true }),
            };
            let status = if acquire_suboptimal || present_suboptimal {
                super::SwapchainPresentStatus::Suboptimal
            } else {
                super::SwapchainPresentStatus::Presented
            };
            Ok(super::SwapchainPresentOutcome { status, submitted: true })
        }

    }

    impl Drop for VulkanAndroidDevice {
        fn drop(&mut self) {
            unsafe {
                let device_idle = self.device.device_wait_idle().is_ok();
                // Retire the device-owned native guest resources before destroying
                // their VkDevice. On device loss, abandon wrappers without issuing
                // further dispatch calls; VkDevice teardown reclaims native memory.
                if let Some(manager) = self.gpu_memory_manager.as_mut() {
                    if device_idle {
                        let _ = manager.complete_all_after_device_idle();
                        manager.abandon_backings_for_device_teardown();
                    } else {
                        manager.forget_backings_after_device_loss();
                    }
                }
                drop(self.gpu_memory_manager.take());
                // Guest render targets and transfer buffers are frame-owned
                // children of VkDevice; device idle above makes their teardown safe.
                drop(core::mem::take(&mut self.in_flight_guest_targets));
                drop(core::mem::take(&mut self.cached_guest_targets));
                // Swapchain views and the swapchain itself are device children.
                drop(self.swapchain.take());
                // All Vulkan children must be destroyed before VkDevice.
                drop(self.buffer_memory_backend.take());
                drop(self.frame_sync.take());
                self.surface_loader.destroy_surface(self.surface, None);
                self.device.destroy_device(None);
                self.instance.destroy_instance(None);
            }
        }
    }
}

#[cfg(target_os = "android")]
pub use android::{VulkanAndroidBootstrapError, VulkanAndroidDevice, VulkanAndroidGpuMemoryManager};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphics_compute_present_queue_requirement_is_strict() {
        assert!(queue_supports_graphics_compute_present(
            vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
            true,
        ));
        assert!(!queue_supports_graphics_compute_present(
            vk::QueueFlags::GRAPHICS,
            true,
        ));
        assert!(!queue_supports_graphics_compute_present(
            vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
            false,
        ));
    }

    #[test]
    fn selects_preferred_surface_format() {
        let formats = [
            vk::SurfaceFormatKHR {
                format: vk::Format::R8G8B8A8_UNORM,
                color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
            },
            vk::SurfaceFormatKHR {
                format: vk::Format::B8G8R8A8_UNORM,
                color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
            },
        ];
        assert_eq!(
            select_surface_format(&formats),
            Some(formats[1])
        );
    }

    #[test]
    fn undefined_surface_format_uses_a_concrete_unorm_choice() {
        let formats = [vk::SurfaceFormatKHR {
            format: vk::Format::UNDEFINED,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        }];
        let choice = select_surface_format(&formats).unwrap();
        assert_eq!(choice.format, vk::Format::B8G8R8A8_UNORM);
    }

    #[test]
    fn empty_surface_formats_are_rejected() {
        assert_eq!(select_surface_format(&[]), None);
    }

    #[test]
    fn fixed_surface_extent_wins_over_window_size() {
        let extent = select_surface_extent(
            vk::Extent2D { width: 720, height: 1280 },
            vk::Extent2D { width: 10, height: 10 },
            vk::Extent2D { width: 4096, height: 4096 },
            1080,
            1920,
        );
        assert_eq!(extent, Some(vk::Extent2D { width: 720, height: 1280 }));
    }

    #[test]
    fn image_count_respects_surface_limits() {
        assert_eq!(choose_swapchain_image_count(2, 0), Some(3));
        assert_eq!(choose_swapchain_image_count(2, 2), Some(2));
        assert_eq!(choose_swapchain_image_count(0, 0), Some(1));
        assert_eq!(choose_swapchain_image_count(u32::MAX, 0), None);
    }

    #[test]
    fn chooses_supported_composite_alpha_in_preference_order() {
        let supported =
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED | vk::CompositeAlphaFlagsKHR::INHERIT;
        assert_eq!(
            choose_composite_alpha(supported),
            Some(vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED)
        );
        assert_eq!(choose_composite_alpha(vk::CompositeAlphaFlagsKHR::empty()), None);
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
