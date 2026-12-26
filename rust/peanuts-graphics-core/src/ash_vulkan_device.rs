//! Android Vulkan device, live guest-render path, and tracked presentation.
//!
//! This module owns the Android surface swapchain, Ash buffer-memory backend,
//! and frame command/fence/semaphore resources. It also coordinates staged guest
//! Maxwell draws with the Vulkan graphics executor, guest color/depth attachments,
//! descriptor and pipeline binding, render-pass recording, swapchain blit/present,
//! and fence-associated readback/resource lifetimes. Supported GM20B/NVN behavior
//! remains deliberately bounded; this is not complete game compatibility.

use ash::vk;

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

/// Centered 1:1 presentation region. The copied extent is clipped to the
/// smaller surface; source pixels are never scaled or upsampled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeResolutionBlitRegion {
    pub source_offset: vk::Offset2D,
    pub destination_offset: vk::Offset2D,
    pub extent: vk::Extent2D,
}

pub fn native_resolution_blit_region(
    source: vk::Extent2D,
    destination: vk::Extent2D,
) -> Option<NativeResolutionBlitRegion> {
    if source.width == 0 || source.height == 0
        || destination.width == 0 || destination.height == 0
    {
        return None;
    }
    let width = source.width.min(destination.width);
    let height = source.height.min(destination.height);
    Some(NativeResolutionBlitRegion {
        source_offset: vk::Offset2D {
            x: ((source.width - width) / 2) as i32,
            y: ((source.height - height) / 2) as i32,
        },
        destination_offset: vk::Offset2D {
            x: ((destination.width - width) / 2) as i32,
            y: ((destination.height - height) / 2) as i32,
        },
        extent: vk::Extent2D { width, height },
    })
}

/// Centered aspect-preserving destination region fitting a target aspect ratio
/// (e.g. Nintendo Switch 16:9) inside `destination` without stretching or clipping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AspectFitBlitRegion {
    pub source_extent: vk::Extent2D,
    pub destination_offset: vk::Offset2D,
    pub destination_extent: vk::Extent2D,
}

pub fn aspect_fit_blit_region(
    source: vk::Extent2D,
    destination: vk::Extent2D,
    aspect_num: u64,
    aspect_den: u64,
) -> Option<AspectFitBlitRegion> {
    if source.width == 0
        || source.height == 0
        || destination.width == 0
        || destination.height == 0
        || aspect_num == 0
        || aspect_den == 0
    {
        return None;
    }
    let dst_w = destination.width as u64;
    let dst_h = destination.height as u64;
    // Compare dst_w / dst_h against aspect_num / aspect_den with integer
    // cross-multiplication, then round the fitted edge to the nearest pixel.
    // This keeps the portrait 1080x608 viewport aligned with the Android stage.
    let (fit_w, fit_h) = if dst_w.saturating_mul(aspect_den) >= dst_h.saturating_mul(aspect_num) {
        let h = dst_h;
        let numerator = h.saturating_mul(aspect_num).saturating_add(aspect_den / 2);
        let w = (numerator / aspect_den).clamp(1, dst_w);
        (w as u32, h as u32)
    } else {
        let w = dst_w;
        let numerator = w.saturating_mul(aspect_den).saturating_add(aspect_num / 2);
        let h = (numerator / aspect_num).clamp(1, dst_h);
        (w as u32, h as u32)
    };
    Some(AspectFitBlitRegion {
        source_extent: source,
        destination_offset: vk::Offset2D {
            x: ((destination.width - fit_w) / 2) as i32,
            y: ((destination.height - fit_h) / 2) as i32,
        },
        destination_extent: vk::Extent2D {
            width: fit_w,
            height: fit_h,
        },
    })
}

pub fn abi_self_check() -> bool {
    let fit_a059 = aspect_fit_blit_region(
        vk::Extent2D { width: 1280, height: 720 },
        vk::Extent2D { width: 2400, height: 1080 },
        16,
        9,
    );
    let fit_a059_portrait = aspect_fit_blit_region(
        vk::Extent2D { width: 1280, height: 720 },
        vk::Extent2D { width: 1080, height: 2392 },
        16,
        9,
    );
    let fit_a059_landscape = aspect_fit_blit_region(
        vk::Extent2D { width: 1280, height: 720 },
        vk::Extent2D { width: 2392, height: 1080 },
        16,
        9,
    );
    queue_supports_graphics_compute_present(
        vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
        true,
    ) && !queue_supports_graphics_compute_present(vk::QueueFlags::GRAPHICS, true)
        && !queue_supports_graphics_compute_present(
            vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
            false,
        )
        && fit_a059 == Some(AspectFitBlitRegion {
            source_extent: vk::Extent2D { width: 1280, height: 720 },
            destination_offset: vk::Offset2D { x: 240, y: 0 },
            destination_extent: vk::Extent2D { width: 1920, height: 1080 },
        })
        && fit_a059_portrait == Some(AspectFitBlitRegion {
            source_extent: vk::Extent2D { width: 1280, height: 720 },
            destination_offset: vk::Offset2D { x: 0, y: 892 },
            destination_extent: vk::Extent2D { width: 1080, height: 608 },
        })
        && fit_a059_landscape == Some(AspectFitBlitRegion {
            source_extent: vk::Extent2D { width: 1280, height: 720 },
            destination_offset: vk::Offset2D { x: 236, y: 0 },
            destination_extent: vk::Extent2D { width: 1920, height: 1080 },
        })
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
        && native_resolution_blit_region(
            vk::Extent2D { width: 1280, height: 720 },
            vk::Extent2D { width: 2400, height: 1080 },
        ) == Some(NativeResolutionBlitRegion {
            source_offset: vk::Offset2D { x: 0, y: 0 },
            destination_offset: vk::Offset2D { x: 560, y: 180 },
            extent: vk::Extent2D { width: 1280, height: 720 },
        })
        && native_resolution_blit_region(
            vk::Extent2D { width: 2560, height: 1440 },
            vk::Extent2D { width: 2400, height: 1080 },
        ) == Some(NativeResolutionBlitRegion {
            source_offset: vk::Offset2D { x: 80, y: 180 },
            destination_offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D { width: 2400, height: 1080 },
        })
        && native_resolution_blit_region(
            vk::Extent2D { width: 0, height: 720 },
            vk::Extent2D { width: 2400, height: 1080 },
        ).is_none()
        && is_turnip_driver_name("turnip Mesa driver", "")
        && !is_turnip_driver_name("Qualcomm", "Adreno Vulkan Driver")
}

/// Identifies Mesa Turnip / Freedreno drivers from `VK_KHR_driver_properties`.
pub fn is_turnip_driver_name(driver_name: &str, driver_info: &str) -> bool {
    driver_name.contains("Turnip")
        || driver_name.contains("turnip")
        || driver_info.contains("Turnip")
        || driver_info.contains("turnip")
        || driver_name.contains("freedreno")
        || driver_info.contains("freedreno")
}

#[cfg(target_os = "android")]
mod android {
    use super::{
        choose_composite_alpha, choose_swapchain_image_count,
        queue_supports_graphics_compute_present, select_surface_extent,
        select_surface_format, aspect_fit_blit_region, native_resolution_blit_region, SwapchainInfo,
    };
    use crate::ash_vulkan_memory::{
        create_ash_vulkan_tegra_gpu_memory_manager,
        AshVulkanBufferMemoryBackend, AshVulkanMemoryError,
    };
    use crate::maxwell_texture_upload::{
        OwnedDepthStencilTarget, TextureDeviceCapabilities, TextureUploadError,
        VulkanTextureCache,
    };
    use crate::maxwell_live_draw_resources::{
        plan_guest_render_target_passes, StagedGuestDrawResources,
    };
    use crate::maxwell_render_target::{
        GuestColorTargetMemorySnapshot, GuestDepthTargetMemorySnapshot,
        GuestRenderTargetImageCache, GuestRenderTargetMemorySnapshot,
        GuestRenderTargetReadbackBatch, GuestColorTargetReadback, GuestDepthTargetReadback,
        MAX_GUEST_RENDER_TARGET_FRAME_TRANSFER_BYTES,
        OwnedGuestRenderTargetFramebuffer, OwnedGuestRenderTargetImage,
    };
    use crate::maxwell_vulkan_graphics_pipeline::{
        FrameDrawResourceBinding, GuestConstantBufferUpload, GuestSampledTextureBinding,
        GraphicsDeviceLimits, NativeGpuBufferBinding, StagedGraphicsDrawBatch,
        VulkanGraphicsDrawExecutor, VulkanGraphicsExecutorError,
    };
    use crate::tegra_gpu_memory::TegraGpuMemoryManager;
    use ash::{vk, vk::Handle, Device, Entry, Instance};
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
        NoTransferDestinationUsage,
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
        depth_target: Option<OwnedDepthStencilTarget>,
        render_pass: vk::RenderPass,
        framebuffers: Vec<vk::Framebuffer>,
        // One render-finished semaphore per swapchain image. Reacquiring an
        // image guarantees its previous presentation wait has consumed it.
        render_finished_semaphores: Vec<vk::Semaphore>,
        info: SwapchainInfo,
    }

    /// One mapped host-visible transfer buffer retained until the guest
    /// render-target frame fence signals. It is reused for both initial upload
    /// and post-render readback of the same attachment.
    struct GuestRenderTargetTransferBuffer {
        device: Arc<Device>,
        buffer: vk::Buffer,
        memory: vk::DeviceMemory,
        mapped: *mut u8,
        allocation_size: vk::DeviceSize,
        byte_len: usize,
        coherent: bool,
    }

    impl GuestRenderTargetTransferBuffer {
        fn new(
            device: Arc<Device>,
            memory_properties: &vk::PhysicalDeviceMemoryProperties,
            byte_len: usize,
        ) -> Result<Self, vk::Result> {
            if byte_len == 0 {
                return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
            }
            let size = u64::try_from(byte_len)
                .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            let buffer_info = vk::BufferCreateInfo::default()
                .size(size)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            let buffer = unsafe { device.create_buffer(&buffer_info, None)? };
            let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
            let mut host_visible = None;
            let mut host_coherent = None;
            for index in 0..memory_properties.memory_type_count {
                if requirements.memory_type_bits & (1u32 << index) == 0 {
                    continue;
                }
                let flags = memory_properties.memory_types[index as usize].property_flags;
                if flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE) {
                    host_visible.get_or_insert(index);
                    if flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT) {
                        host_coherent = Some(index);
                        break;
                    }
                }
            }
            let Some(memory_type) = host_coherent.or(host_visible) else {
                unsafe { device.destroy_buffer(buffer, None); }
                return Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY);
            };
            let coherent = host_coherent == Some(memory_type);
            let allocation_info = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type);
            let memory = match unsafe { device.allocate_memory(&allocation_info, None) } {
                Ok(memory) => memory,
                Err(error) => {
                    unsafe { device.destroy_buffer(buffer, None); }
                    return Err(error);
                }
            };
            if let Err(error) = unsafe { device.bind_buffer_memory(buffer, memory, 0) } {
                unsafe {
                    device.free_memory(memory, None);
                    device.destroy_buffer(buffer, None);
                }
                return Err(error);
            }
            let mapped = match unsafe {
                device.map_memory(memory, 0, requirements.size, vk::MemoryMapFlags::empty())
            } {
                Ok(pointer) => pointer.cast::<u8>(),
                Err(error) => {
                    unsafe {
                        device.free_memory(memory, None);
                        device.destroy_buffer(buffer, None);
                    }
                    return Err(error);
                }
            };
            Ok(Self {
                device, buffer, memory, mapped, allocation_size: requirements.size,
                byte_len, coherent,
            })
        }

        fn write(&mut self, bytes: &[u8]) -> Result<(), vk::Result> {
            if bytes.len() != self.byte_len {
                return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
            }
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.mapped, bytes.len());
            }
            if !self.coherent {
                let range = [vk::MappedMemoryRange::default()
                    .memory(self.memory)
                    .offset(0)
                    .size(vk::WHOLE_SIZE)];
                unsafe { self.device.flush_mapped_memory_ranges(&range)?; }
            }
            Ok(())
        }

        fn read_after_fence(&self) -> Result<Vec<u8>, vk::Result> {
            if !self.coherent {
                let range = [vk::MappedMemoryRange::default()
                    .memory(self.memory)
                    .offset(0)
                    .size(vk::WHOLE_SIZE)];
                unsafe { self.device.invalidate_mapped_memory_ranges(&range)?; }
            }
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(self.byte_len)
                .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            bytes.resize(self.byte_len, 0);
            unsafe {
                core::ptr::copy_nonoverlapping(self.mapped, bytes.as_mut_ptr(), self.byte_len);
            }
            Ok(bytes)
        }
    }

    impl Drop for GuestRenderTargetTransferBuffer {
        fn drop(&mut self) {
            unsafe {
                if !self.mapped.is_null() {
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

    struct GuestColorTargetFrameLease {
        /// Shared owner for the captured color/depth snapshot, avoiding a
        /// framebuffer-sized clone for every in-flight target attachment.
        snapshot: Arc<GuestRenderTargetMemorySnapshot>,
        attachment_index: usize,
        image: Arc<OwnedGuestRenderTargetImage>,
        transfer: GuestRenderTargetTransferBuffer,
    }

    /// Split guest depth/stencil data into Vulkan's separate buffer planes.
    /// D24S8 uses a 32-bit depth plane plus one stencil byte per texel; D32S8
    /// uses a 32-bit float plane plus one stencil byte and guest padding.
    fn split_guest_depth_stencil_planes(
        snapshot: &GuestDepthTargetMemorySnapshot,
        width: u32,
        height: u32,
    ) -> Result<(Option<Vec<u8>>, Option<Vec<u8>>), vk::Result> {
        let pixels = usize::try_from(width)
            .ok().and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
        let format = snapshot.target.format.vk_format;
        let (guest_stride, depth_bytes, stencil_offset) = match format {
            vk::Format::D16_UNORM => (2usize, 2usize, None),
            vk::Format::D32_SFLOAT => (4, 4, None),
            vk::Format::D24_UNORM_S8_UINT => (4, 4, Some(3)),
            vk::Format::D32_SFLOAT_S8_UINT => (8, 4, Some(4)),
            vk::Format::S8_UINT => (1, 0, Some(0)),
            _ => return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED),
        };
        let expected = pixels.checked_mul(guest_stride)
            .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
        if snapshot.linear_bytes.len() != expected {
            return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
        }
        let depth_plane = if depth_bytes != 0 {
            let length = pixels.checked_mul(depth_bytes)
                .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            let mut plane = Vec::new();
            plane.try_reserve_exact(length)
                .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            plane.resize(length, 0);
            for pixel in 0..pixels {
                let src = pixel * guest_stride;
                let dst = pixel * depth_bytes;
                plane[dst..dst + depth_bytes]
                    .copy_from_slice(&snapshot.linear_bytes[src..src + depth_bytes]);
            }
            Some(plane)
        } else {
            None
        };
        let stencil_plane = if let Some(offset) = stencil_offset {
            let mut plane = Vec::new();
            plane.try_reserve_exact(pixels)
                .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            plane.resize(pixels, 0);
            for pixel in 0..pixels {
                plane[pixel] = snapshot.linear_bytes[pixel * guest_stride + offset];
            }
            Some(plane)
        } else {
            None
        };
        // Vulkan's D24 depth aspect copies a 32-bit X8_D24 word; its upper
        // byte is undefined, so clear it independently from the stencil plane.
        let mut depth_plane = depth_plane;
        if format == vk::Format::D24_UNORM_S8_UINT {
            if let Some(plane) = depth_plane.as_mut() {
                for pixel in 0..pixels { plane[pixel * 4 + 3] = 0; }
            }
        }
        Ok((depth_plane, stencil_plane))
    }

    fn merge_guest_depth_stencil_planes(
        snapshot: &GuestDepthTargetMemorySnapshot,
        width: u32,
        height: u32,
        depth_plane: Option<&[u8]>,
        stencil_plane: Option<&[u8]>,
    ) -> Result<Vec<u8>, vk::Result> {
        let pixels = usize::try_from(width)
            .ok().and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
        let format = snapshot.target.format.vk_format;
        let (guest_stride, depth_bytes, depth_copy_bytes, stencil_offset) = match format {
            vk::Format::D16_UNORM => (2usize, 2usize, 2usize, None),
            vk::Format::D32_SFLOAT => (4, 4, 4, None),
            vk::Format::D24_UNORM_S8_UINT => (4, 4, 3, Some(3)),
            vk::Format::D32_SFLOAT_S8_UINT => (8, 4, 4, Some(4)),
            vk::Format::S8_UINT => (1, 0, 0, Some(0)),
            _ => return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED),
        };
        let expected = pixels.checked_mul(guest_stride)
            .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
        if snapshot.linear_bytes.len() != expected {
            return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
        }
        if depth_bytes != 0 {
            if depth_plane.is_none_or(|plane| plane.len() != pixels * depth_bytes) {
                return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
            }
        } else if depth_plane.is_some() {
            return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
        }
        if stencil_offset.is_some() {
            if stencil_plane.is_none_or(|plane| plane.len() != pixels) {
                return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
            }
        } else if stencil_plane.is_some() {
            return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
        }
        let mut output = snapshot.linear_bytes.clone();
        for pixel in 0..pixels {
            let base = pixel * guest_stride;
            if depth_copy_bytes != 0 {
                let src = pixel * depth_bytes;
                output[base..base + depth_copy_bytes]
                    .copy_from_slice(&depth_plane.unwrap()[src..src + depth_copy_bytes]);
            }
            if let (Some(offset), Some(plane)) = (stencil_offset, stencil_plane) {
                output[base + offset] = plane[pixel];
            }
        }
        Ok(output)
    }

    struct GuestDepthTargetFrameLease {
        /// Shared parent snapshot retains the depth metadata and mapping
        /// identity without copying its full linear surface bytes.
        snapshot: Arc<GuestRenderTargetMemorySnapshot>,
        image: Arc<OwnedGuestRenderTargetImage>,
        depth_transfer: Option<GuestRenderTargetTransferBuffer>,
        stencil_transfer: Option<GuestRenderTargetTransferBuffer>,
    }

    struct GuestRenderTargetFrameLease {
        framebuffers: Vec<OwnedGuestRenderTargetFramebuffer>,
        colors: Vec<GuestColorTargetFrameLease>,
        depths: Vec<GuestDepthTargetFrameLease>,
        final_color_index: usize,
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
                drop(self.depth_target.take());
                for view in self.image_views.drain(..) {
                    self.device.destroy_image_view(view, None);
                }
                self.loader.destroy_swapchain(self.handle, None);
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
        texture_caps: TextureDeviceCapabilities,
        physical_device_name: String,
        driver_name: String,
        driver_info: String,
        using_custom_loader: bool,
        buffer_memory_backend: Option<AshVulkanBufferMemoryBackend>,
        gpu_memory_manager: Option<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>>,
        swapchain: Option<AndroidVulkanSwapchain>,
        frame_sync: Option<AndroidFrameSync>,
        guest_render_target_in_flight: Option<GuestRenderTargetFrameLease>,
    }

    fn select_depth_format(
        instance: &Instance,
        physical_device: vk::PhysicalDevice,
    ) -> Option<vk::Format> {
        const CANDIDATES: [vk::Format; 3] = [
            vk::Format::D32_SFLOAT,
            vk::Format::D24_UNORM_S8_UINT,
            vk::Format::D16_UNORM,
        ];
        CANDIDATES.into_iter().find(|&format| {
            let props = unsafe {
                instance.get_physical_device_format_properties(physical_device, format)
            };
            props
                .optimal_tiling_features
                .contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT)
        })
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
            unsafe { Self::create_with_loader_addr(native_window, 0) }
        }

        /// Creates a Vulkan device using an optional custom
        /// `PFN_vkGetInstanceProcAddr` address (e.g. from `libadrenotools`
        /// opening Mesa Turnip). Passing `0` uses the linked system loader.
        ///
        /// # Safety
        /// `native_window` must satisfy the same requirements as [`Self::create`].
        /// If `custom_gipa_addr != 0`, it must be a valid
        /// `PFN_vkGetInstanceProcAddr` whose owning library remains loaded for
        /// at least the lifetime of this `VulkanAndroidDevice`.
        pub unsafe fn create_with_loader_addr(
            native_window: NonNull<c_void>,
            custom_gipa_addr: usize,
        ) -> Result<Self, VulkanAndroidBootstrapError> {
            let using_custom_loader = custom_gipa_addr != 0;
            let entry = if using_custom_loader {
                let gipa: vk::PFN_vkGetInstanceProcAddr =
                    unsafe { core::mem::transmute(custom_gipa_addr) };
                unsafe {
                    Entry::from_static_fn(ash::StaticFn {
                        get_instance_proc_addr: gipa,
                    })
                }
            } else {
                Entry::linked()
            };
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
            let max_instance_ver = unsafe { entry.try_enumerate_instance_version() }
                .ok()
                .flatten()
                .unwrap_or(vk::API_VERSION_1_1);
            let requested_api_version = if max_instance_ver >= vk::API_VERSION_1_3 {
                vk::API_VERSION_1_3
            } else {
                vk::API_VERSION_1_1
            };
            let application = vk::ApplicationInfo::default()
                .application_name(c"Peanuts Atmosphere")
                .engine_name(c"Peanuts Rust Runtime")
                .api_version(requested_api_version);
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
            let supported_features =
                unsafe { instance.get_physical_device_features(choice.physical_device) };
            let mut enabled_features = vk::PhysicalDeviceFeatures::default();
            enabled_features.robust_buffer_access = supported_features.robust_buffer_access;
            enabled_features.texture_compression_astc_ldr =
                supported_features.texture_compression_astc_ldr;
            enabled_features.texture_compression_bc = supported_features.texture_compression_bc;
            enabled_features.texture_compression_etc2 =
                supported_features.texture_compression_etc2;
            enabled_features.sampler_anisotropy = supported_features.sampler_anisotropy;
            enabled_features.fill_mode_non_solid = supported_features.fill_mode_non_solid;
            enabled_features.depth_bias_clamp = supported_features.depth_bias_clamp;
            let texture_caps = TextureDeviceCapabilities::from_physical_device(
                &choice.properties,
                &enabled_features,
            );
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
            let (driver_name, driver_info) = {
                let mut name = String::new();
                let mut info = String::new();
                let dev_exts = unsafe {
                    instance.enumerate_device_extension_properties(choice.physical_device)
                };
                if let Ok(exts) = dev_exts {
                    if choice.properties.api_version >= vk::API_VERSION_1_2
                        || has_extension(&exts, c"VK_KHR_driver_properties")
                    {
                        let mut driver_props = vk::PhysicalDeviceDriverProperties::default();
                        let mut props2 =
                            vk::PhysicalDeviceProperties2::default().push_next(&mut driver_props);
                        unsafe {
                            instance.get_physical_device_properties2(
                                choice.physical_device,
                                &mut props2,
                            );
                        }
                        let _ = props2;
                        name = unsafe {
                            CStr::from_ptr(driver_props.driver_name.as_ptr())
                                .to_string_lossy()
                                .into_owned()
                        };
                        info = unsafe {
                            CStr::from_ptr(driver_props.driver_info.as_ptr())
                                .to_string_lossy()
                                .into_owned()
                        };
                    }
                }
                (name, info)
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
                texture_caps,
                physical_device_name,
                driver_name,
                driver_info,
                using_custom_loader,
                buffer_memory_backend: Some(buffer_memory_backend),
                gpu_memory_manager: None,
                swapchain: None,
                frame_sync: Some(frame_sync),
                guest_render_target_in_flight: None,
            })
        }

        pub fn physical_device_name(&self) -> &str {
            &self.physical_device_name
        }

        pub fn driver_name(&self) -> &str {
            &self.driver_name
        }

        pub fn driver_info(&self) -> &str {
            &self.driver_info
        }

        pub fn is_using_custom_loader(&self) -> bool {
            self.using_custom_loader
        }

        pub fn is_turnip_driver(&self) -> bool {
            super::is_turnip_driver_name(&self.driver_name, &self.driver_info)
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

        pub fn texture_device_capabilities(&self) -> TextureDeviceCapabilities {
            self.texture_caps
        }

        /// Creates a device-owned bounded texture/sampler cache for `set = 1`
        /// guest texture uploads. Callers must drop the cache before dropping
        /// `VulkanAndroidDevice`.
        pub fn create_texture_cache(&self) -> Result<VulkanTextureCache, TextureUploadError> {
            VulkanTextureCache::create(
                Arc::clone(&self.device),
                self.memory_properties,
                self.graphics_queue,
                self.graphics_queue_family,
                self.texture_caps,
            )
        }

        /// Creates the bounded guest attachment cache for this Vulkan device.
        /// The caller must drop it before this device is destroyed.
        pub fn create_guest_render_target_cache(&self) -> GuestRenderTargetImageCache {
            GuestRenderTargetImageCache::new(
                Arc::clone(&self.device),
                self.memory_properties,
            )
        }

        /// Copy attachment readbacks after the real frame fence has signaled.
        /// The lease is deliberately retained until the caller successfully
        /// commits these bytes back into the title's process-owned GuestMemory.
        pub fn guest_render_target_readbacks_after_fence(
            &mut self,
        ) -> Result<Option<GuestRenderTargetReadbackBatch>, vk::Result> {
            self.wait_for_in_flight_frame()?;
            let Some(lease) = self.guest_render_target_in_flight.as_ref() else {
                return Ok(None);
            };
            let mut readbacks = GuestRenderTargetReadbackBatch::default();
            readbacks.colors.try_reserve_exact(lease.colors.len())
                .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            readbacks.depths.try_reserve_exact(lease.depths.len())
                .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            for color in &lease.colors {
                readbacks.colors.push(GuestColorTargetReadback {
                    snapshot: Arc::clone(&color.snapshot),
                    attachment_index: color.attachment_index,
                    linear_bytes: color.transfer.read_after_fence()?,
                });
            }
            for depth in &lease.depths {
                let depth_plane = depth.depth_transfer.as_ref()
                    .map(GuestRenderTargetTransferBuffer::read_after_fence)
                    .transpose()?;
                let stencil_plane = depth.stencil_transfer.as_ref()
                    .map(GuestRenderTargetTransferBuffer::read_after_fence)
                    .transpose()?;
                let depth_snapshot = depth.snapshot.depth.as_ref()
                    .ok_or(vk::Result::ERROR_VALIDATION_FAILED_EXT)?;
                readbacks.depths.push(GuestDepthTargetReadback {
                    snapshot: Arc::clone(&depth.snapshot),
                    width: depth.image.extent().width,
                    height: depth.image.extent().height,
                    linear_bytes: merge_guest_depth_stencil_planes(
                        depth_snapshot,
                        depth.image.extent().width,
                        depth.image.extent().height,
                        depth_plane.as_deref(),
                        stencil_plane.as_deref(),
                    )?,
                });
            }
            Ok(Some(readbacks))
        }

        /// Release guest target images/framebuffers/transfer buffers after the
        /// caller has committed their readbacks and the fence is signaled.
        pub fn retire_guest_render_target_resources_after_fence(
            &mut self,
        ) -> Result<(), vk::Result> {
            self.wait_for_in_flight_frame()?;
            self.guest_render_target_in_flight.take();
            Ok(())
        }

        /// Creates a device-owned depth/stencil target matching `format`.
        pub fn create_depth_stencil_target(
            &self,
            width: u32,
            height: u32,
            format: vk::Format,
        ) -> Result<OwnedDepthStencilTarget, TextureUploadError> {
            OwnedDepthStencilTarget::create(
                Arc::clone(&self.device),
                &self.memory_properties,
                vk::Extent2D { width, height },
                format,
            )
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

        /// Rebudget the device-owned guest GPU allocator after Android reports
        /// memory pressure. Live allocations remain accounted and fence-pinned;
        /// a reduced limit blocks further growth until safe releases complete.
        pub fn set_guest_gpu_memory_budget(&self, requested_bytes: u64) -> Option<u64> {
            self.gpu_memory_manager
                .as_ref()
                .map(|manager| manager.set_budget_bytes(requested_bytes))
        }

        /// Current committed Vulkan backing bytes for the active guest GPU allocator.
        pub fn guest_gpu_memory_used_bytes(&self) -> Option<u64> {
            self.gpu_memory_manager.as_ref().map(|manager| manager.stats().used_bytes)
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
            self.create_or_resize_swapchain_with_depth(requested_width, requested_height, false)
        }

        /// Creates or replaces the window swapchain, optionally attaching a
        /// device-local depth/stencil target and depth attachment in the main
        /// render pass (cleared to 1.0 on begin).
        pub fn create_or_resize_swapchain_with_depth(
            &mut self,
            requested_width: u32,
            requested_height: u32,
            enable_depth: bool,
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

            if !capabilities.supported_usage_flags.contains(vk::ImageUsageFlags::TRANSFER_DST) {
                return Err(VulkanAndroidBootstrapError::NoTransferDestinationUsage);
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
            let depth_format = if enable_depth {
                Some(
                    select_depth_format(&self.instance, self.physical_device).ok_or(
                        VulkanAndroidBootstrapError::Vulkan(vk::Result::ERROR_FORMAT_NOT_SUPPORTED),
                    )?,
                )
            } else {
                None
            };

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
            let create_info = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count(image_count)
                .image_format(surface_format.format)
                .image_color_space(surface_format.color_space)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST)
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

            let depth_target = match depth_format {
                Some(format) => match OwnedDepthStencilTarget::create(
                    Arc::clone(&self.device),
                    &self.memory_properties,
                    extent,
                    format,
                ) {
                    Ok(target) => Some(target),
                    Err(err) => {
                        unsafe {
                            for view in image_views.drain(..) {
                                self.device.destroy_image_view(view, None);
                            }
                            loader.destroy_swapchain(handle, None);
                        }
                        let vk_err = match err {
                            TextureUploadError::Vulkan(result) => result,
                            TextureUploadError::NoCompatibleMemoryType => {
                                vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
                            }
                            _ => vk::Result::ERROR_FORMAT_NOT_SUPPORTED,
                        };
                        return Err(VulkanAndroidBootstrapError::Vulkan(vk_err));
                    }
                },
                None => None,
            };

            // Create the render pass matching the swapchain color attachment and
            // optional depth/stencil attachment.
            let mut attachments = Vec::with_capacity(if depth_target.is_some() { 2 } else { 1 });
            attachments.push(
                vk::AttachmentDescription::default()
                    .format(surface_format.format)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(vk::AttachmentLoadOp::CLEAR)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                    .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                    .initial_layout(vk::ImageLayout::UNDEFINED)
                    .final_layout(vk::ImageLayout::PRESENT_SRC_KHR),
            );
            if let Some(depth) = depth_target.as_ref() {
                attachments.push(
                    vk::AttachmentDescription::default()
                        .format(depth.format())
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .load_op(vk::AttachmentLoadOp::CLEAR)
                        .store_op(vk::AttachmentStoreOp::DONT_CARE)
                        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                        .initial_layout(vk::ImageLayout::UNDEFINED)
                        .final_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
                );
            }
            let color_reference = vk::AttachmentReference::default()
                .attachment(0)
                .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
            let depth_reference = vk::AttachmentReference::default()
                .attachment(1)
                .layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
            let mut subpass = vk::SubpassDescription::default()
                .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
                .color_attachments(std::slice::from_ref(&color_reference));
            if depth_target.is_some() {
                subpass = subpass.depth_stencil_attachment(&depth_reference);
            }
            let (dst_stage_mask, dst_access_mask) = if depth_target.is_some() {
                (
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                        | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                        | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                        | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                        | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
                )
            } else {
                (
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                )
            };
            let dependency = [vk::SubpassDependency::default()
                .src_subpass(vk::SUBPASS_EXTERNAL)
                .dst_subpass(0)
                .src_stage_mask(vk::PipelineStageFlags::TOP_OF_PIPE)
                .dst_stage_mask(dst_stage_mask)
                .dst_access_mask(dst_access_mask)];
            let render_pass_info = vk::RenderPassCreateInfo::default()
                .attachments(&attachments)
                .subpasses(std::slice::from_ref(&subpass))
                .dependencies(&dependency);
            let render_pass = match unsafe { self.device.create_render_pass(&render_pass_info, None) } {
                Ok(render_pass) => render_pass,
                Err(error) => {
                    drop(depth_target);
                    unsafe {
                        for view in image_views.drain(..) { self.device.destroy_image_view(view, None); }
                        loader.destroy_swapchain(handle, None);
                    }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };

            let mut framebuffers = Vec::with_capacity(image_views.len());
            for view in image_views.iter().copied() {
                let mut fb_attachments = Vec::with_capacity(if depth_target.is_some() { 2 } else { 1 });
                fb_attachments.push(view);
                if let Some(depth) = depth_target.as_ref() {
                    fb_attachments.push(depth.image_view());
                }
                let framebuffer_info = vk::FramebufferCreateInfo::default()
                    .render_pass(render_pass)
                    .attachments(&fb_attachments)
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
                        }
                        drop(depth_target);
                        unsafe {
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
                        }
                        drop(depth_target);
                        unsafe {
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
                depth_target,
                render_pass,
                framebuffers,
                render_finished_semaphores,
                info,
            };
            self.swapchain = Some(replacement);
            Ok(info)
        }

        pub fn swapchain_info(&self) -> Option<SwapchainInfo> {
            self.swapchain.as_ref().map(|swapchain| swapchain.info)
        }

        pub fn swapchain_depth_format(&self) -> Option<vk::Format> {
            self.swapchain
                .as_ref()
                .and_then(|swapchain| swapchain.depth_target.as_ref().map(OwnedDepthStencilTarget::format))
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
            self.create_graphics_draw_executor_with_cache(initial_upload_capacity, &[])
        }

        pub fn create_graphics_draw_executor_with_cache(
            &self,
            initial_upload_capacity: u64,
            initial_cache_bytes: &[u8],
        ) -> Result<VulkanGraphicsDrawExecutor, VulkanGraphicsExecutorError> {
            VulkanGraphicsDrawExecutor::create_with_pipeline_cache(
                Arc::clone(&self.device),
                self.memory_properties,
                self.non_coherent_atom_size,
                initial_upload_capacity,
                initial_cache_bytes,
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
                let clear_values_storage = [
                    vk::ClearValue {
                        color: vk::ClearColorValue { float32: clear_color },
                    },
                    vk::ClearValue {
                        depth_stencil: vk::ClearDepthStencilValue {
                            depth: 1.0,
                            stencil: 0,
                        },
                    },
                ];
                let clear_values = if swapchain.depth_target.is_some() {
                    &clear_values_storage[..]
                } else {
                    &clear_values_storage[..1]
                };
                let render_pass_begin = vk::RenderPassBeginInfo::default()
                    .render_pass(swapchain.render_pass)
                    .framebuffer(framebuffer)
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: swapchain.info.extent,
                    })
                    .clear_values(clear_values);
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

        /// Execute guest draws against their translated guest color/depth
        /// attachments. Target changes are preserved in submission order
        /// (including A -> B -> A), and the last guest color target is blitted
        /// to the Android swapchain. Readback buffers and framebuffer/image
        /// pins remain owned by this device until the fence-gated title
        /// writeback path explicitly retires them.
        pub fn present_guest_render_target_draws_tracked(
            &mut self,
            executor: &mut VulkanGraphicsDrawExecutor,
            mut texture_cache: Option<&mut VulkanTextureCache>,
            target_cache: &mut GuestRenderTargetImageCache,
            batch: &StagedGraphicsDrawBatch,
            draw_resources: &[Option<StagedGuestDrawResources>],
            native_buffers: &[NativeGpuBufferBinding],
        ) -> Result<super::SwapchainPresentOutcome, super::SwapchainPresentError> {
            let unsubmitted = |error: vk::Result| super::SwapchainPresentError {
                error,
                submitted: false,
            };
            if batch.draws.is_empty() {
                return self.present_clear_frame_tracked([0.0, 0.0, 0.0, 1.0]);
            }
            if self.guest_render_target_in_flight.is_some() {
                return Err(unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT));
            }
            if draw_resources.len() != batch.draws.len()
                || draw_resources.iter().any(Option::is_none)
            {
                return Err(unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT));
            }
            if batch.draws.len() > 4096 {
                return Err(unsubmitted(vk::Result::ERROR_OUT_OF_HOST_MEMORY));
            }

            let target_snapshot_owners: Vec<Option<Arc<GuestRenderTargetMemorySnapshot>>> =
                draw_resources.iter().map(|entry| {
                    entry.as_ref().and_then(|resources| {
                        resources.render_targets.as_ref().map(Arc::clone)
                    })
                }).collect();
            let snapshots: Vec<Option<&GuestRenderTargetMemorySnapshot>> =
                target_snapshot_owners.iter().map(|snapshot| snapshot.as_deref()).collect();
            let pass_plan = plan_guest_render_target_passes(&snapshots)
                .map_err(|_| unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT))?;
            if pass_plan.is_empty() {
                return Err(unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT));
            }

            let swapchain = self.swapchain.as_ref()
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED))?;
            let swapchain_image_count = swapchain.images.len();
            if swapchain_image_count == 0 {
                return Err(unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED));
            }
            let swapchain_format = swapchain.info.format;
            let swapchain_extent = swapchain.info.extent;
            let swapchain_format_features = unsafe {
                self.instance.get_physical_device_format_properties(
                    self.physical_device, swapchain_format,
                ).optimal_tiling_features
            };
            if !swapchain_format_features.contains(
                vk::FormatFeatureFlags::BLIT_DST | vk::FormatFeatureFlags::TRANSFER_DST,
            ) {
                return Err(unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED));
            }

            if let Err(error) = Self::validate_native_batch_for_live_frame(batch, native_buffers) {
                return Err(unsubmitted(match error {
                    VulkanGraphicsExecutorError::Vulkan(result) => result,
                    _ => vk::Result::ERROR_VALIDATION_FAILED_EXT,
                }));
            }

            // Resolve each draw's texture/sampler resources before recording.
            // Texture uploads use their own bounded synchronous upload path;
            // the resulting descriptor images remain cache-owned until device
            // teardown (the existing cache lease rules continue to apply).
            let mut uploaded_textures: Vec<Vec<GuestSampledTextureBinding>> =
                Vec::with_capacity(draw_resources.len());
            for resources in draw_resources.iter().flatten() {
                let mut bindings = Vec::new();
                if !resources.textures.is_empty() {
                    let cache = texture_cache.as_deref_mut()
                        .ok_or_else(|| unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED))?;
                    bindings.reserve(resources.textures.len());
                    for texture in &resources.textures {
                        let (image_lease, _, _) = cache.get_or_upload_image_2d(
                            texture.session_identity,
                            texture.source_identity,
                            texture.tic_words,
                            texture.content_revision,
                            &texture.guest_bytes,
                        ).map_err(|error| match error {
                            TextureUploadError::Vulkan(result) => unsubmitted(result),
                            TextureUploadError::NoCompatibleMemoryType
                            | TextureUploadError::TextureCacheFull
                            | TextureUploadError::SamplerCacheFull
                            | TextureUploadError::UploadBudgetExceeded => {
                                unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
                            }
                            _ => unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED),
                        })?;
                        let sampler = cache.get_or_create_sampler(texture.tsc_words)
                            .map_err(|error| match error {
                                TextureUploadError::Vulkan(result) => unsubmitted(result),
                                TextureUploadError::SamplerCacheFull => {
                                    unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
                                }
                                _ => unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED),
                            })?;
                        let image_view = image_lease.image_view();
                        bindings.push(GuestSampledTextureBinding {
                            slot: texture.slot,
                            image_view,
                            sampler,
                            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            image_lease,
                        });
                    }
                }
                uploaded_textures.push(bindings);
            }

            let cbuf_vecs: Vec<Vec<GuestConstantBufferUpload<'_>>> = draw_resources
                .iter()
                .map(|entry| {
                    entry.as_ref().map_or_else(Vec::new, |resources| {
                        resources.constant_buffers.iter().map(|constant_buffer| {
                            GuestConstantBufferUpload {
                                binding: constant_buffer.binding,
                                bytes: constant_buffer.bytes.as_slice(),
                            }
                        }).collect()
                    })
                })
                .collect();
            let per_draw: Vec<Option<FrameDrawResourceBinding<'_>>> = draw_resources
                .iter()
                .enumerate()
                .map(|(index, entry)| entry.as_ref().map(|resources| FrameDrawResourceBinding {
                    guest_shaders: &resources.shaders,
                    constant_buffers: &cbuf_vecs[index],
                    textures: &uploaded_textures[index],
                    depth_state: resources.depth_state,
                    stencil_state: resources.stencil_state,
                    raster_state: resources.raster_state.as_ref(),
                }))
                .collect();

            let limits_for_uploads = self.graphics_limits;
            let mut reserved_upload_cursor = 0u64;
            for resources in draw_resources.iter().flatten() {
                let uploads: Vec<GuestConstantBufferUpload<'_>> = resources.constant_buffers
                    .iter()
                    .map(|constant_buffer| GuestConstantBufferUpload {
                        binding: constant_buffer.binding,
                        bytes: constant_buffer.bytes.as_slice(),
                    })
                    .collect();
                let (_, next_cursor) = crate::maxwell_vulkan_graphics_pipeline::plan_constant_buffer_uploads(
                    &resources.shaders.constant_buffers,
                    &uploads,
                    reserved_upload_cursor,
                    &limits_for_uploads,
                ).map_err(|_| unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT))?;
                reserved_upload_cursor = next_cursor;
            }
            executor.reserve_frame_upload_capacity(reserved_upload_cursor)
                .map_err(|error| unsubmitted(match error {
                    VulkanGraphicsExecutorError::Vulkan(result) => result,
                    _ => vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
                }))?;

            let mut colors: Vec<GuestColorTargetFrameLease> = Vec::new();
            let mut depths: Vec<GuestDepthTargetFrameLease> = Vec::new();
            let mut transfer_bytes_total = 0usize;
            let mut draw_attachment_indices: Vec<(Vec<usize>, Option<usize>)> =
                Vec::with_capacity(draw_resources.len());

            for (draw_index, snapshot) in snapshots.iter().enumerate() {
                let snapshot = snapshot.as_ref().copied()
                    .ok_or_else(|| unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT))?;
                if snapshot.colors.is_empty()
                    || snapshot.colors.len() > crate::maxwell_render_target::MAX_GUEST_COLOR_TARGETS
                {
                    return Err(unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT));
                }
                let session_identity = draw_resources[draw_index].as_ref().unwrap().session_identity;
                let mut color_indices = Vec::with_capacity(snapshot.colors.len());
                for (attachment_index, color_snapshot) in snapshot.colors.iter().enumerate() {
                    if usize::from(color_snapshot.target.index) != attachment_index {
                        return Err(unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT));
                    }
                    let color_format = color_snapshot.target.format.vk_format;
                    let color_features = unsafe {
                        self.instance.get_physical_device_format_properties(
                            self.physical_device, color_format,
                        ).optimal_tiling_features
                    };
                    let mut required_color_features = vk::FormatFeatureFlags::COLOR_ATTACHMENT
                        | vk::FormatFeatureFlags::TRANSFER_SRC
                        | vk::FormatFeatureFlags::TRANSFER_DST;
                    if attachment_index == 0 {
                        required_color_features |= vk::FormatFeatureFlags::BLIT_SRC;
                    }
                    if !color_features.contains(required_color_features) {
                        return Err(unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED));
                    }

                    let color_index = if let Some(index) = colors.iter().position(|entry| {
                        entry.attachment_index == attachment_index
                            && entry.snapshot.colors.get(entry.attachment_index).is_some_and(|snapshot| {
                                snapshot.identity == color_snapshot.identity
                                    && snapshot.content_revision == color_snapshot.content_revision
                                    && snapshot.target == color_snapshot.target
                            })
                    }) {
                        index
                    } else {
                        let image = target_cache.get_or_create_color(
                            session_identity,
                            color_snapshot.target,
                            color_snapshot.identity,
                            color_snapshot.content_revision,
                        ).map_err(|_| unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY))?;
                        transfer_bytes_total = transfer_bytes_total
                            .checked_add(color_snapshot.linear_bytes.len())
                            .filter(|total| *total <= MAX_GUEST_RENDER_TARGET_FRAME_TRANSFER_BYTES)
                            .ok_or_else(|| unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY))?;
                        let mut transfer = GuestRenderTargetTransferBuffer::new(
                            Arc::clone(&self.device),
                            &self.memory_properties,
                            color_snapshot.linear_bytes.len(),
                        ).map_err(unsubmitted)?;
                        transfer.write(&color_snapshot.linear_bytes).map_err(unsubmitted)?;
                        colors.push(GuestColorTargetFrameLease {
                            snapshot: Arc::clone(target_snapshot_owners[draw_index].as_ref().unwrap()),
                            attachment_index,
                            image,
                            transfer,
                        });
                        colors.len() - 1
                    };
                    color_indices.push(color_index);
                }

                let first_color_extent = colors[color_indices[0]].image.extent();
                if color_indices.iter().any(|&index| {
                    colors[index].image.extent() != first_color_extent
                }) {
                    return Err(unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT));
                }

                let depth_index = if let Some(depth_snapshot) = snapshot.depth.as_ref() {
                    let depth_features = unsafe {
                        self.instance.get_physical_device_format_properties(
                            self.physical_device, depth_snapshot.target.format.vk_format,
                        ).optimal_tiling_features
                    };
                    if !depth_features.contains(
                        vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT
                            | vk::FormatFeatureFlags::TRANSFER_SRC
                            | vk::FormatFeatureFlags::TRANSFER_DST,
                    ) {
                        return Err(unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED));
                    }
                    let (depth_plane, stencil_plane) = split_guest_depth_stencil_planes(
                        depth_snapshot, first_color_extent.width, first_color_extent.height,
                    ).map_err(unsubmitted)?;
                    let draw_state = draw_resources[draw_index].as_ref().unwrap();
                    if draw_state.depth_state.is_some_and(|state| {
                        state.depth_test_enable || state.depth_write_enable
                    }) && !depth_snapshot.target.format.has_depth {
                        return Err(unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT));
                    }
                    if draw_state.stencil_state.is_some_and(|state| state.enabled)
                        && !depth_snapshot.target.format.has_stencil
                    {
                        return Err(unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT));
                    }
                    if let Some(index) = depths.iter().position(|entry| {
                        entry.snapshot.depth.as_ref().is_some_and(|snapshot| {
                            snapshot.identity == depth_snapshot.identity
                                && snapshot.content_revision == depth_snapshot.content_revision
                                && snapshot.target == depth_snapshot.target
                        })
                    }) {
                        Some(index)
                    } else {
                        let image = target_cache.get_or_create_depth(
                            session_identity,
                            depth_snapshot.target,
                            depth_snapshot.identity,
                            depth_snapshot.content_revision,
                            first_color_extent,
                        ).map_err(|_| unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY))?;

                        let total_plane_bytes = depth_plane.as_ref().map_or(0, Vec::len)
                            .checked_add(stencil_plane.as_ref().map_or(0, Vec::len))
                            .ok_or_else(|| unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY))?;
                        transfer_bytes_total = transfer_bytes_total
                            .checked_add(total_plane_bytes)
                            .filter(|total| *total <= MAX_GUEST_RENDER_TARGET_FRAME_TRANSFER_BYTES)
                            .ok_or_else(|| unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY))?;

                        let depth_transfer = if let Some(bytes) = depth_plane.as_ref() {
                            let mut transfer = GuestRenderTargetTransferBuffer::new(
                                Arc::clone(&self.device),
                                &self.memory_properties,
                                bytes.len(),
                            ).map_err(unsubmitted)?;
                            transfer.write(bytes).map_err(unsubmitted)?;
                            Some(transfer)
                        } else {
                            None
                        };
                        let stencil_transfer = if let Some(bytes) = stencil_plane.as_ref() {
                            let mut transfer = GuestRenderTargetTransferBuffer::new(
                                Arc::clone(&self.device),
                                &self.memory_properties,
                                bytes.len(),
                            ).map_err(unsubmitted)?;
                            transfer.write(bytes).map_err(unsubmitted)?;
                            Some(transfer)
                        } else {
                            None
                        };
                        depths.push(GuestDepthTargetFrameLease {
                            snapshot: Arc::clone(target_snapshot_owners[draw_index].as_ref().unwrap()),
                            image,
                            depth_transfer,
                            stencil_transfer,
                        });
                        Some(depths.len() - 1)
                    }
                } else {
                    let draw_state = draw_resources[draw_index].as_ref().unwrap();
                    if draw_state.depth_state.is_some_and(|state| {
                        state.depth_test_enable || state.depth_write_enable
                    }) || draw_state.stencil_state.is_some_and(|state| state.enabled) {
                        return Err(unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT));
                    }
                    None
                };

                draw_attachment_indices.push((color_indices, depth_index));
            }

            let mut framebuffers = Vec::with_capacity(pass_plan.len());
            for pass in &pass_plan {
                let (color_indices, depth_index) = &draw_attachment_indices[pass.source_draw_index];
                let color_images = color_indices.iter()
                    .map(|&index| Arc::clone(&colors[index].image))
                    .collect::<Vec<_>>();
                let depth_image = depth_index.map(|index| Arc::clone(&depths[index].image));
                let framebuffer = OwnedGuestRenderTargetFramebuffer::create_multiple(
                    Arc::clone(&self.device),
                    color_images,
                    depth_image,
                ).map_err(|_| unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY))?;
                framebuffers.push(framebuffer);
            }
            let final_color_index = draw_attachment_indices[
                pass_plan.last().unwrap().source_draw_index
            ].0[0];

            let frame_sync = self.frame_sync.as_mut()
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED))?;
            if frame_sync.in_flight_fence == vk::Fence::null() {
                return Err(unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED));
            }
            unsafe {
                self.device.wait_for_fences(
                    &[frame_sync.in_flight_fence], true, u64::MAX,
                ).map_err(unsubmitted)?;
            }
            let acquired = match unsafe {
                swapchain.loader.acquire_next_image(
                    swapchain.handle, u64::MAX, frame_sync.image_available, vk::Fence::null(),
                )
            } {
                Ok(result) => result,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    return Ok(super::SwapchainPresentOutcome {
                        status: super::SwapchainPresentStatus::OutOfDate,
                        submitted: false,
                    });
                }
                Err(error) => return Err(unsubmitted(error)),
            };
            let (image_index, acquire_suboptimal) = acquired;
            let swapchain_image = *swapchain.images.get(image_index as usize)
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT))?;
            let render_finished = *swapchain.render_finished_semaphores
                .get(image_index as usize)
                .ok_or_else(|| unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT))?;

            let record_result = (|| -> Result<(), vk::Result> {
                unsafe {
                    self.device.reset_command_pool(
                        frame_sync.command_pool, vk::CommandPoolResetFlags::empty(),
                    )?;
                    self.device.begin_command_buffer(
                        frame_sync.command_buffer, &vk::CommandBufferBeginInfo::default(),
                    )?;
                }

                // Every target image is fully initialized by the following
                // transfer, so UNDEFINED is the correct discard old-layout
                // when the cache reuses an image from a previous completed
                // frame. A target is uploaded once per unique identity/revision
                // even when the command stream switches A -> B -> A.
                let mut upload_barriers = Vec::with_capacity(colors.len() + depths.len());
                let mut host_upload_barriers = Vec::with_capacity(colors.len() + depths.len() * 2);
                for color in &colors {
                    host_upload_barriers.push(vk::BufferMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::HOST_WRITE)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .buffer(color.transfer.buffer)
                        .offset(0)
                        .size(vk::WHOLE_SIZE));
                }
                for depth in &depths {
                    if let Some(transfer) = depth.depth_transfer.as_ref() {
                        host_upload_barriers.push(vk::BufferMemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::HOST_WRITE)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .buffer(transfer.buffer)
                            .offset(0)
                            .size(vk::WHOLE_SIZE));
                    }
                    if let Some(transfer) = depth.stencil_transfer.as_ref() {
                        host_upload_barriers.push(vk::BufferMemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::HOST_WRITE)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .buffer(transfer.buffer)
                            .offset(0)
                            .size(vk::WHOLE_SIZE));
                    }
                }
                for color in &colors {
                    upload_barriers.push(vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(color.image.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1).layer_count(1))
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE));
                }
                for depth in &depths {
                    upload_barriers.push(vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(depth.image.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(depth.image.aspect())
                            .level_count(1).layer_count(1))
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE));
                }
                unsafe { self.device.cmd_pipeline_barrier(
                    frame_sync.command_buffer,
                    vk::PipelineStageFlags::TOP_OF_PIPE | vk::PipelineStageFlags::HOST,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[], &host_upload_barriers, &upload_barriers,
                ) };

                for color in &colors {
                    let extent = color.image.extent();
                    let region = [vk::BufferImageCopy::default()
                        .buffer_offset(0)
                        .buffer_row_length(0)
                        .buffer_image_height(0)
                        .image_subresource(vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .mip_level(0).base_array_layer(0).layer_count(1))
                        .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                        .image_extent(vk::Extent3D {
                            width: extent.width, height: extent.height, depth: 1,
                        })];
                    unsafe { self.device.cmd_copy_buffer_to_image(
                        frame_sync.command_buffer,
                        color.transfer.buffer,
                        color.image.image(),
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &region,
                    ) };
                }
                for depth in &depths {
                    let extent = depth.image.extent();
                    let image = depth.image.image();
                    if let Some(transfer) = depth.depth_transfer.as_ref() {
                        let region = [vk::BufferImageCopy::default()
                            .buffer_offset(0)
                            .buffer_row_length(0)
                            .buffer_image_height(0)
                            .image_subresource(vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::DEPTH)
                                .mip_level(0).base_array_layer(0).layer_count(1))
                            .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                            .image_extent(vk::Extent3D {
                                width: extent.width, height: extent.height, depth: 1,
                            })];
                        unsafe { self.device.cmd_copy_buffer_to_image(
                            frame_sync.command_buffer, transfer.buffer, image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL, &region,
                        ) };
                    }
                    if let Some(transfer) = depth.stencil_transfer.as_ref() {
                        let region = [vk::BufferImageCopy::default()
                            .buffer_offset(0)
                            .buffer_row_length(0)
                            .buffer_image_height(0)
                            .image_subresource(vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::STENCIL)
                                .mip_level(0).base_array_layer(0).layer_count(1))
                            .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                            .image_extent(vk::Extent3D {
                                width: extent.width, height: extent.height, depth: 1,
                            })];
                        unsafe { self.device.cmd_copy_buffer_to_image(
                            frame_sync.command_buffer, transfer.buffer, image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL, &region,
                        ) };
                    }
                }

                let mut attachment_barriers = Vec::with_capacity(colors.len() + depths.len());
                for color in &colors {
                    attachment_barriers.push(vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(color.image.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1).layer_count(1))
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE));
                }
                for depth in &depths {
                    attachment_barriers.push(vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .new_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(depth.image.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(depth.image.aspect())
                            .level_count(1).layer_count(1))
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE));
                }
                unsafe { self.device.cmd_pipeline_barrier(
                    frame_sync.command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                        | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                        | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
                    vk::DependencyFlags::BY_REGION,
                    &[], &[], &attachment_barriers,
                ) };

                let mut upload_cursor = 0u64;
                for (pass_index, pass) in pass_plan.iter().enumerate() {
                    let framebuffer = &framebuffers[pass_index];
                    let begin = vk::RenderPassBeginInfo::default()
                        .render_pass(framebuffer.render_pass())
                        .framebuffer(framebuffer.framebuffer())
                        .render_area(vk::Rect2D {
                            offset: vk::Offset2D { x: 0, y: 0 },
                            extent: framebuffer.extent(),
                        });
                    unsafe {
                        self.device.cmd_begin_render_pass(
                            frame_sync.command_buffer, &begin, vk::SubpassContents::INLINE,
                        );
                    }
                    let draw_range = pass.draw_range.clone();
                    let segment_draws = &batch.draws[draw_range.clone()];
                    let segment_bindings = &per_draw[draw_range];
                    let limits = self.graphics_limits;
                    let color_formats = framebuffer.color_targets().iter()
                        .map(|target| target.format())
                        .collect::<Vec<_>>();
                    let record = executor.record_frame_draws_with_resources_mrt_slice(
                        frame_sync.command_buffer,
                        &color_formats,
                        framebuffer.render_pass(),
                        framebuffer.extent(),
                        segment_draws,
                        &batch.staging_bytes,
                        &limits,
                        segment_bindings,
                        Some(native_buffers),
                        framebuffer.depth_target().map(|depth| depth.format()),
                        upload_cursor,
                        pass_index == 0,
                    );
                    unsafe {
                        self.device.cmd_end_render_pass(frame_sync.command_buffer);
                    }
                    upload_cursor = record.map_err(|error| match error {
                        VulkanGraphicsExecutorError::Vulkan(result) => result,
                        _ => vk::Result::ERROR_VALIDATION_FAILED_EXT,
                    })?;
                }

                let attachment_stages = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                    | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                    | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
                let mut readback_barriers = Vec::with_capacity(colors.len() + depths.len());
                let mut transfer_buffer_barriers = Vec::with_capacity(colors.len() + depths.len());
                for color in &colors {
                    transfer_buffer_barriers.push(vk::BufferMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .buffer(color.transfer.buffer)
                        .offset(0)
                        .size(vk::WHOLE_SIZE));
                }
                for depth in &depths {
                    if let Some(transfer) = depth.depth_transfer.as_ref() {
                        transfer_buffer_barriers.push(vk::BufferMemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .buffer(transfer.buffer)
                            .offset(0)
                            .size(vk::WHOLE_SIZE));
                    }
                    if let Some(transfer) = depth.stencil_transfer.as_ref() {
                        transfer_buffer_barriers.push(vk::BufferMemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .buffer(transfer.buffer)
                            .offset(0)
                            .size(vk::WHOLE_SIZE));
                    }
                }
                for color in &colors {
                    readback_barriers.push(vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(color.image.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1).layer_count(1))
                        .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_READ));
                }
                for depth in &depths {
                    readback_barriers.push(vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(depth.image.image())
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(depth.image.aspect())
                            .level_count(1).layer_count(1))
                        .src_access_mask(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_READ));
                }
                unsafe { self.device.cmd_pipeline_barrier(
                    frame_sync.command_buffer,
                    attachment_stages | vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[], &transfer_buffer_barriers, &readback_barriers,
                ) };
                for color in &colors {
                    let extent = color.image.extent();
                    let region = [vk::BufferImageCopy::default()
                        .buffer_offset(0)
                        .buffer_row_length(0)
                        .buffer_image_height(0)
                        .image_subresource(vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .mip_level(0).base_array_layer(0).layer_count(1))
                        .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                        .image_extent(vk::Extent3D {
                            width: extent.width, height: extent.height, depth: 1,
                        })];
                    unsafe { self.device.cmd_copy_image_to_buffer(
                        frame_sync.command_buffer,
                        color.image.image(),
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        color.transfer.buffer,
                        &region,
                    ) };
                }
                for depth in &depths {
                    let extent = depth.image.extent();
                    let image = depth.image.image();
                    if let Some(transfer) = depth.depth_transfer.as_ref() {
                        let region = [vk::BufferImageCopy::default()
                            .buffer_offset(0)
                            .buffer_row_length(0)
                            .buffer_image_height(0)
                            .image_subresource(vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::DEPTH)
                                .mip_level(0).base_array_layer(0).layer_count(1))
                            .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                            .image_extent(vk::Extent3D {
                                width: extent.width, height: extent.height, depth: 1,
                            })];
                        unsafe { self.device.cmd_copy_image_to_buffer(
                            frame_sync.command_buffer, image,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL, transfer.buffer, &region,
                        ) };
                    }
                    if let Some(transfer) = depth.stencil_transfer.as_ref() {
                        let region = [vk::BufferImageCopy::default()
                            .buffer_offset(0)
                            .buffer_row_length(0)
                            .buffer_image_height(0)
                            .image_subresource(vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::STENCIL)
                                .mip_level(0).base_array_layer(0).layer_count(1))
                            .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                            .image_extent(vk::Extent3D {
                                width: extent.width, height: extent.height, depth: 1,
                            })];
                        unsafe { self.device.cmd_copy_image_to_buffer(
                            frame_sync.command_buffer, image,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL, transfer.buffer, &region,
                        ) };
                    }
                }

                let source_image = colors[final_color_index].image.image();
                let source_extent = colors[final_color_index].image.extent();
                let swapchain_to_transfer = [vk::ImageMemoryBarrier::default()
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(swapchain_image)
                    .subresource_range(vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1).layer_count(1))
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)];
                unsafe { self.device.cmd_pipeline_barrier(
                    frame_sync.command_buffer,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[], &[], &swapchain_to_transfer,
                ) };
                let aspect_region = aspect_fit_blit_region(
                    source_extent, swapchain_extent, 16, 9,
                ).ok_or(vk::Result::ERROR_VALIDATION_FAILED_EXT)?;
                // Clear letterbox/pillarbox space, then scale the Switch 16:9
                // viewport cleanly to fit the handset display without stretching
                // or clipping.
                let clear = [vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] }];
                let clear_range = [vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .base_mip_level(0).level_count(1)
                    .base_array_layer(0).layer_count(1)];
                unsafe { self.device.cmd_clear_color_image(
                    frame_sync.command_buffer,
                    swapchain_image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &clear[0],
                    &clear_range,
                ) };
                let src_w = aspect_region.source_extent.width as i32;
                let src_h = aspect_region.source_extent.height as i32;
                let dx = aspect_region.destination_offset.x;
                let dy = aspect_region.destination_offset.y;
                let dst_w = aspect_region.destination_extent.width as i32;
                let dst_h = aspect_region.destination_extent.height as i32;
                let blit_filter = if unsafe {
                    self.instance.get_physical_device_format_properties(
                        self.physical_device,
                        colors[final_color_index].image.format(),
                    )
                }
                .optimal_tiling_features
                .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR)
                {
                    vk::Filter::LINEAR
                } else {
                    vk::Filter::NEAREST
                };
                let blit = [vk::ImageBlit::default()
                    .src_subresource(vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(0).base_array_layer(0).layer_count(1))
                    .src_offsets([
                        vk::Offset3D { x: 0, y: 0, z: 0 },
                        vk::Offset3D { x: src_w, y: src_h, z: 1 },
                    ])
                    .dst_subresource(vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(0).base_array_layer(0).layer_count(1))
                    .dst_offsets([
                        vk::Offset3D { x: dx, y: dy, z: 0 },
                        vk::Offset3D { x: dx + dst_w, y: dy + dst_h, z: 1 },
                    ])];
                unsafe { self.device.cmd_blit_image(
                    frame_sync.command_buffer,
                    source_image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    swapchain_image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &blit,
                    blit_filter,
                ) };
                let swapchain_to_present = [vk::ImageMemoryBarrier::default()
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(swapchain_image)
                    .subresource_range(vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1).layer_count(1))
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::empty())];
                unsafe { self.device.cmd_pipeline_barrier(
                    frame_sync.command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    vk::DependencyFlags::empty(),
                    &[], &[], &swapchain_to_present,
                ) };
                unsafe { self.device.end_command_buffer(frame_sync.command_buffer)?; }
                Ok(())
            })();

            if let Err(error) = record_result {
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

            self.guest_render_target_in_flight = Some(GuestRenderTargetFrameLease {
                framebuffers,
                colors,
                depths,
                final_color_index,
            });
            let swapchains = [swapchain.handle];
            let image_indices = [image_index];
            let present_waits = [render_finished];
            let present_info = vk::PresentInfoKHR::default()
                .wait_semaphores(&present_waits)
                .swapchains(&swapchains)
                .image_indices(&image_indices);
            match unsafe { swapchain.loader.queue_present(self.present_queue, &present_info) } {
                Ok(present_suboptimal) => Ok(super::SwapchainPresentOutcome {
                    status: if acquire_suboptimal || present_suboptimal {
                        super::SwapchainPresentStatus::Suboptimal
                    } else {
                        super::SwapchainPresentStatus::Presented
                    },
                    submitted: true,
                }),
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(super::SwapchainPresentOutcome {
                    status: super::SwapchainPresentStatus::OutOfDate,
                    submitted: true,
                }),
                Err(error) => Err(super::SwapchainPresentError {
                    error,
                    submitted: true,
                }),
            }
        }

        fn validate_native_batch_for_live_frame(
            batch: &StagedGraphicsDrawBatch,
            native_buffers: &[NativeGpuBufferBinding],
        ) -> Result<(), VulkanGraphicsExecutorError> {
            VulkanGraphicsDrawExecutor::validate_native_batch(batch, native_buffers)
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

        /// Pre-uploads any guest textures/samplers via `texture_cache`, validates
        /// depth-attachment compatibility, records every draw in `batch` with
        /// its individual guest shaders/UBOs/textures/depth state in one
        /// non-overlapping staging pass, submits with `in_flight_fence`, and
        /// presents via FIFO.
        pub fn present_graphics_draws_with_resources_and_native_buffers_tracked(
            &mut self,
            clear_color: [f32; 4],
            executor: &mut VulkanGraphicsDrawExecutor,
            mut texture_cache: Option<&mut VulkanTextureCache>,
            batch: &StagedGraphicsDrawBatch,
            draw_resources: &[Option<StagedGuestDrawResources>],
            native_buffers: &[NativeGpuBufferBinding],
        ) -> Result<super::SwapchainPresentOutcome, super::SwapchainPresentError> {
            let unsubmitted = |error: vk::Result| super::SwapchainPresentError {
                error,
                submitted: false,
            };
            if draw_resources.len() != batch.draws.len() {
                return Err(unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT));
            }
            // A live title draw must never fall back to bootstrap triangle shaders.
            // None means guest shader state was absent: reject before recording or submitting.
            if !batch.draws.is_empty() && draw_resources.iter().any(Option::is_none) {
                return Err(unsubmitted(vk::Result::ERROR_FEATURE_NOT_PRESENT));
            }
            let needs_depth = draw_resources
                .iter()
                .any(|entry| entry.as_ref().is_some_and(|res| res.depth_state.is_some()));
            if needs_depth && self.swapchain_depth_format().is_none() {
                return Err(unsubmitted(vk::Result::ERROR_VALIDATION_FAILED_EXT));
            }

            let mut uploaded_textures: Vec<Vec<GuestSampledTextureBinding>> =
                Vec::with_capacity(draw_resources.len());
            for res_opt in draw_resources {
                let mut bindings = Vec::new();
                if let Some(res) = res_opt {
                    if !res.textures.is_empty() {
                        let cache = texture_cache
                            .as_deref_mut()
                            .ok_or_else(|| unsubmitted(vk::Result::ERROR_INITIALIZATION_FAILED))?;
                        bindings.reserve(res.textures.len());
                        for tex in &res.textures {
                            let (image_lease, _format, _mips) = cache
                                .get_or_upload_image_2d(
                                    tex.session_identity,
                                    tex.source_identity,
                                    tex.tic_words,
                                    tex.content_revision,
                                    &tex.guest_bytes,
                                )
                                .map_err(|err| match err {
                                    TextureUploadError::Vulkan(r) => unsubmitted(r),
                                    TextureUploadError::NoCompatibleMemoryType
                                    | TextureUploadError::TextureCacheFull
                                    | TextureUploadError::SamplerCacheFull
                                    | TextureUploadError::UploadBudgetExceeded => {
                                        unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
                                    }
                                    _ => unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED),
                                })?;
                            let sampler = cache
                                .get_or_create_sampler(tex.tsc_words)
                                .map_err(|err| match err {
                                    TextureUploadError::Vulkan(r) => unsubmitted(r),
                                    TextureUploadError::SamplerCacheFull => {
                                        unsubmitted(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
                                    }
                                    _ => unsubmitted(vk::Result::ERROR_FORMAT_NOT_SUPPORTED),
                                })?;
                            let image_view = image_lease.image_view();
                            bindings.push(GuestSampledTextureBinding {
                                slot: tex.slot,
                                image_view,
                                sampler,
                                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                image_lease,
                            });
                        }
                    }
                }
                uploaded_textures.push(bindings);
            }

            let cbuf_vecs: Vec<Vec<GuestConstantBufferUpload<'_>>> = draw_resources
                .iter()
                .map(|res_opt| match res_opt {
                    Some(res) => res
                        .constant_buffers
                        .iter()
                        .map(|cb| GuestConstantBufferUpload {
                            binding: cb.binding,
                            bytes: cb.bytes.as_slice(),
                        })
                        .collect(),
                    None => Vec::new(),
                })
                .collect();
            let per_draw: Vec<Option<FrameDrawResourceBinding<'_>>> = draw_resources
                .iter()
                .enumerate()
                .map(|(i, res_opt)| {
                    res_opt.as_ref().map(|res| FrameDrawResourceBinding {
                        guest_shaders: &res.shaders,
                        constant_buffers: &cbuf_vecs[i],
                        textures: &uploaded_textures[i],
                        depth_state: res.depth_state,
                        stencil_state: res.stencil_state,
                        raster_state: res.raster_state.as_ref(),
                    })
                })
                .collect();

            let limits = self.graphics_limits;
            let mut executor_error: Option<VulkanGraphicsExecutorError> = None;
            let status = self.present_frame_with_recorder_tracked(
                clear_color,
                |cmd, format, render_pass, extent| {
                    match executor.record_frame_draws_with_resources(
                        cmd,
                        format,
                        render_pass,
                        extent,
                        batch,
                        &limits,
                        &per_draw,
                        Some(native_buffers),
                    ) {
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
            clear_color: [f32; 4],
            executor: &mut VulkanGraphicsDrawExecutor,
            batch: &StagedGraphicsDrawBatch,
            native_buffers: &[crate::maxwell_vulkan_graphics_pipeline::NativeGpuBufferBinding],
        ) -> Result<super::SwapchainPresentOutcome, super::SwapchainPresentError> {
            let mut executor_error: Option<VulkanGraphicsExecutorError> = None;
            let status = self.present_frame_with_recorder_tracked(
                clear_color,
                |cmd, format, render_pass, extent| {
                    match executor.record_draws_with_native_buffers(
                        cmd, format, render_pass, extent, batch, native_buffers,
                    ) {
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
                    Err(super::SwapchainPresentError { error, submitted: false })
                }
                (Ok(_), Some(_)) => Err(super::SwapchainPresentError {
                    error: vk::Result::ERROR_VALIDATION_FAILED_EXT,
                    submitted: false,
                }),
            }
        }

        /// Executes one validated, staged Maxwell graphics draw batch inside
        /// the swapchain color render pass and presents via FIFO.
        pub fn present_graphics_draws(
            &mut self,
            clear_color: [f32; 4],
            executor: &mut VulkanGraphicsDrawExecutor,
            batch: &StagedGraphicsDrawBatch,
        ) -> Result<super::SwapchainPresentStatus, vk::Result> {
            self.present_graphics_draws_tracked(clear_color, executor, batch)
                .map(|outcome| outcome.status)
                .map_err(|err| err.error)
        }

    }

    impl Drop for VulkanAndroidDevice {
        fn drop(&mut self) {
            unsafe {
                let device_idle = self.device.device_wait_idle().is_ok();
                // Guest images, framebuffers and mapped transfer buffers must
                // not outlive the VkDevice. On normal shutdown the device-idle
                // wait proves that all transfer/readback commands have retired.
                drop(self.guest_render_target_in_flight.take());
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
