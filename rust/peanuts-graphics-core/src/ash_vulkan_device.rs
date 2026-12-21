//! Android Vulkan instance, surface and device bootstrap owned by Rust.
//!
//! This module creates the Vulkan objects needed by the Android renderer and
//! instantiates the Ash buffer-memory backend and owns the Android surface
//! swapchain. Command recording, submission and presentation remain separate stages.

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

/// Result of submitting one diagnostic clear frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VulkanFrameStatus {
    Presented,
    RecreateSwapchain,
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
        select_surface_format, SwapchainInfo, VulkanFrameStatus,
    };
    use crate::ash_vulkan_memory::{
        AshVulkanBufferMemoryBackend, AshVulkanMemoryError,
    };
    use ash::{vk, vk::Handle, Device, Entry, Instance};
    use core::ffi::c_void;
    use std::ffi::CStr;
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
        NoSwapchain,
        InvalidSwapchainImageIndex,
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

            let properties =
                unsafe { instance.get_physical_device_properties(physical_device) };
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

    const MAX_FRAMES_IN_FLIGHT: usize = 2;

    struct VulkanFrameSlot {
        command_buffer: vk::CommandBuffer,
        image_available: vk::Semaphore,
        in_flight: vk::Fence,
    }

    /// Two CPU/GPU frame slots. Render-finished semaphores are intentionally
    /// owned per swapchain image, not per frame slot: reacquiring that image
    /// is the proof that the presentation engine has consumed its semaphore.
    struct VulkanFrameSync {
        device: Arc<Device>,
        command_pool: vk::CommandPool,
        slots: Vec<VulkanFrameSlot>,
        current_slot: usize,
    }

    impl VulkanFrameSync {
        fn new(device: Arc<Device>, graphics_queue_family: u32) -> Result<Self, vk::Result> {
            let mut sync = Self {
                device,
                command_pool: vk::CommandPool::null(),
                slots: Vec::with_capacity(MAX_FRAMES_IN_FLIGHT),
                current_slot: 0,
            };

            let pool_info = vk::CommandPoolCreateInfo::default()
                .queue_family_index(graphics_queue_family)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
            sync.command_pool = unsafe {
                sync.device.create_command_pool(&pool_info, None)?
            };

            let allocation_info = vk::CommandBufferAllocateInfo::default()
                .command_pool(sync.command_pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(MAX_FRAMES_IN_FLIGHT as u32);
            let command_buffers = unsafe {
                sync.device.allocate_command_buffers(&allocation_info)?
            };

            for command_buffer in command_buffers {
                sync.slots.push(VulkanFrameSlot {
                    command_buffer,
                    image_available: vk::Semaphore::null(),
                    in_flight: vk::Fence::null(),
                });
                let slot = sync.slots.last_mut().expect("slot was pushed");
                let semaphore_info = vk::SemaphoreCreateInfo::default();
                slot.image_available = unsafe {
                    sync.device.create_semaphore(&semaphore_info, None)?
                };
                let fence_info = vk::FenceCreateInfo::default()
                    .flags(vk::FenceCreateFlags::SIGNALED);
                slot.in_flight = unsafe {
                    sync.device.create_fence(&fence_info, None)?
                };
            }

            Ok(sync)
        }
    }

    impl Drop for VulkanFrameSync {
        fn drop(&mut self) {
            unsafe {
                for slot in self.slots.drain(..) {
                    if !slot.image_available.is_null() {
                        self.device.destroy_semaphore(slot.image_available, None);
                    }
                    if !slot.in_flight.is_null() {
                        self.device.destroy_fence(slot.in_flight, None);
                    }
                }
                if !self.command_pool.is_null() {
                    self.device.destroy_command_pool(self.command_pool, None);
                }
            }
        }
    }

    struct AndroidVulkanSwapchain {
        device: Arc<Device>,
        loader: ash::khr::swapchain::Device,
        handle: vk::SwapchainKHR,
        images: Vec<vk::Image>,
        image_views: Vec<vk::ImageView>,
        render_pass: vk::RenderPass,
        framebuffers: Vec<vk::Framebuffer>,
        render_finished: Vec<vk::Semaphore>,
        images_in_flight: Vec<vk::Fence>,
        info: SwapchainInfo,
    }

    impl Drop for AndroidVulkanSwapchain {
        fn drop(&mut self) {
            unsafe {
                for framebuffer in self.framebuffers.drain(..) {
                    self.device.destroy_framebuffer(framebuffer, None);
                }
                if !self.render_pass.is_null() {
                    self.device.destroy_render_pass(self.render_pass, None);
                }
                for semaphore in self.render_finished.drain(..) {
                    self.device.destroy_semaphore(semaphore, None);
                }
                for view in self.image_views.drain(..) {
                    self.device.destroy_image_view(view, None);
                }
                self.loader.destroy_swapchain(self.handle, None);
            }
        }
    }

    fn create_clear_render_pass(
        device: &Device,
        format: vk::Format,
    ) -> Result<vk::RenderPass, vk::Result> {
        let attachments = [vk::AttachmentDescription::default()
            .format(format)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
            .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .final_layout(vk::ImageLayout::PRESENT_SRC_KHR)];
        let color_attachment = [vk::AttachmentReference::default()
            .attachment(0)
            .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
        let subpasses = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_attachment)];
        let dependencies = [vk::SubpassDependency::default()
            .src_subpass(vk::SUBPASS_EXTERNAL)
            .dst_subpass(0)
            .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
            .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)];
        let create_info = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(&subpasses)
            .dependencies(&dependencies);
        unsafe { device.create_render_pass(&create_info, None) }
    }

    /// Owns one Android Vulkan surface and a graphics/compute-capable device.
    ///
    /// The caller must release this object before the Activity relinquishes the
    /// associated NativeWindow. Drop waits for device idle and destroys the
    /// surface before destroying the device and instance.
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
        physical_device_name: String,
        buffer_memory_backend: Option<AshVulkanBufferMemoryBackend>,
        frame_sync: Option<VulkanFrameSync>,
        swapchain: Option<AndroidVulkanSwapchain>,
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
            let device_info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queue_infos)
                .enabled_extension_names(&device_extensions);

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
            let buffer_memory_backend = AshVulkanBufferMemoryBackend::default_config(
                Arc::clone(&device),
                memory_properties,
                atom_size,
            )
            .map_err(VulkanAndroidBootstrapError::MemoryBackend)?;
            let frame_sync = VulkanFrameSync::new(
                Arc::clone(&device),
                choice.graphics_family,
            )?;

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
                physical_device_name,
                buffer_memory_backend: Some(buffer_memory_backend),
                frame_sync: Some(frame_sync),
                swapchain: None,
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
            let create_info = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count(image_count)
                .image_format(surface_format.format)
                .image_color_space(surface_format.color_space)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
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
            let mut replacement = AndroidVulkanSwapchain {
                device: Arc::clone(&self.device),
                loader,
                handle,
                images: Vec::new(),
                image_views: Vec::new(),
                render_pass: vk::RenderPass::null(),
                framebuffers: Vec::new(),
                render_finished: Vec::new(),
                images_in_flight: Vec::new(),
                info: SwapchainInfo {
                    format: surface_format.format,
                    color_space: surface_format.color_space,
                    extent,
                    image_count: 0,
                    present_mode: vk::PresentModeKHR::FIFO,
                },
            };

            replacement.images = unsafe {
                replacement.loader.get_swapchain_images(handle)?
            };
            let actual_image_count = u32::try_from(replacement.images.len())
                .map_err(|_| VulkanAndroidBootstrapError::InvalidWindowExtent)?;
            replacement.info.image_count = actual_image_count;

            for image in replacement.images.iter().copied() {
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
                let view = unsafe { self.device.create_image_view(&view_info, None)? };
                replacement.image_views.push(view);
            }

            replacement.render_pass =
                create_clear_render_pass(&self.device, surface_format.format)?;
            for view in replacement.image_views.iter().copied() {
                let attachments = [view];
                let framebuffer_info = vk::FramebufferCreateInfo::default()
                    .render_pass(replacement.render_pass)
                    .attachments(&attachments)
                    .width(extent.width)
                    .height(extent.height)
                    .layers(1);
                let framebuffer = unsafe {
                    self.device.create_framebuffer(&framebuffer_info, None)?
                };
                replacement.framebuffers.push(framebuffer);
            }

            for _ in 0..replacement.images.len() {
                replacement.render_finished.push(unsafe {
                    self.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?
                });
            }
            replacement.images_in_flight =
                vec![vk::Fence::null(); replacement.images.len()];

            let info = replacement.info;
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

        /// Acquires one swapchain image, records a clear-only render pass,
        /// submits it with a per-frame fence and presents it with FIFO pacing.
        ///
        /// This is a diagnostic display path only. It records no game geometry
        /// or shaders; the eventual guest renderer will share these frame
        /// lifetime and synchronization primitives.
        pub fn render_clear_frame(
            &mut self,
            clear_color: [f32; 4],
        ) -> Result<VulkanFrameStatus, VulkanAndroidBootstrapError> {
            let swapchain = self.swapchain.as_mut()
                .ok_or(VulkanAndroidBootstrapError::NoSwapchain)?;
            let frame_sync = self.frame_sync.as_mut()
                .ok_or(VulkanAndroidBootstrapError::NoSwapchain)?;
            let slot_index = frame_sync.current_slot;
            let frame = &frame_sync.slots[slot_index];
            let frame_fence = frame.in_flight;

            unsafe {
                self.device.wait_for_fences(&[frame_fence], true, u64::MAX)?;
            }
            // This frame slot's prior submission is complete. Clear stale
            // image-to-fence associations before the fence is reset/reused.
            for tracked_fence in swapchain.images_in_flight.iter_mut() {
                if *tracked_fence == frame_fence {
                    *tracked_fence = vk::Fence::null();
                }
            }

            let (image_index, acquire_suboptimal) =
                match unsafe {
                    swapchain.loader.acquire_next_image(
                        swapchain.handle,
                        u64::MAX,
                        frame.image_available,
                        vk::Fence::null(),
                    )
                } {
                    Ok(value) => value,
                    Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                        return Ok(VulkanFrameStatus::RecreateSwapchain);
                    }
                    Err(error) => return Err(VulkanAndroidBootstrapError::Vulkan(error)),
                };
            let image_index_usize = image_index as usize;
            if image_index_usize >= swapchain.framebuffers.len()
                || image_index_usize >= swapchain.render_finished.len()
                || image_index_usize >= swapchain.images_in_flight.len()
            {
                return Err(VulkanAndroidBootstrapError::InvalidSwapchainImageIndex);
            }

            let previous_fence = swapchain.images_in_flight[image_index_usize];
            if !previous_fence.is_null() && previous_fence != frame_fence {
                unsafe {
                    self.device.wait_for_fences(&[previous_fence], true, u64::MAX)?;
                }
            }
            swapchain.images_in_flight[image_index_usize] = vk::Fence::null();

            let command_buffer = frame.command_buffer;
            unsafe {
                self.device.reset_command_buffer(
                    command_buffer,
                    vk::CommandBufferResetFlags::empty(),
                )?;
                let begin_info = vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
                self.device.begin_command_buffer(command_buffer, &begin_info)?;

                let clear_values = [vk::ClearValue {
                    color: vk::ClearColorValue { float32: clear_color },
                }];
                let render_area = vk::Rect2D::default().extent(swapchain.info.extent);
                let render_pass_info = vk::RenderPassBeginInfo::default()
                    .render_pass(swapchain.render_pass)
                    .framebuffer(swapchain.framebuffers[image_index_usize])
                    .render_area(render_area)
                    .clear_values(&clear_values);
                self.device.cmd_begin_render_pass(
                    command_buffer,
                    &render_pass_info,
                    vk::SubpassContents::INLINE,
                );
                self.device.cmd_end_render_pass(command_buffer);
                self.device.end_command_buffer(command_buffer)?;
            }

            let wait_semaphores = [frame.image_available];
            let wait_stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
            let command_buffers = [command_buffer];
            let signal_semaphores = [swapchain.render_finished[image_index_usize]];
            let submit_info = [vk::SubmitInfo::default()
                .wait_semaphores(&wait_semaphores)
                .wait_dst_stage_mask(&wait_stages)
                .command_buffers(&command_buffers)
                .signal_semaphores(&signal_semaphores)];

            unsafe {
                self.device.reset_fences(&[frame_fence])?;
                self.device.queue_submit(self.graphics_queue, &submit_info, frame_fence)?;
            }
            swapchain.images_in_flight[image_index_usize] = frame_fence;
            frame_sync.current_slot =
                (slot_index + 1) % frame_sync.slots.len();

            let swapchains = [swapchain.handle];
            let image_indices = [image_index];
            let present_wait = [swapchain.render_finished[image_index_usize]];
            let present_info = vk::PresentInfoKHR::default()
                .wait_semaphores(&present_wait)
                .swapchains(&swapchains)
                .image_indices(&image_indices);
            let present_suboptimal = match unsafe {
                swapchain.loader.queue_present(self.present_queue, &present_info)
            } {
                Ok(suboptimal) => suboptimal,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) | Err(vk::Result::SUBOPTIMAL_KHR) => {
                    return Ok(VulkanFrameStatus::RecreateSwapchain);
                }
                Err(error) => return Err(VulkanAndroidBootstrapError::Vulkan(error)),
            };

            if acquire_suboptimal || present_suboptimal {
                Ok(VulkanFrameStatus::RecreateSwapchain)
            } else {
                Ok(VulkanFrameStatus::Presented)
            }
        }

    }

    impl Drop for VulkanAndroidDevice {
        fn drop(&mut self) {
            unsafe {
                let _ = self.device.device_wait_idle();
                // Swapchain framebuffers, render pass, semaphores and views
                // must retire before the per-frame command pool and device.
                drop(self.swapchain.take());
                drop(self.frame_sync.take());
                // Release the backend (and its device Arc) before destroying
                // the VkDevice. Renderer-owned allocations must already have
                // been retired by their TegraGpuMemoryManager.
                drop(self.buffer_memory_backend.take());
                self.surface_loader.destroy_surface(self.surface, None);
                self.device.destroy_device(None);
                self.instance.destroy_instance(None);
            }
        }
    }
}

#[cfg(target_os = "android")]
pub use android::{VulkanAndroidBootstrapError, VulkanAndroidDevice};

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
