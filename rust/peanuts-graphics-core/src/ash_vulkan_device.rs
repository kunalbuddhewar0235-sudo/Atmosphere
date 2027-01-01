//! Android Vulkan instance, surface, device and bounded frame path owned by Rust.
//!
//! This module owns the Android surface swapchain, Ash buffer-memory backend,
//! one-frame command/fence/semaphore resources and a FIFO clear-only acquire,
//! record, submit and present loop. A bounded Maxwell-to-Vulkan graphics draw
//! executor exists separately, but it is not yet connected to this live
//! swapchain loop; full NVN state, textures/samplers and depth/stencil remain
//! incomplete.

use ash::vk;

/// Vulkan vendor ID reported by Qualcomm Adreno implementations on Android.
pub const QUALCOMM_VULKAN_VENDOR_ID: u32 = 0x5143;

/// Prefer the phone's integrated Qualcomm GPU, while retaining a generic
/// device-class fallback for development and other Android devices.
pub fn physical_device_score(device_type: vk::PhysicalDeviceType, vendor_id: u32) -> u32 {
    let class_score = match device_type {
        vk::PhysicalDeviceType::INTEGRATED_GPU => 400,
        vk::PhysicalDeviceType::DISCRETE_GPU => 300,
        vk::PhysicalDeviceType::VIRTUAL_GPU => 200,
        _ => 100,
    };
    if vendor_id == QUALCOMM_VULKAN_VENDOR_ID
        && device_type == vk::PhysicalDeviceType::INTEGRATED_GPU
    {
        class_score + 1_000
    } else {
        class_score
    }
}

pub fn queue_supports_graphics_compute_present(
    flags: vk::QueueFlags,
    supports_present: bool,
) -> bool {
    flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
        && supports_present
}

/// Selects the highest-precision supported SDR UNORM surface format.
/// Prefer 10-bit output on panels such as the Nothing Phone (3a), then fall
/// back to the broadly supported 8-bit BGRA/RGBA formats.
pub fn select_surface_format(
    formats: &[vk::SurfaceFormatKHR],
) -> Option<vk::SurfaceFormatKHR> {
    if formats.is_empty() {
        return None;
    }
    let preferred_color_space = vk::ColorSpaceKHR::SRGB_NONLINEAR;
    let preferred_formats = [
        vk::Format::A2B10G10R10_UNORM_PACK32,
        vk::Format::A2R10G10B10_UNORM_PACK32,
        vk::Format::B8G8R8A8_UNORM,
        vk::Format::R8G8B8A8_UNORM,
    ];
    if formats.len() == 1 && formats[0].format == vk::Format::UNDEFINED {
        return Some(vk::SurfaceFormatKHR {
            format: preferred_formats[0],
            color_space: formats[0].color_space,
        });
    }
    for format in preferred_formats {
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

/// Prefer an identity pre-transform when Android supports it. This keeps the
/// renderer's coordinates in the window's display orientation and lets Android
/// rotate the completed frame. Matching currentTransform instead opts into
/// application-side pre-rotation, which this clear-rectangle launcher does not
/// implement and previously caused a sideways UI on rotated Android displays.
pub fn select_surface_pre_transform(
    supported: vk::SurfaceTransformFlagsKHR,
    current: vk::SurfaceTransformFlagsKHR,
) -> Option<vk::SurfaceTransformFlagsKHR> {
    if supported.contains(vk::SurfaceTransformFlagsKHR::IDENTITY) {
        Some(vk::SurfaceTransformFlagsKHR::IDENTITY)
    } else if supported.contains(current) {
        // This is a compatibility fallback for surfaces that do not expose
        // IDENTITY. Callers can detect it because pre_transform == current.
        Some(current)
    } else {
        None
    }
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
    /// Orientation reported by Android relative to the display's natural orientation.
    pub current_transform: vk::SurfaceTransformFlagsKHR,
    /// Transform selected for the swapchain. IDENTITY delegates rotation to Android.
    pub pre_transform: vk::SurfaceTransformFlagsKHR,
    /// True when the surface requires the application to pre-rotate its rendering.
    pub application_pre_rotation_required: bool,
    pub image_count: u32,
    pub present_mode: vk::PresentModeKHR,
}

/// One solid-color rectangle recorded inside the active swapchain render pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VulkanOverlayRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub color: [f32; 4],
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

#[cfg(feature = "graphics-diagnostics")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VulkanGuestColorTargetDiagnosticStatus {
    #[default]
    NotRun,
    Passed,
    Failed,
}

#[cfg(feature = "graphics-diagnostics")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VulkanGuestColorTargetDiagnosticReport {
    pub buffer_allocation: VulkanGuestColorTargetDiagnosticStatus,
    pub image_allocation: VulkanGuestColorTargetDiagnosticStatus,
    pub buffer_to_image_upload: VulkanGuestColorTargetDiagnosticStatus,
    pub color_attachment_clear: VulkanGuestColorTargetDiagnosticStatus,
    pub image_to_buffer_writeback: VulkanGuestColorTargetDiagnosticStatus,
    pub fence_completion: VulkanGuestColorTargetDiagnosticStatus,
    pub readback_validation: VulkanGuestColorTargetDiagnosticStatus,
    pub resource_reclamation: VulkanGuestColorTargetDiagnosticStatus,
    pub failure: Option<&'static str>,
    pub vulkan_error: Option<vk::Result>,
}

#[cfg(feature = "graphics-diagnostics")]
impl VulkanGuestColorTargetDiagnosticReport {
    pub fn passed(self) -> bool {
        self.buffer_allocation == VulkanGuestColorTargetDiagnosticStatus::Passed
            && self.image_allocation == VulkanGuestColorTargetDiagnosticStatus::Passed
            && self.buffer_to_image_upload == VulkanGuestColorTargetDiagnosticStatus::Passed
            && self.color_attachment_clear == VulkanGuestColorTargetDiagnosticStatus::Passed
            && self.image_to_buffer_writeback == VulkanGuestColorTargetDiagnosticStatus::Passed
            && self.fence_completion == VulkanGuestColorTargetDiagnosticStatus::Passed
            && self.readback_validation == VulkanGuestColorTargetDiagnosticStatus::Passed
            && self.resource_reclamation == VulkanGuestColorTargetDiagnosticStatus::Passed
            && self.failure.is_none()
    }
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
        AshVulkanBufferMemoryBackend, AshVulkanMemoryError, FallibleArc,
    };
    use crate::memory::VramChargeLease;
    use crate::maxwell_vulkan_graphics_pipeline::{
        GraphicsDeviceLimits, GuestTextureImageOwner, NativeGuestTextureBinding,
        NativeGpuBufferBinding, RecordedGuestTextureLeases, StagedGraphicsDrawBatch,
        VulkanGraphicsDrawExecutor, VulkanGraphicsExecutorError,
    };
    use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
    use crate::maxwell_render_target_state::MaxwellColorTargetDescriptor;
    use crate::maxwell_vulkan_draw_description::GuestGpuMemoryReader;
    use crate::maxwell_render_state::MaxwellRenderStateSnapshot;
    use crate::tegra_gpu_memory::TegraGpuMemoryManager;
    use crate::parallel_runtime_contracts::{GpuAllocationIdentity, ResourceAccess};
    use crate::maxwell_texture_state::{
        MaxwellTextureHeader, MaxwellTextureSampler, DeswizzledTexturePayload,
    };
    use crate::switch1_gpu_compression::{
        choose_host_surface_representation, host_vulkan_format, plan_guest_surface,
        GuestSurfaceLayout, GuestSurfaceRequest, HostSurfaceRepresentation, SurfaceLayoutError,
    };
    use ash::{vk, Device, Entry, Instance};
    use ash::vk::Handle;
    use core::ffi::c_void;
    use std::ffi::CStr;
    use std::marker::PhantomData;
    use std::ops::Deref;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex};

    /// A tracked draw result and the sampled-image owners referenced by its
    /// command buffer. When the outcome reports submitted GPU work, keep the
    /// lease token alive until wait_for_in_flight_frame has completed.
    /// The token is returned even for presentation errors after queue submission.
    pub struct TrackedGuestTexturePresent<'a> {
        pub outcome: Result<super::SwapchainPresentOutcome, super::SwapchainPresentError>,
        pub texture_leases: Option<RecordedGuestTextureLeases<'a>>,
    }

    #[derive(Debug)]
    pub enum VulkanAndroidBootstrapError {
        Vulkan(vk::Result),
        MissingInstanceExtension(&'static str),
        NoCompatiblePhysicalDevice,
        MemoryBackend(AshVulkanMemoryError),
        MetadataAllocationFailure,
        NoSurfaceFormats,
        NoFifoPresentMode,
        NoColorAttachmentUsage,
        NoSupportedSurfaceTransform,
        InvalidWindowExtent,
        NoCompositeAlphaMode,
        InitializationInvariant,
        InvalidGuestSurfaceLayout,
        UnsupportedGuestSurfaceFormat,
        UnsupportedGuestSurfaceUsage,
        NoCompatibleImageMemoryType,
        GuestGpuMemoryBudgetExceeded,
        UnsupportedGuestTextureLayout,
        InvalidGuestTexturePayload,
        UnsupportedGuestTextureSampler,
        NoHostVisibleTextureMemoryType,
        TextureUploadAlreadyPending,
        UnsupportedGuestRenderTargetLayout,
        InvalidGuestRenderTargetRange,
        UnsupportedGuestRenderTargetFormat,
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
        features: vk::PhysicalDeviceFeatures,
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
            let features =
                unsafe { instance.get_physical_device_features(physical_device) };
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

            let score = super::physical_device_score(
                properties.device_type,
                properties.vendor_id,
            );
            let choice = PhysicalDeviceChoice {
                physical_device,
                graphics_family,
                present_family,
                properties,
                features,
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
        load_render_pass: vk::RenderPass,
        transfer_dst_supported: bool,
        framebuffers: Vec<vk::Framebuffer>,
        // One render-finished semaphore per swapchain image. Reacquiring an
        // image guarantees its previous presentation wait has consumed it.
        render_finished_semaphores: Vec<vk::Semaphore>,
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
                self.device.destroy_render_pass(self.load_render_pass, None);
                self.device.destroy_render_pass(self.render_pass, None);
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
            let command_buffers = match unsafe { device.allocate_command_buffers(&allocate_info) } {
                Ok(commands) => commands,
                Err(error) => {
                    unsafe { device.destroy_command_pool(command_pool, None); }
                    return Err(error);
                }
            };
            let Some(command_buffer) = command_buffers.first().copied() else {
                unsafe { device.destroy_command_pool(command_pool, None); }
                return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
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


    /// Transfer resources held until the dedicated upload fence signals.
    /// This object deliberately has no Drop implementation: its owner decides
    /// whether queue completion is known before freeing Vulkan resources.
    struct PendingTextureUpload {
        device: Arc<Device>,
        _accounting_charge: VramChargeLease,
        staging_buffer: vk::Buffer,
        staging_memory: vk::DeviceMemory,
        command_pool: vk::CommandPool,
        fence: vk::Fence,
        source_identity: GuestGpuBufferIdentity,
        source_revision: u64,
    }

    impl PendingTextureUpload {
        fn wait(&self) -> Result<(), vk::Result> {
            unsafe { self.device.wait_for_fences(&[self.fence], true, u64::MAX) }
        }

        fn destroy(self) {
            unsafe {
                if self.fence != vk::Fence::null() {
                    self.device.destroy_fence(self.fence, None);
                }
                if self.command_pool != vk::CommandPool::null() {
                    self.device.destroy_command_pool(self.command_pool, None);
                }
                if self.staging_buffer != vk::Buffer::null() {
                    self.device.destroy_buffer(self.staging_buffer, None);
                }
                if self.staging_memory != vk::DeviceMemory::null() {
                    self.device.free_memory(self.staging_memory, None);
                }
            }
            // _accounting_charge is dropped only after these staging resources.
        }
    }

    /// One real Vulkan image allocated for a Switch guest texture/surface.
    /// Tegra-private compression tags are never attached to the Adreno image;
    /// guest COMPRESSIBLE intent remains in layout metadata and uses an
    /// uncompressed host representation unless a verified compatible backend
    /// is added in the future.
    pub struct VulkanGuestSurfaceImage {
        device: Arc<Device>,
        accounting_charge: Option<VramChargeLease>,
        accounted_bytes: u64,
        image: vk::Image,
        image_view: vk::ImageView,
        memory: vk::DeviceMemory,
        format: vk::Format,
        layout: GuestSurfaceLayout,
        representation: HostSurfaceRepresentation,
        extent: vk::Extent2D,
        mip_levels: u32,
        array_layers: u32,
        current_layout: vk::ImageLayout,
        pending_upload: Option<PendingTextureUpload>,
        source_identity: Option<GuestGpuBufferIdentity>,
        source_revision: Option<u64>,
    }

    impl VulkanGuestSurfaceImage {
        pub fn image(&self) -> vk::Image { self.image }
        pub fn image_view(&self) -> vk::ImageView { self.image_view }
        pub fn format(&self) -> vk::Format { self.format }
        pub fn layout(&self) -> GuestSurfaceLayout { self.layout }
        pub fn representation(&self) -> HostSurfaceRepresentation { self.representation }
        pub fn accounted_bytes(&self) -> u64 { self.accounted_bytes }
        pub fn mip_levels(&self) -> u32 { self.mip_levels }
        pub fn extent(&self) -> vk::Extent2D { self.extent }
        pub fn current_layout(&self) -> vk::ImageLayout { self.current_layout }
        pub fn upload_pending(&self) -> bool { self.pending_upload.is_some() }
        pub fn ready_image_view(&self) -> Option<vk::ImageView> {
            if self.pending_upload.is_none()
                && self.current_layout == vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            {
                Some(self.image_view)
            } else {
                None
            }
        }

        /// Wait for this image's outstanding transfer. Returns true once the
        /// image is ready for sampled-image use.
        pub fn retire_texture_upload(&mut self) -> Result<bool, VulkanAndroidBootstrapError> {
            let Some(pending) = self.pending_upload.take() else {
                return Ok(self.current_layout == vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            };
            if let Err(error) = pending.wait() {
                self.pending_upload = Some(pending);
                return Err(VulkanAndroidBootstrapError::Vulkan(error));
            }
            self.source_identity = Some(pending.source_identity);
            self.source_revision = Some(pending.source_revision);
            pending.destroy();
            self.current_layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            Ok(true)
        }
    }


    impl GuestTextureImageOwner for VulkanGuestSurfaceImage {
        fn guest_resource_identity(&self) -> Option<GuestGpuBufferIdentity> {
            self.source_identity
        }

        fn guest_content_revision(&self) -> Option<u64> {
            self.source_revision
        }

        fn image_view(&self) -> vk::ImageView {
            self.image_view
        }

        fn image_layout(&self) -> vk::ImageLayout {
            self.current_layout
        }

        fn is_ready_for_sampling(&self) -> bool {
            self.ready_image_view().is_some()
                && self.source_identity.is_some()
                && self.source_revision.is_some()
        }
    }

    impl Drop for VulkanGuestSurfaceImage {
        fn drop(&mut self) {
            if let Some(pending) = self.pending_upload.take() {
                // A lost/unresponsive device must not lead to freeing an image
                // or staging allocation that may still be referenced by work
                // accepted by vkQueueSubmit. Prefer a bounded-resource leak in
                // this fatal path to use-after-free of driver-visible handles.
                if pending.wait().is_err() && unsafe { self.device.device_wait_idle() }.is_err() {
                    core::mem::forget(pending);
                    if let Some(charge) = self.accounting_charge.take() {
                        core::mem::forget(charge);
                    }
                    return;
                }
                self.source_identity = Some(pending.source_identity);
                self.source_revision = Some(pending.source_revision);
                pending.destroy();
                self.current_layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            }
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
            // Drop the image budget charge only after the Vulkan image is destroyed.
            drop(self.accounting_charge.take());
        }
    }


    /// One B197 PITCH color target backed by a guest VkBuffer allocation.
    /// The target image is copied back in the guest's linear pitch layout.
    /// Block-linear, array and depth surfaces are rejected by the descriptor gate.
    pub struct VulkanGuestColorTarget {
        device: Arc<Device>,
        accounting_charge: Option<VramChargeLease>,
        image: vk::Image,
        memory: vk::DeviceMemory,
        image_view: vk::ImageView,
        render_pass: vk::RenderPass,
        framebuffer: vk::Framebuffer,
        descriptor: MaxwellColorTargetDescriptor,
        logical_width_pixels: u32,
        allocation: GpuAllocationIdentity,
        guest_buffer: vk::Buffer,
        guest_buffer_offset: u64,
        writeback_byte_len: u64,
    }

    impl VulkanGuestColorTarget {
        pub fn descriptor(&self) -> MaxwellColorTargetDescriptor { self.descriptor }
        pub fn allocation(&self) -> GpuAllocationIdentity { self.allocation }
        pub fn allocation_offset(&self) -> u64 { self.guest_buffer_offset }
        pub fn writeback_byte_len(&self) -> u64 { self.writeback_byte_len }
        pub fn image(&self) -> vk::Image { self.image }
        pub fn image_view(&self) -> vk::ImageView { self.image_view }
        pub fn render_pass(&self) -> vk::RenderPass { self.render_pass }
        pub fn framebuffer(&self) -> vk::Framebuffer { self.framebuffer }
        pub fn format(&self) -> vk::Format { self.descriptor.format.vk_format }
        pub fn extent(&self) -> vk::Extent2D {
            vk::Extent2D {
                width: self.logical_width_pixels,
                height: self.descriptor.height,
            }
        }

        /// Initialize the offscreen image from the complete guest PITCH
        /// surface before rendering. WIDTH is a byte stride, so image width is
        /// pitch / bytes-per-pixel and a tightly packed buffer row matches the
        /// exact guest byte stride, including padding pixels.
        pub unsafe fn record_pitch_upload(
            &self,
            device: &Device,
            command_buffer: vk::CommandBuffer,
        ) {
            let regions = [vk::BufferImageCopy::default()
                .buffer_offset(self.guest_buffer_offset)
                .buffer_row_length(0)
                .buffer_image_height(0)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                .image_extent(vk::Extent3D {
                    width: self.logical_width_pixels,
                    height: self.descriptor.height,
                    depth: 1,
                })];
            let to_transfer = [vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(self.image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })];
            unsafe {
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &to_transfer,
                );
                device.cmd_copy_buffer_to_image(
                    command_buffer,
                    self.guest_buffer,
                    self.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &regions,
                );
            }
            let to_color_attachment = [vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(
                    vk::AccessFlags::COLOR_ATTACHMENT_READ
                        | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                )
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(self.image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })];
            unsafe {
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &to_color_attachment,
                );
            }
        }

        /// Record image-to-guest-buffer writeback after ending this target's
        /// render pass. The caller must include allocation.resource_id in the
        /// prepared submission's GPU-write resource set.
        pub unsafe fn record_pitch_writeback(
            &self,
            device: &Device,
            command_buffer: vk::CommandBuffer,
        ) {
            let regions = [vk::BufferImageCopy::default()
                .buffer_offset(self.guest_buffer_offset)
                .buffer_row_length(0)
                .buffer_image_height(0)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                .image_extent(vk::Extent3D {
                    width: self.logical_width_pixels,
                    height: self.descriptor.height,
                    depth: 1,
                })];
            unsafe {
                let read_before_write = [vk::BufferMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .buffer(self.guest_buffer)
                    .offset(self.guest_buffer_offset)
                    .size(self.writeback_byte_len)];
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &read_before_write,
                    &[],
                );
                device.cmd_copy_image_to_buffer(
                    command_buffer,
                    self.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    self.guest_buffer,
                    &regions,
                );
                let barriers = [vk::BufferMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(
                        vk::AccessFlags::SHADER_READ
                            | vk::AccessFlags::TRANSFER_READ
                            | vk::AccessFlags::VERTEX_ATTRIBUTE_READ
                            | vk::AccessFlags::INDEX_READ
                            | vk::AccessFlags::UNIFORM_READ,
                    )
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .buffer(self.guest_buffer)
                    .offset(self.guest_buffer_offset)
                    .size(self.writeback_byte_len)];
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::DependencyFlags::empty(),
                    &[],
                    &barriers,
                    &[],
                );
            }
        }
    }

    impl Drop for VulkanGuestColorTarget {
        fn drop(&mut self) {
            unsafe {
                if self.framebuffer != vk::Framebuffer::null() {
                    self.device.destroy_framebuffer(self.framebuffer, None);
                }
                if self.render_pass != vk::RenderPass::null() {
                    self.device.destroy_render_pass(self.render_pass, None);
                }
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
            drop(self.accounting_charge.take());
        }
    }


    /// Device-owned Vulkan sampler. Destroy this after all descriptors and
    /// submitted draws referencing it have retired.
    pub struct VulkanGuestTextureSampler {
        device: Arc<Device>,
        sampler: vk::Sampler,
    }

    impl VulkanGuestTextureSampler {
        pub fn handle(&self) -> vk::Sampler { self.sampler }
    }

    impl Drop for VulkanGuestTextureSampler {
        fn drop(&mut self) {
            if self.sampler != vk::Sampler::null() {
                unsafe { self.device.destroy_sampler(self.sampler, None); }
            }
        }
    }

    /// Resolved Switch 2D texture image plus the decoded guest sampler state.
    /// The image's upload remains pending until its fence is retired.
    pub struct VulkanGuestTextureResource {
        pub image: VulkanGuestSurfaceImage,
        pub texture_index: u32,
        pub sampler_index: u32,
        pub sampler_state: MaxwellTextureSampler,
        pub header_identity: GuestGpuBufferIdentity,
        pub header_revision: u64,
        pub sampler_identity: GuestGpuBufferIdentity,
        pub sampler_revision: u64,
    }


    pub struct VulkanAndroidDevice {
        _entry: Entry,
        instance: Instance,
        surface_loader: ash::khr::surface::Instance,
        surface: vk::SurfaceKHR,
        device: Arc<Device>,
        // Separate dispatch wrapper for the pool-backed Rust memory manager.
        // Its shared control block must be fallibly allocated.
        gpu_memory_device: FallibleArc<Device>,
        graphics_queue: vk::Queue,
        present_queue: vk::Queue,
        graphics_queue_family: u32,
        present_queue_family: u32,
        physical_device: vk::PhysicalDevice,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        non_coherent_atom_size: u64,
        graphics_limits: GraphicsDeviceLimits,
        physical_device_name: String,
        sampler_anisotropy_supported: bool,
        max_sampler_anisotropy: f32,
        graphics_queue_lock: Mutex<()>,
        buffer_memory_backend: Option<AshVulkanBufferMemoryBackend>,
        gpu_memory_manager: Option<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>>,
        swapchain: Option<AndroidVulkanSwapchain>,
        frame_sync: Option<AndroidFrameSync>,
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

            let instance = cleanup.instance.as_ref()
                .ok_or(VulkanAndroidBootstrapError::InitializationInvariant)?;
            let surface_loader = ash::khr::surface::Instance::new(&entry, instance);
            let android_surface_loader =
                ash::khr::android_surface::Instance::new(&entry, instance);
            cleanup.surface_loader = Some(surface_loader);

            let surface_info = vk::AndroidSurfaceCreateInfoKHR::default()
                .window(native_window.as_ptr().cast());
            cleanup.surface = Some(unsafe {
                android_surface_loader.create_android_surface(&surface_info, None)?
            });
            let surface = cleanup.surface
                .ok_or(VulkanAndroidBootstrapError::InitializationInvariant)?;
            let surface_loader = cleanup.surface_loader.as_ref()
                .ok_or(VulkanAndroidBootstrapError::InitializationInvariant)?;

            let choice = choose_physical_device(instance, surface_loader, surface)?;
            // Two stack slots cover the graphics/present queue families.
            // Reserve the Vulkan create-info storage before constructing the device.
            let mut family_indices = [choice.graphics_family, choice.present_family];
            if family_indices[0] > family_indices[1] {
                family_indices.swap(0, 1);
            }
            let family_count = if family_indices[0] == family_indices[1] { 1 } else { 2 };
            let priority = [1.0_f32];
            let mut queue_infos = Vec::new();
            queue_infos.try_reserve_exact(family_count)
                .map_err(|_| VulkanAndroidBootstrapError::MetadataAllocationFailure)?;
            for &family in &family_indices[..family_count] {
                queue_infos.push(
                    vk::DeviceQueueCreateInfo::default()
                        .queue_family_index(family)
                        .queue_priorities(&priority),
                );
            }
            let device_extensions = [ash::khr::swapchain::NAME.as_ptr()];
            let sampler_anisotropy_supported = choice.features.sampler_anisotropy == vk::TRUE;
            let logic_op_supported = choice.features.logic_op == vk::TRUE;
            let dual_src_blend_supported =
                choice.features.dual_src_blend == vk::TRUE
                    && choice.properties.limits.max_fragment_dual_src_attachments >= 1;
            let enabled_features = vk::PhysicalDeviceFeatures::default()
                .sampler_anisotropy(sampler_anisotropy_supported)
                .dual_src_blend(dual_src_blend_supported)
                .logic_op(logic_op_supported);
            let device_info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queue_infos)
                .enabled_extension_names(&device_extensions)
                .enabled_features(&enabled_features);

            cleanup.device = Some(Arc::new(unsafe {
                instance.create_device(choice.physical_device, &device_info, None)?
            }));
            let device = Arc::clone(cleanup.device.as_ref()
                .ok_or(VulkanAndroidBootstrapError::InitializationInvariant)?);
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
            )
            .with_dual_src_blend_feature(dual_src_blend_supported)
            .with_logic_op_feature(logic_op_supported);
            // Ash's Device is a borrowed dispatch wrapper around the same raw
            // VkDevice. Give the memory backend its own fallibly allocated
            // owner so a host allocation failure can be returned as a status.
            let gpu_memory_device = FallibleArc::try_new(unsafe {
                Device::load(instance.fp_v1_0(), device.handle())
            }).map_err(|_device| VulkanAndroidBootstrapError::MetadataAllocationFailure)?;
            let buffer_memory_backend = AshVulkanBufferMemoryBackend::default_config(
                FallibleArc::clone(&gpu_memory_device),
                memory_properties,
                atom_size,
            )
            .map_err(VulkanAndroidBootstrapError::MemoryBackend)?;

            let frame_sync = AndroidFrameSync::new(Arc::clone(&device), choice.graphics_family)?;

            let device_name = unsafe {
                CStr::from_ptr(choice.properties.device_name.as_ptr()).to_string_lossy()
            };
            let mut physical_device_name = String::new();
            physical_device_name.try_reserve_exact(device_name.len())
                .map_err(|_| VulkanAndroidBootstrapError::MetadataAllocationFailure)?;
            physical_device_name.push_str(&device_name);

            let instance = cleanup.instance.take()
                .ok_or(VulkanAndroidBootstrapError::InitializationInvariant)?;
            let surface_loader = cleanup.surface_loader.take()
                .ok_or(VulkanAndroidBootstrapError::InitializationInvariant)?;
            let surface = cleanup.surface.take()
                .ok_or(VulkanAndroidBootstrapError::InitializationInvariant)?;
            let device = cleanup.device.take()
                .ok_or(VulkanAndroidBootstrapError::InitializationInvariant)?;

            Ok(Self {
                _entry: entry,
                instance,
                surface_loader,
                surface,
                device,
                gpu_memory_device,
                graphics_queue,
                present_queue,
                graphics_queue_family: choice.graphics_family,
                present_queue_family: choice.present_family,
                physical_device: choice.physical_device,
                memory_properties,
                non_coherent_atom_size: atom_size,
                graphics_limits,
                physical_device_name,
                sampler_anisotropy_supported,
                max_sampler_anisotropy: choice.properties.limits.max_sampler_anisotropy.max(1.0),
                graphics_queue_lock: Mutex::new(()),
                buffer_memory_backend: Some(buffer_memory_backend),
                gpu_memory_manager: None,
                swapchain: None,
                frame_sync: Some(frame_sync),
            })
        }


        /// Translate and allocate one Switch-compatible guest surface in
        /// Vulkan. ASTC formats are retained when the physical device exposes
        /// the requested optimal-tiling features. Tegra DCC/Z/texture compression
        /// uses the correctness-preserving uncompressed Adreno image fallback.
        pub fn create_guest_surface_image(
            &self,
            memory_manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
            request: GuestSurfaceRequest,
            usage: vk::ImageUsageFlags,
        ) -> Result<VulkanGuestSurfaceImage, VulkanAndroidBootstrapError> {
            if usage.is_empty() {
                return Err(VulkanAndroidBootstrapError::UnsupportedGuestSurfaceUsage);
            }
            let layout = plan_guest_surface(request)
                .map_err(|_error: SurfaceLayoutError| VulkanAndroidBootstrapError::InvalidGuestSurfaceLayout)?;
            let format = host_vulkan_format(request.format)
                .ok_or(VulkanAndroidBootstrapError::UnsupportedGuestSurfaceFormat)?;
            let properties = unsafe {
                self.instance.get_physical_device_format_properties(self.physical_device, format)
            };
            let mut required = vk::FormatFeatureFlags::empty();
            if usage.contains(vk::ImageUsageFlags::SAMPLED) {
                required |= vk::FormatFeatureFlags::SAMPLED_IMAGE;
            }
            if usage.contains(vk::ImageUsageFlags::STORAGE) {
                required |= vk::FormatFeatureFlags::STORAGE_IMAGE;
            }
            if usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT) {
                required |= vk::FormatFeatureFlags::COLOR_ATTACHMENT;
            }
            if usage.contains(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT) {
                required |= vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT;
            }
            if usage.contains(vk::ImageUsageFlags::TRANSFER_SRC) {
                required |= vk::FormatFeatureFlags::TRANSFER_SRC;
            }
            if usage.contains(vk::ImageUsageFlags::TRANSFER_DST) {
                required |= vk::FormatFeatureFlags::TRANSFER_DST;
            }
            if !properties.optimal_tiling_features.contains(required) {
                return Err(VulkanAndroidBootstrapError::UnsupportedGuestSurfaceFormat);
            }

            let image_info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(vk::Extent3D {
                    width: request.width,
                    height: request.height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(request.layers)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let image = unsafe {
                self.device.create_image(&image_info, None)?
            };
            let requirements = unsafe { self.device.get_image_memory_requirements(image) };
            let memory_type_index = (0..self.memory_properties.memory_type_count)
                .filter(|index| requirements.memory_type_bits & (1u32 << index) != 0)
                .find(|index| self.memory_properties.memory_types[*index as usize]
                    .property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
                .or_else(|| (0..self.memory_properties.memory_type_count)
                    .find(|index| requirements.memory_type_bits & (1u32 << index) != 0));
            let Some(memory_type_index) = memory_type_index else {
                unsafe { self.device.destroy_image(image, None); }
                return Err(VulkanAndroidBootstrapError::NoCompatibleImageMemoryType);
            };
            // Charge the actual VkMemoryRequirements size, not the guest's
            // logical payload size. The manager marks this allocation pinned
            // until the RAII image owner destroys it after fence-safe retirement.
            let accounting_charge = match memory_manager.charge_external_backing_lease(requirements.size) {
                Ok(charge) => charge,
                Err(_) => {
                    unsafe { self.device.destroy_image(image, None); }
                    return Err(VulkanAndroidBootstrapError::GuestGpuMemoryBudgetExceeded);
                }
            };
            let allocation_info = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type_index);
            let memory = match unsafe { self.device.allocate_memory(&allocation_info, None) } {
                Ok(memory) => memory,
                Err(error) => {

                    unsafe { self.device.destroy_image(image, None); }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            if let Err(error) = unsafe { self.device.bind_image_memory(image, memory, 0) } {
                unsafe {
                    self.device.free_memory(memory, None);
                    self.device.destroy_image(image, None);
                }

                return Err(VulkanAndroidBootstrapError::Vulkan(error));
            }
            let aspect = if matches!(request.format, crate::switch1_gpu_compression::GuestSurfaceFormat::DepthStencil) {
                vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL
            } else {
                vk::ImageAspectFlags::COLOR
            };
            let view_info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(if request.layers > 1 {
                    vk::ImageViewType::TYPE_2D_ARRAY
                } else {
                    vk::ImageViewType::TYPE_2D
                })
                .format(format)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: aspect,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: request.layers,
                });
            let image_view = match unsafe { self.device.create_image_view(&view_info, None) } {
                Ok(view) => view,
                Err(error) => {
                    unsafe {
                        self.device.destroy_image(image, None);
                        self.device.free_memory(memory, None);
                    }

                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            let representation = choose_host_surface_representation(layout, false);
            Ok(VulkanGuestSurfaceImage {
                device: Arc::clone(&self.device),

                accounting_charge: Some(accounting_charge),
                accounted_bytes: requirements.size,
                image,
                image_view,
                memory,
                format,
                layout,
                representation,
                extent: vk::Extent2D { width: request.width, height: request.height },
                mip_levels: 1,
                array_layers: request.layers,
                current_layout: vk::ImageLayout::UNDEFINED,
                pending_upload: None,
                source_identity: None,
                source_revision: None,
            })
        }


        /// Create a Vulkan attachment for a B197 PITCH target and bind its
        /// output to the exact guest native VkBuffer range. Only single-layer
        /// PITCH targets are accepted until block-linear writeback is available.
        pub fn create_guest_color_target(
            &self,
            memory_manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
            descriptor: MaxwellColorTargetDescriptor,
        ) -> Result<VulkanGuestColorTarget, VulkanAndroidBootstrapError> {
            let writeback_byte_len = descriptor.pitch_writeback_byte_len()
                .map_err(|_| VulkanAndroidBootstrapError::UnsupportedGuestRenderTargetLayout)?;
            let resolved = memory_manager.resolve_native_gpu_address(
                descriptor.gpu_address,
                writeback_byte_len,
                ResourceAccess::ReadWrite,
            ).map_err(|_| VulkanAndroidBootstrapError::InvalidGuestRenderTargetRange)?;
            let alignment = u64::from(descriptor.format.bytes_per_pixel).max(4);
            if resolved.allocation_offset % alignment != 0
                || resolved.requested_bytes != writeback_byte_len
                || resolved.contiguous_bytes < writeback_byte_len
            {
                return Err(VulkanAndroidBootstrapError::InvalidGuestRenderTargetRange);
            }
            let guest_buffer = vk::Buffer::from_raw(resolved.native_handle);
            if guest_buffer == vk::Buffer::null() {
                return Err(VulkanAndroidBootstrapError::InvalidGuestRenderTargetRange);
            }
            let logical_width_pixels = descriptor.logical_width_pixels()
                .map_err(|_| VulkanAndroidBootstrapError::UnsupportedGuestRenderTargetLayout)?;
            if logical_width_pixels > self.graphics_limits.max_framebuffer_width
                || descriptor.height > self.graphics_limits.max_framebuffer_height
            {
                return Err(VulkanAndroidBootstrapError::UnsupportedGuestRenderTargetLayout);
            }
            let format = descriptor.format.vk_format;
            if !matches!(
                format,
                vk::Format::R32G32B32A32_SFLOAT
                    | vk::Format::R16G16B16A16_UNORM
                    | vk::Format::R16G16B16A16_SNORM
                    | vk::Format::R16G16B16A16_SFLOAT
                    | vk::Format::R32G32_SFLOAT
                    | vk::Format::R16G16_SFLOAT
                    | vk::Format::R8G8B8A8_UNORM
                    | vk::Format::R8G8B8A8_SRGB
                    | vk::Format::R8G8B8A8_SNORM
                    | vk::Format::R8G8_UNORM
                    | vk::Format::R8G8_SNORM
                    | vk::Format::R8_UNORM
                    | vk::Format::R8_SNORM
                    | vk::Format::B8G8R8A8_UNORM
                    | vk::Format::B10G11R11_UFLOAT_PACK32
                    | vk::Format::R32_SFLOAT
                    | vk::Format::R16_SFLOAT
            ) {
                // The currently translated GM20B fragment outputs are float
                // vectors. Integer attachment formats require integer output
                // variables and a separately typed shader interface.
                return Err(VulkanAndroidBootstrapError::UnsupportedGuestRenderTargetFormat);
            }
            let properties = unsafe {
                self.instance.get_physical_device_format_properties(self.physical_device, format)
            };
            let required = vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::TRANSFER_SRC
                | vk::FormatFeatureFlags::TRANSFER_DST;
            if !properties.optimal_tiling_features.contains(required) {
                return Err(VulkanAndroidBootstrapError::UnsupportedGuestRenderTargetFormat);
            }
            let image_info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(vk::Extent3D {
                    width: logical_width_pixels,
                    height: descriptor.height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(
                    vk::ImageUsageFlags::COLOR_ATTACHMENT
                        | vk::ImageUsageFlags::TRANSFER_SRC
                        | vk::ImageUsageFlags::TRANSFER_DST,
                )
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let image = unsafe { self.device.create_image(&image_info, None)? };
            let requirements = unsafe { self.device.get_image_memory_requirements(image) };
            let memory_type_index = (0..self.memory_properties.memory_type_count)
                .filter(|index| requirements.memory_type_bits & (1u32 << index) != 0)
                .find(|index| self.memory_properties.memory_types[*index as usize]
                    .property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
                .or_else(|| (0..self.memory_properties.memory_type_count)
                    .find(|index| requirements.memory_type_bits & (1u32 << index) != 0));
            let Some(memory_type_index) = memory_type_index else {
                unsafe { self.device.destroy_image(image, None); }
                return Err(VulkanAndroidBootstrapError::NoCompatibleImageMemoryType);
            };
            let accounting_charge = match memory_manager.charge_external_backing_lease(requirements.size) {
                Ok(charge) => charge,
                Err(_) => {
                    unsafe { self.device.destroy_image(image, None); }
                    return Err(VulkanAndroidBootstrapError::GuestGpuMemoryBudgetExceeded);
                }
            };
            let allocation_info = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type_index);
            let memory = match unsafe { self.device.allocate_memory(&allocation_info, None) } {
                Ok(memory) => memory,
                Err(error) => {
                    unsafe { self.device.destroy_image(image, None); }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            if let Err(error) = unsafe { self.device.bind_image_memory(image, memory, 0) } {
                unsafe {
                    self.device.free_memory(memory, None);
                    self.device.destroy_image(image, None);
                }
                return Err(VulkanAndroidBootstrapError::Vulkan(error));
            }
            let view_info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                });
            let image_view = match unsafe { self.device.create_image_view(&view_info, None) } {
                Ok(view) => view,
                Err(error) => {
                    unsafe {
                        self.device.destroy_image(image, None);
                        self.device.free_memory(memory, None);
                    }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            let attachments = [vk::AttachmentDescription::default()
                .format(format)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::LOAD)
                .store_op(vk::AttachmentStoreOp::STORE)
                .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                .initial_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .final_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)];
            let color_reference = vk::AttachmentReference::default()
                .attachment(0)
                .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
            let subpass = vk::SubpassDescription::default()
                .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
                .color_attachments(std::slice::from_ref(&color_reference));
            let dependencies = [
                vk::SubpassDependency::default()
                    .src_subpass(vk::SUBPASS_EXTERNAL)
                    .dst_subpass(0)
                    .src_stage_mask(vk::PipelineStageFlags::TOP_OF_PIPE)
                    .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                    .dst_access_mask(
                        vk::AccessFlags::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    ),
                vk::SubpassDependency::default()
                    .src_subpass(0)
                    .dst_subpass(vk::SUBPASS_EXTERNAL)
                    .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                    .dst_stage_mask(vk::PipelineStageFlags::TRANSFER)
                    .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ),
            ];
            let render_pass_info = vk::RenderPassCreateInfo::default()
                .attachments(&attachments)
                .subpasses(std::slice::from_ref(&subpass))
                .dependencies(&dependencies);
            let render_pass = match unsafe { self.device.create_render_pass(&render_pass_info, None) } {
                Ok(render_pass) => render_pass,
                Err(error) => {
                    unsafe {
                        self.device.destroy_image_view(image_view, None);
                        self.device.destroy_image(image, None);
                        self.device.free_memory(memory, None);
                    }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            let framebuffer_attachments = [image_view];
            let framebuffer_info = vk::FramebufferCreateInfo::default()
                .render_pass(render_pass)
                .attachments(&framebuffer_attachments)
                .width(logical_width_pixels)
                .height(descriptor.height)
                .layers(1);
            let framebuffer = match unsafe { self.device.create_framebuffer(&framebuffer_info, None) } {
                Ok(framebuffer) => framebuffer,
                Err(error) => {
                    unsafe {
                        self.device.destroy_render_pass(render_pass, None);
                        self.device.destroy_image_view(image_view, None);
                        self.device.destroy_image(image, None);
                        self.device.free_memory(memory, None);
                    }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            Ok(VulkanGuestColorTarget {
                device: Arc::clone(&self.device),
                accounting_charge: Some(accounting_charge),
                image,
                memory,
                image_view,
                render_pass,
                framebuffer,
                descriptor,
                logical_width_pixels,
                allocation: resolved.allocation,
                guest_buffer,
                guest_buffer_offset: resolved.allocation_offset,
                writeback_byte_len,
            })
        }


        /// Allocate an optimal-tiled Vulkan image matching the validated
        /// single-layer 2D Switch texture header. The image is created with all
        /// declared mips and transfer-destination/sample usage; data remains
        /// UNDEFINED until a fence-owned upload ticket completes.
        /// Run an isolated B197 RT0 PITCH upload/attachment/writeback test.
        ///
        /// The test seeds a temporary 64x4 RGBA8 guest buffer, uploads it to a
        /// Vulkan image, clears only its first pixel through the LOAD render
        /// pass, writes it back, waits for a real queue fence and verifies that
        /// untouched pixels survive. It never reads or modifies title memory.
        #[cfg(feature = "graphics-diagnostics")]
        pub fn run_guest_color_target_pitch_diagnostic(
            &self,
        ) -> super::VulkanGuestColorTargetDiagnosticReport {
            use super::{
                VulkanGuestColorTargetDiagnosticReport as Report,
                VulkanGuestColorTargetDiagnosticStatus as Status,
            };

            let mut report = Report::default();
            let Some(manager) = self.gpu_memory_manager.as_ref() else {
                report.failure = Some("DEVICE GPU MEMORY MANAGER UNAVAILABLE");
                report.buffer_allocation = Status::Failed;
                return report;
            };
            if let Err(error) = unsafe { self.device.device_wait_idle() } {
                report.failure = Some("INITIAL DEVICE-IDLE CHECK FAILED");
                report.vulkan_error = Some(error);
                return report;
            }

            let baseline = manager.stats();
            let allocation = match manager.allocate(4096, 4096, ResourceAccess::ReadWrite) {
                Ok(identity) => identity,
                Err(_) => {
                    report.failure = Some("ISOLATED GUEST BUFFER ALLOCATION FAILED");
                    report.buffer_allocation = Status::Failed;
                    return report;
                }
            };
            report.buffer_allocation = Status::Passed;

            let cleanup = |target: Option<VulkanGuestColorTarget>,
                           command_pool: Option<vk::CommandPool>,
                           fence: Option<vk::Fence>| -> bool {
                drop(target);
                unsafe {
                    if let Some(fence) = fence {
                        self.device.destroy_fence(fence, None);
                    }
                    if let Some(pool) = command_pool {
                        self.device.destroy_command_pool(pool, None);
                    }
                }
                manager.release(allocation).is_ok()
            };
            let verify_reclamation = |released: bool| {
                let after = manager.stats();
                released
                    && after.allocation_count == baseline.allocation_count
                    && after.used_bytes == baseline.used_bytes
            };

            let mut seed = [0u8; 1024];
            for pixel in seed.chunks_exact_mut(4) {
                pixel.copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);
            }
            if manager.write_cpu(allocation, 0, &seed).is_err()
                || manager.flush_cpu_writes(allocation, 0, seed.len() as u64).is_err()
            {
                report.failure = Some("GUEST BUFFER INITIALIZATION OR FLUSH FAILED");
                let released = cleanup(None, None, None);
                report.resource_reclamation = if verify_reclamation(released) {
                    Status::Passed
                } else {
                    Status::Failed
                };
                return report;
            }

            let descriptor = MaxwellColorTargetDescriptor {
                index: 0,
                gpu_address: allocation.gpu_virtual_address,
                width: 256,
                height: 4,
                format: crate::maxwell_render_target_state::MaxwellColorTargetFormat {
                    raw: 0xd5,
                    vk_format: vk::Format::R8G8B8A8_UNORM,
                    bytes_per_pixel: 4,
                },
                layout: crate::maxwell_render_target_state::MaxwellColorTargetLayout::Pitch,
                third_dimension: 1,
                third_dimension_is_depth: false,
                raw_array_pitch: 0,
                layer_offset: 0,
                raw_memory_layout: 1 << 12,
            };
            let target = match self.create_guest_color_target(manager, descriptor) {
                Ok(target) => target,
                Err(_) => {
                    report.failure = Some("B197 RT0 VULKAN IMAGE OR ATTACHMENT CREATION FAILED");
                    let released = cleanup(None, None, None);
                    report.resource_reclamation = if verify_reclamation(released) {
                        Status::Passed
                    } else {
                        Status::Failed
                    };
                    return report;
                }
            };
            report.image_allocation = Status::Passed;

            let pool_info = vk::CommandPoolCreateInfo::default()
                .queue_family_index(self.graphics_queue_family)
                .flags(vk::CommandPoolCreateFlags::TRANSIENT);
            let command_pool = match unsafe { self.device.create_command_pool(&pool_info, None) } {
                Ok(pool) => pool,
                Err(error) => {
                    report.failure = Some("DIAGNOSTIC COMMAND POOL CREATION FAILED");
                    report.vulkan_error = Some(error);
                    let released = cleanup(Some(target), None, None);
                    report.resource_reclamation = if verify_reclamation(released) {
                        Status::Passed
                    } else {
                        Status::Failed
                    };
                    return report;
                }
            };
            let allocate_info = vk::CommandBufferAllocateInfo::default()
                .command_pool(command_pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            let command_buffer = match unsafe { self.device.allocate_command_buffers(&allocate_info) } {
                Ok(buffers) if buffers.len() == 1 => buffers[0],
                Ok(_) => {
                    report.failure = Some("DIAGNOSTIC COMMAND BUFFER COUNT WAS INVALID");
                    let released = cleanup(Some(target), Some(command_pool), None);
                    report.resource_reclamation = if verify_reclamation(released) {
                        Status::Passed
                    } else {
                        Status::Failed
                    };
                    return report;
                }
                Err(error) => {
                    report.failure = Some("DIAGNOSTIC COMMAND BUFFER ALLOCATION FAILED");
                    report.vulkan_error = Some(error);
                    let released = cleanup(Some(target), Some(command_pool), None);
                    report.resource_reclamation = if verify_reclamation(released) {
                        Status::Passed
                    } else {
                        Status::Failed
                    };
                    return report;
                }
            };
            let fence = match unsafe { self.device.create_fence(&vk::FenceCreateInfo::default(), None) } {
                Ok(fence) => fence,
                Err(error) => {
                    report.failure = Some("DIAGNOSTIC FENCE CREATION FAILED");
                    report.vulkan_error = Some(error);
                    let released = cleanup(Some(target), Some(command_pool), None);
                    report.resource_reclamation = if verify_reclamation(released) {
                        Status::Passed
                    } else {
                        Status::Failed
                    };
                    return report;
                }
            };

            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            if let Err(error) = unsafe { self.device.begin_command_buffer(command_buffer, &begin) } {
                report.failure = Some("DIAGNOSTIC COMMAND BUFFER BEGIN FAILED");
                report.vulkan_error = Some(error);
                let released = cleanup(Some(target), Some(command_pool), Some(fence));
                report.resource_reclamation = if verify_reclamation(released) {
                    Status::Passed
                } else {
                    Status::Failed
                };
                return report;
            }

            unsafe {
                target.record_pitch_upload(&self.device, command_buffer);
                let target_begin = vk::RenderPassBeginInfo::default()
                    .render_pass(target.render_pass())
                    .framebuffer(target.framebuffer())
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: target.extent(),
                    });
                self.device.cmd_begin_render_pass(
                    command_buffer,
                    &target_begin,
                    vk::SubpassContents::INLINE,
                );
                let clear_attachments = [vk::ClearAttachment::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .color_attachment(0)
                    .clear_value(vk::ClearValue {
                        color: vk::ClearColorValue {
                            float32: [1.0, 0.0, 0.0, 1.0],
                        },
                    })];
                let clear_rects = [vk::ClearRect::default()
                    .rect(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: vk::Extent2D { width: 1, height: 1 },
                    })
                    .base_array_layer(0)
                    .layer_count(1)];
                self.device.cmd_clear_attachments(
                    command_buffer,
                    &clear_attachments,
                    &clear_rects,
                );
                self.device.cmd_end_render_pass(command_buffer);
                target.record_pitch_writeback(&self.device, command_buffer);
            }
            if let Err(error) = unsafe { self.device.end_command_buffer(command_buffer) } {
                report.failure = Some("DIAGNOSTIC COMMAND BUFFER RECORDING FAILED");
                report.vulkan_error = Some(error);
                let released = cleanup(Some(target), Some(command_pool), Some(fence));
                report.resource_reclamation = if verify_reclamation(released) {
                    Status::Passed
                } else {
                    Status::Failed
                };
                return report;
            }

            let command_buffers = [command_buffer];
            let submit = [vk::SubmitInfo::default().command_buffers(&command_buffers)];
            let submit_result = {
                let _queue_guard = self.graphics_queue_lock.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                unsafe { self.device.queue_submit(self.graphics_queue, &submit, fence) }
            };
            if let Err(error) = submit_result {
                report.failure = Some("DIAGNOSTIC GPU QUEUE SUBMISSION FAILED");
                report.vulkan_error = Some(error);
                let released = cleanup(Some(target), Some(command_pool), Some(fence));
                report.resource_reclamation = if verify_reclamation(released) {
                    Status::Passed
                } else {
                    Status::Failed
                };
                return report;
            }

            if let Err(error) = unsafe { self.device.wait_for_fences(&[fence], true, u64::MAX) } {
                report.failure = Some("DIAGNOSTIC FENCE WAIT FAILED");
                report.vulkan_error = Some(error);
                match unsafe { self.device.device_wait_idle() } {
                    Ok(()) => {
                        let released = cleanup(Some(target), Some(command_pool), Some(fence));
                        report.resource_reclamation = if verify_reclamation(released) {
                            Status::Passed
                        } else {
                            Status::Failed
                        };
                    }
                    Err(_) => {
                        // Never destroy resources while queue completion is unknown.
                        core::mem::forget(target);
                        core::mem::forget(command_pool);
                        core::mem::forget(fence);
                        report.resource_reclamation = Status::Failed;
                        report.failure = Some("FENCE AND DEVICE-IDLE PROOFS FAILED; GPU RESOURCES RETAINED");
                    }
                }
                report.fence_completion = Status::Failed;
                return report;
            }
            report.fence_completion = Status::Passed;

            match manager.read_cpu(allocation, 0, seed.len()) {
                Ok(readback) if readback.len() == seed.len() => {
                    let first_pixel_matches = readback[0..4] == [255, 0, 0, 255];
                    let untouched_pixels_preserved = readback[4..]
                        .chunks_exact(4)
                        .all(|pixel| pixel == [0x11, 0x22, 0x33, 0x44]);
                    report.color_attachment_clear = if first_pixel_matches {
                        Status::Passed
                    } else {
                        Status::Failed
                    };
                    report.buffer_to_image_upload = if untouched_pixels_preserved {
                        Status::Passed
                    } else {
                        Status::Failed
                    };
                    report.image_to_buffer_writeback = if first_pixel_matches
                        && untouched_pixels_preserved
                    {
                        Status::Passed
                    } else {
                        Status::Failed
                    };
                    report.readback_validation = if first_pixel_matches
                        && untouched_pixels_preserved
                    {
                        Status::Passed
                    } else {
                        Status::Failed
                    };
                    if report.readback_validation != Status::Passed {
                        report.failure = Some("RT0 PIXEL READBACK DID NOT MATCH EXPECTED TEST PATTERN");
                    }
                }
                _ => {
                    report.failure = Some("RT0 GUEST BUFFER READBACK FAILED");
                    report.readback_validation = Status::Failed;
                    report.image_to_buffer_writeback = Status::Failed;
                }
            }

            let released = cleanup(Some(target), Some(command_pool), Some(fence));
            report.resource_reclamation = if verify_reclamation(released) {
                Status::Passed
            } else {
                Status::Failed
            };
            if report.resource_reclamation != Status::Passed && report.failure.is_none() {
                report.failure = Some("RT0 GPU RESOURCES WERE NOT FULLY RECLAIMED");
            }
            report
        }

        pub fn create_guest_texture_image(
            &self,
            memory_manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
            header: MaxwellTextureHeader,
        ) -> Result<VulkanGuestSurfaceImage, VulkanAndroidBootstrapError> {
            if header.texture_type != crate::maxwell_texture_state::MaxwellTextureType::TwoD
                && header.texture_type != crate::maxwell_texture_state::MaxwellTextureType::TwoDNoMipmap
            {
                return Err(VulkanAndroidBootstrapError::UnsupportedGuestTextureLayout);
            }
            if header.depth_or_layers != 1
                || header.width == 0
                || header.height == 0
                || header.storage_byte_len == 0
                || header.storage_byte_len > crate::maxwell_texture_state::MAX_TEXTURE_UPLOAD_BYTES
            {
                return Err(VulkanAndroidBootstrapError::UnsupportedGuestTextureLayout);
            }
            let mip_levels = u32::from(header.max_mip_level) + 1;
            if header.texture_type == crate::maxwell_texture_state::MaxwellTextureType::TwoDNoMipmap
                && mip_levels != 1
            {
                return Err(VulkanAndroidBootstrapError::UnsupportedGuestTextureLayout);
            }
            let format = header.format.vk_format;
            let properties = unsafe {
                self.instance.get_physical_device_format_properties(self.physical_device, format)
            };
            let required = vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::TRANSFER_DST;
            if !properties.optimal_tiling_features.contains(required) {
                return Err(VulkanAndroidBootstrapError::UnsupportedGuestSurfaceFormat);
            }
            let image_info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(vk::Extent3D { width: header.width, height: header.height, depth: 1 })
                .mip_levels(mip_levels)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let image = unsafe { self.device.create_image(&image_info, None)? };
            let requirements = unsafe { self.device.get_image_memory_requirements(image) };
            let memory_type_index = (0..self.memory_properties.memory_type_count)
                .filter(|index| requirements.memory_type_bits & (1u32 << index) != 0)
                .find(|index| self.memory_properties.memory_types[*index as usize]
                    .property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
                .or_else(|| (0..self.memory_properties.memory_type_count)
                    .find(|index| requirements.memory_type_bits & (1u32 << index) != 0));
            let Some(memory_type_index) = memory_type_index else {
                unsafe { self.device.destroy_image(image, None); }
                return Err(VulkanAndroidBootstrapError::NoCompatibleImageMemoryType);
            };
            let accounting_charge = match memory_manager.charge_external_backing_lease(requirements.size) {
                Ok(charge) => charge,
                Err(_) => {
                    unsafe { self.device.destroy_image(image, None); }
                    return Err(VulkanAndroidBootstrapError::GuestGpuMemoryBudgetExceeded);
                }
            };
            let allocation_info = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type_index);
            let memory = match unsafe { self.device.allocate_memory(&allocation_info, None) } {
                Ok(memory) => memory,
                Err(error) => {

                    unsafe { self.device.destroy_image(image, None); }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            if let Err(error) = unsafe { self.device.bind_image_memory(image, memory, 0) } {
                unsafe {
                    self.device.free_memory(memory, None);
                    self.device.destroy_image(image, None);
                }

                return Err(VulkanAndroidBootstrapError::Vulkan(error));
            }
            let (view_base_mip_level, view_level_count) = header
                .view_mip_range()
                .map_err(|_| VulkanAndroidBootstrapError::UnsupportedGuestTextureLayout)?;
            let component_mapping = header
                .vk_component_mapping()
                .map_err(|_| VulkanAndroidBootstrapError::UnsupportedGuestTextureLayout)?;
            let view_info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format)
                .components(component_mapping)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: view_base_mip_level,
                    level_count: view_level_count,
                    base_array_layer: 0,
                    layer_count: 1,
                });
            let image_view = match unsafe { self.device.create_image_view(&view_info, None) } {
                Ok(view) => view,
                Err(error) => {
                    unsafe {
                        self.device.destroy_image(image, None);
                        self.device.free_memory(memory, None);
                    }

                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            let layout = GuestSurfaceLayout {
                compression_requested: false,
                hardware_compression_eligible: false,
                compression_kind: crate::switch1_gpu_compression::TegraCompressionKind::Generic16Bx2,
                storage_alignment_bytes: crate::switch1_gpu_compression::HORIZON_TEXTURE_DEFAULT_ALIGNMENT_BYTES,
                uncompressed_storage_bytes: header.level_zero_byte_len,
                allocated_storage_bytes: header.storage_byte_len,
                layer_stride_bytes: 0,
                zcull_bytes: 0,
            };
            Ok(VulkanGuestSurfaceImage {
                device: Arc::clone(&self.device),

                accounting_charge: Some(accounting_charge),
                accounted_bytes: requirements.size,
                image,
                image_view,
                memory,
                format,
                layout,
                representation: HostSurfaceRepresentation::UncompressedFallback,
                extent: vk::Extent2D { width: header.width, height: header.height },
                mip_levels,
                array_layers: 1,
                current_layout: vk::ImageLayout::UNDEFINED,
                pending_upload: None,
                source_identity: None,
                source_revision: None,
            })
        }


        /// Upload a deswizzled Switch 2D texture through a dedicated staging
        /// buffer, command pool and fence. The pending transfer is stored on
        /// the image itself; callers must retire it before using its image view.
        /// Dropping the image waits for the upload fence before freeing either
        /// the image or its staging resources.
        pub fn upload_guest_texture(
            &self,
            memory_manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
            image: &mut VulkanGuestSurfaceImage,
            payload: &DeswizzledTexturePayload,
        ) -> Result<(), VulkanAndroidBootstrapError> {
            if image.pending_upload.is_some() {
                return Err(VulkanAndroidBootstrapError::TextureUploadAlreadyPending);
            }
            if image.current_layout != vk::ImageLayout::UNDEFINED
                || payload.format != image.format
                || payload.width != image.extent.width
                || payload.height != image.extent.height
                || u32::from(payload.mip_levels) != image.mip_levels
                || image.array_layers != 1
                || payload.bytes.is_empty()
                || payload.bytes.len() as u64 > crate::maxwell_texture_state::MAX_TEXTURE_UPLOAD_BYTES
            {
                return Err(VulkanAndroidBootstrapError::InvalidGuestTexturePayload);
            }
            let copy_regions = payload.vk_buffer_image_copy_regions()
                .map_err(|_| VulkanAndroidBootstrapError::InvalidGuestTexturePayload)?;
            if copy_regions.len() != image.mip_levels as usize
                || copy_regions.iter().any(|region| region.buffer_offset % 4 != 0)
            {
                return Err(VulkanAndroidBootstrapError::InvalidGuestTexturePayload);
            }
            let payload_size = u64::try_from(payload.bytes.len())
                .map_err(|_| VulkanAndroidBootstrapError::InvalidGuestTexturePayload)?;
            let buffer_info = vk::BufferCreateInfo::default()
                .size(payload_size)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            let staging_buffer = unsafe { self.device.create_buffer(&buffer_info, None)? };
            let requirements = unsafe { self.device.get_buffer_memory_requirements(staging_buffer) };
            let required = vk::MemoryPropertyFlags::HOST_VISIBLE;
            let coherent = vk::MemoryPropertyFlags::HOST_COHERENT;
            let memory_type_index = (0..self.memory_properties.memory_type_count)
                .filter(|index| requirements.memory_type_bits & (1u32 << index) != 0)
                .find(|index| self.memory_properties.memory_types[*index as usize]
                    .property_flags.contains(required | coherent))
                .or_else(|| (0..self.memory_properties.memory_type_count)
                    .find(|index| {
                        requirements.memory_type_bits & (1u32 << index) != 0
                            && self.memory_properties.memory_types[*index as usize]
                                .property_flags.contains(required)
                    }));
            let Some(memory_type_index) = memory_type_index else {
                unsafe { self.device.destroy_buffer(staging_buffer, None); }
                return Err(VulkanAndroidBootstrapError::NoHostVisibleTextureMemoryType);
            };
            let properties = self.memory_properties.memory_types[memory_type_index as usize].property_flags;
            let accounting_charge = match memory_manager.charge_external_backing_lease(requirements.size) {
                Ok(charge) => charge,
                Err(_) => {
                    unsafe { self.device.destroy_buffer(staging_buffer, None); }
                    return Err(VulkanAndroidBootstrapError::GuestGpuMemoryBudgetExceeded);
                }
            };
            let allocation_info = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type_index);
            let staging_memory = match unsafe { self.device.allocate_memory(&allocation_info, None) } {
                Ok(memory) => memory,
                Err(error) => {

                    unsafe { self.device.destroy_buffer(staging_buffer, None); }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            if let Err(error) = unsafe { self.device.bind_buffer_memory(staging_buffer, staging_memory, 0) } {
                unsafe {
                    self.device.free_memory(staging_memory, None);
                    self.device.destroy_buffer(staging_buffer, None);
                }

                return Err(VulkanAndroidBootstrapError::Vulkan(error));
            }
            let mapped = match unsafe {
                self.device.map_memory(
                    staging_memory,
                    0,
                    requirements.size,
                    vk::MemoryMapFlags::empty(),
                )
            } {
                Ok(pointer) => pointer,
                Err(error) => {
                    unsafe {
                        self.device.free_memory(staging_memory, None);
                        self.device.destroy_buffer(staging_buffer, None);
                    }

                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            unsafe {
                core::ptr::copy_nonoverlapping(
                    payload.bytes.as_ptr(),
                    mapped.cast::<u8>(),
                    payload.bytes.len(),
                );
            }
            if !properties.contains(coherent) {
                let flush = vk::MappedMemoryRange::default()
                    .memory(staging_memory)
                    .offset(0)
                    .size(vk::WHOLE_SIZE);
                if let Err(error) = unsafe { self.device.flush_mapped_memory_ranges(&[flush]) } {
                    unsafe {
                        self.device.unmap_memory(staging_memory);
                        self.device.free_memory(staging_memory, None);
                        self.device.destroy_buffer(staging_buffer, None);
                    }

                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            }
            unsafe { self.device.unmap_memory(staging_memory); }

            let pool_info = vk::CommandPoolCreateInfo::default()
                .queue_family_index(self.graphics_queue_family)
                .flags(vk::CommandPoolCreateFlags::TRANSIENT);
            let command_pool = match unsafe { self.device.create_command_pool(&pool_info, None) } {
                Ok(pool) => pool,
                Err(error) => {
                    unsafe {
                        self.device.free_memory(staging_memory, None);
                        self.device.destroy_buffer(staging_buffer, None);
                    }

                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            let allocate_info = vk::CommandBufferAllocateInfo::default()
                .command_pool(command_pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            let command_buffer = match unsafe { self.device.allocate_command_buffers(&allocate_info) } {
                Ok(buffers) if buffers.len() == 1 => buffers[0],
                Ok(_) => {
                    unsafe {
                        self.device.destroy_command_pool(command_pool, None);
                        self.device.free_memory(staging_memory, None);
                        self.device.destroy_buffer(staging_buffer, None);
                    }

                    return Err(VulkanAndroidBootstrapError::InitializationInvariant);
                }
                Err(error) => {
                    unsafe {
                        self.device.destroy_command_pool(command_pool, None);
                        self.device.free_memory(staging_memory, None);
                        self.device.destroy_buffer(staging_buffer, None);
                    }

                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            let fence_info = vk::FenceCreateInfo::default();
            let fence = match unsafe { self.device.create_fence(&fence_info, None) } {
                Ok(fence) => fence,
                Err(error) => {
                    unsafe {
                        self.device.destroy_command_pool(command_pool, None);
                        self.device.free_memory(staging_memory, None);
                        self.device.destroy_buffer(staging_buffer, None);
                    }

                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            if let Err(error) = unsafe { self.device.begin_command_buffer(command_buffer, &begin) } {
                unsafe {
                    self.device.destroy_fence(fence, None);
                    self.device.destroy_command_pool(command_pool, None);
                    self.device.free_memory(staging_memory, None);
                    self.device.destroy_buffer(staging_buffer, None);
                }

                return Err(VulkanAndroidBootstrapError::Vulkan(error));
            }

            let range = vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: image.mip_levels,
                base_array_layer: 0,
                layer_count: 1,
            };
            let to_transfer = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image.image)
                .subresource_range(range);
            unsafe {
                self.device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_transfer],
                );
                self.device.cmd_copy_buffer_to_image(
                    command_buffer,
                    staging_buffer,
                    image.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &copy_regions,
                );
            }
            let to_sample = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image.image)
                .subresource_range(range);
            unsafe {
                self.device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::VERTEX_SHADER
                        | vk::PipelineStageFlags::FRAGMENT_SHADER
                        | vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_sample],
                );
            }
            if let Err(error) = unsafe { self.device.end_command_buffer(command_buffer) } {
                unsafe {
                    self.device.destroy_fence(fence, None);
                    self.device.destroy_command_pool(command_pool, None);
                    self.device.free_memory(staging_memory, None);
                    self.device.destroy_buffer(staging_buffer, None);
                }

                return Err(VulkanAndroidBootstrapError::Vulkan(error));
            }
            let command_buffers = [command_buffer];
            let submit = [vk::SubmitInfo::default().command_buffers(&command_buffers)];
            let submit_result = {
                let _queue_guard = self.graphics_queue_lock.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                unsafe { self.device.queue_submit(self.graphics_queue, &submit, fence) }
            };
            if let Err(error) = submit_result {
                unsafe {
                    self.device.destroy_fence(fence, None);
                    self.device.destroy_command_pool(command_pool, None);
                    self.device.free_memory(staging_memory, None);
                    self.device.destroy_buffer(staging_buffer, None);
                }

                return Err(VulkanAndroidBootstrapError::Vulkan(error));
            }

            image.pending_upload = Some(PendingTextureUpload {
                device: Arc::clone(&self.device),
                _accounting_charge: accounting_charge,
                staging_buffer,
                staging_memory,
                command_pool,
                fence,
                source_identity: payload.source.identity,
                source_revision: payload.source.content_revision,
            });
            Ok(())
        }

        /// Resolve the captured TIC/TSC descriptors through guest GPU memory,
        /// revision-check and deswizzle the Switch texture allocation, allocate
        /// the matching Vulkan image and submit its fence-owned upload.
        ///
        /// The returned image is not yet ready for sampled-image binding. The
        /// caller must call `image.retire_texture_upload()` and retain the
        /// resource through every draw submission fence that samples it.
        pub fn create_and_upload_guest_texture<R: GuestGpuMemoryReader>(
            &self,
            memory_manager: &TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
            snapshot: &MaxwellRenderStateSnapshot,
            texture_index: u32,
            sampler_index: u32,
            reader: &R,
        ) -> Result<VulkanGuestTextureResource, VulkanAndroidBootstrapError> {
            let (binding, payload) =
                crate::maxwell_texture_state::read_and_deswizzle_texture(
                    snapshot,
                    texture_index,
                    sampler_index,
                    reader,
                )
                .map_err(|_| VulkanAndroidBootstrapError::InvalidGuestTexturePayload)?;
            let mut image = self.create_guest_texture_image(
                memory_manager,
                binding.image_header,
            )?;
            self.upload_guest_texture(memory_manager, &mut image, &payload)?;
            Ok(VulkanGuestTextureResource {
                image,
                texture_index,
                sampler_index,
                sampler_state: binding.sampler,
                header_identity: binding.header_descriptor.identity,
                header_revision: binding.header_descriptor.content_revision,
                sampler_identity: binding.sampler_descriptor.identity,
                sampler_revision: binding.sampler_descriptor.content_revision,
            })
        }

        /// Create a VkSampler only when the guest filtering modes and feature
        /// requirements can be represented exactly by this Vulkan device.
        /// Custom border colors and unsupported cube filtering remain fail-closed.
        pub fn create_guest_texture_sampler(
            &self,
            sampler: MaxwellTextureSampler,
            normalized_coordinates: bool,
        ) -> Result<VulkanGuestTextureSampler, VulkanAndroidBootstrapError> {
            if sampler.anisotropy > 1.0 {
                if !self.sampler_anisotropy_supported
                    || sampler.anisotropy > self.max_sampler_anisotropy
                {
                    return Err(VulkanAndroidBootstrapError::UnsupportedGuestTextureSampler);
                }
            }
            let create_info = sampler.to_vk_create_info(normalized_coordinates)
                .ok_or(VulkanAndroidBootstrapError::UnsupportedGuestTextureSampler)?;
            let handle = unsafe { self.device.create_sampler(&create_info, None)? };
            Ok(VulkanGuestTextureSampler {
                device: Arc::clone(&self.device),
                sampler: handle,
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
                FallibleArc::clone(&self.gpu_memory_device),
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
                FallibleArc::clone(&self.gpu_memory_device),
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

        /// Refresh the GPU backing admission ceiling from Android memory pressure.
        /// Setting zero suspends new guest GPU allocations without invalidating
        /// resources that are still referenced by submitted work.
        pub fn set_tegra_gpu_memory_budget_limit(
            &self,
            budget_bytes: u64,
        ) -> Option<crate::tegra_gpu_memory::GpuMemoryStats> {
            self.gpu_memory_manager.as_ref()
                .map(|manager| manager.set_budget_limit(budget_bytes))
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

            let pre_transform = super::select_surface_pre_transform(
                capabilities.supported_transforms,
                capabilities.current_transform,
            )
            .ok_or(VulkanAndroidBootstrapError::NoSupportedSurfaceTransform)?;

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
            let transfer_dst_supported =
                capabilities.supported_usage_flags.contains(vk::ImageUsageFlags::TRANSFER_DST);
            let image_usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
                | if transfer_dst_supported {
                    vk::ImageUsageFlags::TRANSFER_DST
                } else {
                    vk::ImageUsageFlags::empty()
                };
            let create_info = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count(image_count)
                .image_format(surface_format.format)
                .image_color_space(surface_format.color_space)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(image_usage)
                .image_sharing_mode(sharing_mode)
                .queue_family_indices(queue_indices)
                .pre_transform(pre_transform)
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

            let mut image_views = Vec::new();
            let mut framebuffers = Vec::new();
            let mut render_finished_semaphores = Vec::new();
            if image_views.try_reserve_exact(images.len()).is_err()
                || framebuffers.try_reserve_exact(images.len()).is_err()
                || render_finished_semaphores.try_reserve_exact(images.len()).is_err()
            {
                // No child objects have been created yet; retire only this new swapchain.
                unsafe { loader.destroy_swapchain(handle, None); }
                return Err(VulkanAndroidBootstrapError::MetadataAllocationFailure);
            }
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

            // A compatible LOAD pass lets an offscreen guest target be
            // blitted to the acquired swapchain image before presentation.
            let load_attachment = [vk::AttachmentDescription::default()
                .format(surface_format.format)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::LOAD)
                .store_op(vk::AttachmentStoreOp::STORE)
                .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                .initial_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .final_layout(vk::ImageLayout::PRESENT_SRC_KHR)];
            let load_render_pass_info = vk::RenderPassCreateInfo::default()
                .attachments(&load_attachment)
                .subpasses(std::slice::from_ref(&subpass))
                .dependencies(&dependency);
            let load_render_pass = match unsafe {
                self.device.create_render_pass(&load_render_pass_info, None)
            } {
                Ok(render_pass) => render_pass,
                Err(error) => {
                    unsafe {
                        self.device.destroy_render_pass(render_pass, None);
                        for view in image_views.drain(..) {
                            self.device.destroy_image_view(view, None);
                        }
                        loader.destroy_swapchain(handle, None);
                    }
                    return Err(VulkanAndroidBootstrapError::Vulkan(error));
                }
            };

            // framebuffers was reserved above before the first image view exists.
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
                            self.device.destroy_render_pass(load_render_pass, None);
                            self.device.destroy_render_pass(render_pass, None);
                            for view in image_views.drain(..) { self.device.destroy_image_view(view, None); }
                            loader.destroy_swapchain(handle, None);
                        }
                        return Err(VulkanAndroidBootstrapError::Vulkan(error));
                    }
                }
            }

            let semaphore_info = vk::SemaphoreCreateInfo::default();
            // render_finished_semaphores was reserved before creating child objects.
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
                            self.device.destroy_render_pass(load_render_pass, None);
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
                current_transform: capabilities.current_transform,
                pre_transform,
                application_pre_rotation_required: pre_transform == capabilities.current_transform
                    && capabilities.current_transform
                        != vk::SurfaceTransformFlagsKHR::IDENTITY,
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
                load_render_pass,
                transfer_dst_supported,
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
            VulkanGraphicsDrawExecutor::create(
                Arc::clone(&self.device),
                self.memory_properties,
                self.non_coherent_atom_size,
                initial_upload_capacity,
                self.graphics_limits,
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

        /// Establish a device-wide completion boundary for fatal fence recovery
        /// and teardown. Only after this succeeds may callers cancel retained
        /// submissions and release guest PFN/image owners whose frame fence
        /// could not be queried successfully.
        pub fn wait_for_device_idle(&self) -> Result<(), vk::Result> {
            unsafe { self.device.device_wait_idle() }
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
                vk::Image,
                vk::Framebuffer,
                vk::RenderPass,
                bool,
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
            let swapchain_image = match swapchain.images.get(image_index_usize).copied() {
                Some(image) => image,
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
                    swapchain_image,
                    framebuffer,
                    swapchain.load_render_pass,
                    swapchain.transfer_dst_supported,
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
                let submit_result = {
                    let _queue_guard = self.graphics_queue_lock.lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    unsafe {
                        self.device.queue_submit(
                            self.graphics_queue,
                            &submit,
                            frame_sync.in_flight_fence,
                        )
                    }
                };
                if let Err(submit_error) = submit_result {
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
                let present_result = {
                    let _queue_guard = self.graphics_queue_lock.lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    swapchain.loader.queue_present(self.present_queue, &present_info)
                };
                let present_suboptimal = match present_result {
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
            mut record_draws: F,
        ) -> Result<super::SwapchainPresentStatus, vk::Result>
        where
            F: FnMut(
                vk::CommandBuffer,
                vk::Format,
                vk::RenderPass,
                vk::Extent2D,
            ) -> Result<(), vk::Result>,
        {
            self.present_frame_with_recorder_tracked(
                clear_color,
                |command_buffer, format, render_pass, extent, _image, _framebuffer, _load_pass, _transfer_dst| {
                    record_draws(command_buffer, format, render_pass, extent)
                },
            )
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
            self.present_frame_with_recorder_tracked(clear_color, |_, _, _, _, _, _, _, _| Ok(()))
        }

        /// Present a native Rust UI made from solid-color rectangles.
        ///
        /// Rectangles are clipped to the swapchain extent. Consecutive
        /// same-color rectangles are batched into one vkCmdClearAttachments
        /// call, so the shell can draw panels and bitmap text without a
        /// Kotlin view hierarchy, guest shader pipeline or descriptor set.
        pub fn present_overlay_rects_tracked(
            &mut self,
            clear_color: [f32; 4],
            overlays: &[super::VulkanOverlayRect],
        ) -> Result<super::SwapchainPresentOutcome, super::SwapchainPresentError> {
            if overlays.iter().any(|overlay| {
                overlay.color.iter().any(|component| {
                    !component.is_finite() || !(0.0..=1.0).contains(component)
                })
            }) {
                return Err(super::SwapchainPresentError {
                    error: vk::Result::ERROR_VALIDATION_FAILED_EXT,
                    submitted: false,
                });
            }

            let device = Arc::clone(&self.device);
            self.present_frame_with_recorder_tracked(
                clear_color,
                move |command_buffer, _format, _render_pass, extent, _image, _framebuffer, _load_pass, _transfer_dst| {
                    let mut start = 0usize;
                    while start < overlays.len() {
                        let color = overlays[start].color;
                        let color_bits = color.map(f32::to_bits);
                        let mut end = start + 1;
                        while end < overlays.len()
                            && overlays[end].color.map(f32::to_bits) == color_bits
                        {
                            end += 1;
                        }

                        let mut clear_rects = Vec::new();
                        clear_rects
                            .try_reserve_exact(end - start)
                            .map_err(|_| vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
                        for overlay in &overlays[start..end] {
                            if let Some(rect) = clipped_overlay_rect(*overlay, extent) {
                                clear_rects.push(rect);
                            }
                        }

                        if !clear_rects.is_empty() {
                            let attachments = [vk::ClearAttachment::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .color_attachment(0)
                                .clear_value(vk::ClearValue {
                                    color: vk::ClearColorValue { float32: color },
                                })];
                            // SAFETY: The callback runs inside the active render
                            // pass. Rectangles are clipped to the current image,
                            // target color attachment zero is the swapchain color
                            // attachment, and the command buffer is recording.
                            unsafe {
                                device.cmd_clear_attachments(
                                    command_buffer,
                                    &attachments,
                                    &clear_rects,
                                );
                            }
                        }
                        start = end;
                    }
                    Ok(())
                },
            )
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
                |cmd, format, render_pass, extent, _image, _framebuffer, _load_pass, _transfer_dst| {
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
            clear_color: [f32; 4],
            executor: &mut VulkanGraphicsDrawExecutor,
            batch: &StagedGraphicsDrawBatch,
            native_buffers: &[crate::maxwell_vulkan_graphics_pipeline::NativeGpuBufferBinding],
        ) -> Result<super::SwapchainPresentOutcome, super::SwapchainPresentError> {
            let mut executor_error: Option<VulkanGraphicsExecutorError> = None;
            let status = self.present_frame_with_recorder_tracked(
                clear_color,
                |cmd, format, render_pass, extent, _image, _framebuffer, _load_pass, _transfer_dst| {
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

        /// Executes a production Maxwell draw using native vertex/index/UBO
        /// buffers and sampled guest texture images. The returned lease token
        /// keeps all texture owners borrowed until the caller observes the
        /// in-flight frame fence signal. Unlike the older wrappers, this also
        /// preserves the token when presentation fails after queue submission.
        pub fn present_graphics_draws_with_native_resources_tracked<'a>(
            &mut self,
            clear_color: [f32; 4],
            executor: &mut VulkanGraphicsDrawExecutor,
            batch: &StagedGraphicsDrawBatch,
            native_buffers: &[NativeGpuBufferBinding],
            native_textures: &'a [NativeGuestTextureBinding<'a>],
        ) -> TrackedGuestTexturePresent<'a> {
            let mut executor_error: Option<VulkanGraphicsExecutorError> = None;
            let mut texture_leases: Option<RecordedGuestTextureLeases<'a>> = None;
            let status = self.present_frame_with_recorder_tracked(
                clear_color,
                |cmd, format, render_pass, extent, _image, _framebuffer, _load_pass, _transfer_dst| {
                    match executor.record_draws_with_native_resources(
                        cmd,
                        format,
                        render_pass,
                        extent,
                        batch,
                        native_buffers,
                        native_textures,
                    ) {
                        Ok(leases) => {
                            texture_leases = Some(leases);
                            Ok(())
                        }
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
            let outcome = match (status, executor_error) {
                (Ok(outcome), None) => Ok(outcome),
                (Err(error), _) => Err(error),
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
            };
            TrackedGuestTexturePresent { outcome, texture_leases }
        }

        /// Render one validated B197 PITCH target into an offscreen Vulkan
        /// color attachment, copy the result into the guest native VkBuffer, and
        /// blit it to the acquired swapchain image when the surface supports it.
        /// The caller must keep `target` alive until the actual frame fence retires.
        pub fn present_graphics_draws_with_native_texture_groups_to_guest_color_target_tracked<'a>(
            &mut self,
            clear_color: [f32; 4],
            executor: &mut VulkanGraphicsDrawExecutor,
            batch: &StagedGraphicsDrawBatch,
            native_buffers: &[NativeGpuBufferBinding],
            native_textures_per_draw: &'a [Vec<NativeGuestTextureBinding<'a>>],
            target: &'a VulkanGuestColorTarget,
        ) -> TrackedGuestTexturePresent<'a> {
            let mut executor_error: Option<VulkanGraphicsExecutorError> = None;
            let mut texture_leases: Option<RecordedGuestTextureLeases<'a>> = None;
            let device = Arc::clone(&self.device);
            let blit_supported = if let Some(swapchain) = self.swapchain.as_ref() {
                if !swapchain.transfer_dst_supported {
                    false
                } else {
                    let target_properties = unsafe {
                        self.instance.get_physical_device_format_properties(
                            self.physical_device, target.format(),
                        )
                    };
                    let swapchain_format = swapchain.info.format;
                    let swapchain_properties = unsafe {
                        self.instance.get_physical_device_format_properties(
                            self.physical_device, swapchain_format,
                        )
                    };
                    target_properties.optimal_tiling_features
                        .contains(vk::FormatFeatureFlags::BLIT_SRC)
                        && swapchain_properties.optimal_tiling_features
                            .contains(vk::FormatFeatureFlags::BLIT_DST)
                }
            } else {
                false
            };
            let status = self.present_frame_with_recorder_tracked(
                clear_color,
                |command_buffer, _swapchain_format, _swapchain_render_pass, swapchain_extent,
                 swapchain_image, framebuffer, load_render_pass, _transfer_dst_supported| {
                    // Leave the initial clear-only swapchain pass. All game
                    // graphics commands execute against the guest's B197 target.
                    unsafe { device.cmd_end_render_pass(command_buffer); }
                    unsafe {
                        target.record_pitch_upload(&device, command_buffer);
                    }
                    let target_begin = vk::RenderPassBeginInfo::default()
                        .render_pass(target.render_pass())
                        .framebuffer(target.framebuffer())
                        .render_area(vk::Rect2D {
                            offset: vk::Offset2D { x: 0, y: 0 },
                            extent: target.extent(),
                        })
                        ;
                    unsafe {
                        device.cmd_begin_render_pass(
                            command_buffer, &target_begin, vk::SubpassContents::INLINE,
                        );
                    }
                    let record = executor.record_draws_with_native_texture_groups_to_guest_target(
                        command_buffer,
                        target.format(),
                        target.render_pass(),
                        target.extent(),
                        batch,
                        native_buffers,
                        native_textures_per_draw,
                        target.descriptor(),
                    );
                    unsafe { device.cmd_end_render_pass(command_buffer); }

                    // Only write guest memory after a fully recorded guest draw.
                    match record {
                        Ok(leases) => {
                            unsafe {
                                target.record_pitch_writeback(&device, command_buffer);
                            }
                            texture_leases = Some(leases);
                        }
                        Err(error) => {
                            executor_error = Some(error);
                        }
                    }

                    if executor_error.is_none() && blit_supported {
                        let to_transfer = [vk::ImageMemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                            .old_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .image(swapchain_image)
                            .subresource_range(vk::ImageSubresourceRange {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                base_mip_level: 0,
                                level_count: 1,
                                base_array_layer: 0,
                                layer_count: 1,
                            })];
                        unsafe {
                            device.cmd_pipeline_barrier(
                                command_buffer,
                                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                                vk::PipelineStageFlags::TRANSFER,
                                vk::DependencyFlags::empty(),
                                &[],
                                &[],
                                &to_transfer,
                            );
                        }
                        let src = target.extent();
                        let dst = swapchain_extent;
                        let destination_rect =
                            crate::maxwell_vulkan_graphics_pipeline::select_16_9_viewport(dst)
                                .map(|(_, scissor)| scissor)
                                .unwrap_or(vk::Rect2D {
                                    offset: vk::Offset2D { x: 0, y: 0 },
                                    extent: dst,
                                });
                        let destination_left = destination_rect.offset.x;
                        let destination_top = destination_rect.offset.y;
                        let destination_right = destination_left
                            .saturating_add(destination_rect.extent.width as i32);
                        let destination_bottom = destination_top
                            .saturating_add(destination_rect.extent.height as i32);
                        let blit = [vk::ImageBlit::default()
                            .src_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                mip_level: 0,
                                base_array_layer: 0,
                                layer_count: 1,
                            })
                            .src_offsets([
                                vk::Offset3D { x: 0, y: 0, z: 0 },
                                vk::Offset3D {
                                    x: src.width as i32,
                                    y: src.height as i32,
                                    z: 1,
                                },
                            ])
                            .dst_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                mip_level: 0,
                                base_array_layer: 0,
                                layer_count: 1,
                            })
                            .dst_offsets([
                                vk::Offset3D {
                                    x: destination_left,
                                    y: destination_top,
                                    z: 0,
                                },
                                vk::Offset3D {
                                    x: destination_right,
                                    y: destination_bottom,
                                    z: 1,
                                },
                            ])];
                        unsafe {
                            device.cmd_blit_image(
                                command_buffer,
                                target.image(),
                                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                                swapchain_image,
                                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                                &blit,
                                vk::Filter::NEAREST,
                            );
                        }
                        let to_color = [vk::ImageMemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                            .dst_access_mask(
                                vk::AccessFlags::COLOR_ATTACHMENT_READ
                                    | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                            )
                            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .image(swapchain_image)
                            .subresource_range(vk::ImageSubresourceRange {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                base_mip_level: 0,
                                level_count: 1,
                                base_array_layer: 0,
                                layer_count: 1,
                            })];
                        unsafe {
                            device.cmd_pipeline_barrier(
                                command_buffer,
                                vk::PipelineStageFlags::TRANSFER,
                                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                                vk::DependencyFlags::empty(),
                                &[],
                                &[],
                                &to_color,
                            );
                        }
                        let present_begin = vk::RenderPassBeginInfo::default()
                            .render_pass(load_render_pass)
                            .framebuffer(framebuffer)
                            .render_area(vk::Rect2D {
                                offset: vk::Offset2D { x: 0, y: 0 },
                                extent: swapchain_extent,
                            });
                        unsafe {
                            device.cmd_begin_render_pass(
                                command_buffer, &present_begin, vk::SubpassContents::INLINE,
                            );
                        }
                    } else {
                        // On unsupported swapchain blit formats, preserve a
                        // valid clear-only presentation pass. Guest buffer
                        // writeback still executes and remains fence tracked.
                        let fallback_clear = [vk::ClearValue {
                            color: vk::ClearColorValue { float32: clear_color },
                        }];
                        let present_begin = vk::RenderPassBeginInfo::default()
                            .render_pass(_swapchain_render_pass)
                            .framebuffer(framebuffer)
                            .render_area(vk::Rect2D {
                                offset: vk::Offset2D { x: 0, y: 0 },
                                extent: swapchain_extent,
                            })
                            .clear_values(&fallback_clear);
                        unsafe {
                            device.cmd_begin_render_pass(
                                command_buffer, &present_begin, vk::SubpassContents::INLINE,
                            );
                        }
                    }
                    if let Some(error) = executor_error.as_ref() {
                        match error {
                            VulkanGraphicsExecutorError::Vulkan(error) => Err(*error),
                            _ => Err(vk::Result::ERROR_VALIDATION_FAILED_EXT),
                        }
                    } else {
                        Ok(())
                    }
                },
            );
            let outcome = match (status, executor_error) {
                (Ok(outcome), None) => Ok(outcome),
                (Err(error), _) => Err(error),
                (Ok(_), Some(VulkanGraphicsExecutorError::Vulkan(error))) => {
                    Err(super::SwapchainPresentError { error, submitted: false })
                }
                (Ok(_), Some(_)) => Err(super::SwapchainPresentError {
                    error: vk::Result::ERROR_VALIDATION_FAILED_EXT,
                    submitted: false,
                }),
            };
            TrackedGuestTexturePresent { outcome, texture_leases }
        }

        /// Executes guest draws with an independently validated TIC image-owner
        /// set for every draw. The returned token borrows all image owners until
        /// the caller observes the in-flight frame fence signal.
        pub fn present_graphics_draws_with_native_texture_groups_tracked<'a>(
            &mut self,
            clear_color: [f32; 4],
            executor: &mut VulkanGraphicsDrawExecutor,
            batch: &StagedGraphicsDrawBatch,
            native_buffers: &[NativeGpuBufferBinding],
            native_textures_per_draw: &'a [Vec<NativeGuestTextureBinding<'a>>],
        ) -> TrackedGuestTexturePresent<'a> {
            let mut executor_error: Option<VulkanGraphicsExecutorError> = None;
            let mut texture_leases: Option<RecordedGuestTextureLeases<'a>> = None;
            let status = self.present_frame_with_recorder_tracked(
                clear_color,
                |cmd, format, render_pass, extent, _image, _framebuffer, _load_pass, _transfer_dst| {
                    match executor.record_draws_with_native_texture_groups(
                        cmd,
                        format,
                        render_pass,
                        extent,
                        batch,
                        native_buffers,
                        native_textures_per_draw,
                    ) {
                        Ok(leases) => {
                            texture_leases = Some(leases);
                            Ok(())
                        }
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
            let outcome = match (status, executor_error) {
                (Ok(outcome), None) => Ok(outcome),
                (Err(error), _) => Err(error),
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
            };
            TrackedGuestTexturePresent { outcome, texture_leases }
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
    fn clipped_overlay_rect(
        overlay: super::VulkanOverlayRect,
        extent: vk::Extent2D,
    ) -> Option<vk::ClearRect> {
        if overlay.width == 0 || overlay.height == 0
            || overlay.x >= extent.width || overlay.y >= extent.height
        {
            return None;
        }
        let right = overlay.x.saturating_add(overlay.width).min(extent.width);
        let bottom = overlay.y.saturating_add(overlay.height).min(extent.height);
        let x = i32::try_from(overlay.x).ok()?;
        let y = i32::try_from(overlay.y).ok()?;
        let width = right.checked_sub(overlay.x)?;
        let height = bottom.checked_sub(overlay.y)?;
        if width == 0 || height == 0 {
            return None;
        }
        Some(vk::ClearRect {
            rect: vk::Rect2D {
                offset: vk::Offset2D { x, y },
                extent: vk::Extent2D { width, height },
            },
            base_array_layer: 0,
            layer_count: 1,
        })
    }
}

#[cfg(target_os = "android")]
pub use android::{
    TrackedGuestTexturePresent, VulkanAndroidBootstrapError, VulkanAndroidDevice,
    VulkanAndroidGpuMemoryManager, VulkanGuestColorTarget, VulkanGuestSurfaceImage,
    VulkanGuestTextureSampler, VulkanGuestTextureResource,
};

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
    fn ten_bit_surface_format_is_preferred_when_supported() {
        let formats = [
            vk::SurfaceFormatKHR {
                format: vk::Format::B8G8R8A8_UNORM,
                color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
            },
            vk::SurfaceFormatKHR {
                format: vk::Format::A2B10G10R10_UNORM_PACK32,
                color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
            },
        ];
        assert_eq!(
            select_surface_format(&formats).map(|format| format.format),
            Some(vk::Format::A2B10G10R10_UNORM_PACK32),
        );
    }

    #[test]
    fn adreno_integrated_gpu_is_preferred_with_generic_fallbacks() {
        assert!(
            physical_device_score(
                vk::PhysicalDeviceType::INTEGRATED_GPU,
                QUALCOMM_VULKAN_VENDOR_ID,
            ) > physical_device_score(vk::PhysicalDeviceType::INTEGRATED_GPU, 0x13B5)
        );
        assert!(
            physical_device_score(vk::PhysicalDeviceType::INTEGRATED_GPU, 0x13B5)
                > physical_device_score(vk::PhysicalDeviceType::DISCRETE_GPU, 0x10DE)
        );
    }

    #[test]
    fn undefined_surface_format_uses_a_concrete_unorm_choice() {
        let formats = [vk::SurfaceFormatKHR {
            format: vk::Format::UNDEFINED,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        }];
        let choice = select_surface_format(&formats).unwrap();
        assert_eq!(choice.format, vk::Format::A2B10G10R10_UNORM_PACK32);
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
    fn identity_pre_transform_is_preferred_for_compositor_rotation() {
        let supported = vk::SurfaceTransformFlagsKHR::IDENTITY
            | vk::SurfaceTransformFlagsKHR::ROTATE_90;
        assert_eq!(
            select_surface_pre_transform(
                supported,
                vk::SurfaceTransformFlagsKHR::ROTATE_90,
            ),
            Some(vk::SurfaceTransformFlagsKHR::IDENTITY),
        );
    }

    #[test]
    fn current_transform_is_used_only_when_identity_is_unavailable() {
        assert_eq!(
            select_surface_pre_transform(
                vk::SurfaceTransformFlagsKHR::ROTATE_90,
                vk::SurfaceTransformFlagsKHR::ROTATE_90,
            ),
            Some(vk::SurfaceTransformFlagsKHR::ROTATE_90),
        );
        assert_eq!(
            select_surface_pre_transform(
                vk::SurfaceTransformFlagsKHR::ROTATE_180,
                vk::SurfaceTransformFlagsKHR::ROTATE_90,
            ),
            None,
        );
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
