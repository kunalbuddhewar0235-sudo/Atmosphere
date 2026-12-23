//! Android Vulkan instance, surface, device and bounded frame path owned by Rust.
//!
//! This module owns the Android surface swapchain, Ash buffer-memory backend,
//! one-frame command/fence/semaphore resources and a FIFO clear-only acquire,
//! record, submit and present loop. Guest Maxwell/NVN command execution and
//! game rendering are still separate, unimplemented integration layers.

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

/// Presentation outcome for a frame whose recording closure ran. A failed
/// presentation still carries its retained resources because the graphics
/// queue may already have accepted the submission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VulkanFramePresentation {
    Presented,
    Suboptimal,
    OutOfDate,
    Failed(vk::Result),
}

/// Resources referenced by the submitted command buffer. The caller must keep
/// them alive until VulkanAndroidDevice::wait_for_last_frame succeeds.
/// Frame-owned guest resources may use this hook to commit their resource
/// pins only after vkQueueSubmit accepts the command buffer. The box is kept
/// by the device until its fence signals, then dropped to retire those leases.
pub trait VulkanFrameResources: Send + 'static {
    fn on_queue_submit_accepted(&mut self) -> Result<(), vk::Result> {
        Ok(())
    }
}

impl VulkanFrameResources for () {}

pub struct VulkanFrameSubmission {
    pub presentation: VulkanFramePresentation,
    /// False only when image acquisition was rejected before queue submit.
    pub queue_submitted: bool,
    /// A queue-accepted frame whose resource bookkeeping failed must not be
    /// reported as guest-completed work.
    pub resource_tracking_error: Option<vk::Result>,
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
    #[link(name = "android")]
    unsafe extern "C" {
        fn ANativeWindow_acquire(window: *mut c_void);
        fn ANativeWindow_release(window: *mut c_void);
    }

    /// Owns one explicit NDK reference to the native window. Keeping the
    /// address as usize also makes the owner Send for the title-session registry.
    struct AndroidNativeWindowLease(usize);

    impl AndroidNativeWindowLease {
        unsafe fn acquire(window: NonNull<c_void>) -> Self {
            unsafe { ANativeWindow_acquire(window.as_ptr()) };
            Self(window.as_ptr() as usize)
        }
    }

    impl Drop for AndroidNativeWindowLease {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe { ANativeWindow_release(self.0 as *mut c_void) };
                self.0 = 0;
            }
        }
    }

    use super::{
        choose_composite_alpha, choose_swapchain_image_count,
        queue_supports_graphics_compute_present, select_surface_extent,
        select_surface_format, SwapchainInfo,
    };
    use crate::ash_vulkan_memory::{
        create_ash_vulkan_tegra_gpu_memory_manager,
        AshVulkanBufferMemoryBackend, AshVulkanMemoryError,
    };
    use crate::tegra_gpu_memory::TegraGpuMemoryManager;
    use ash::{vk, vk::Handle, Device, Entry, Instance};
    use core::ffi::c_void;
    use std::ffi::CStr;
    use std::marker::PhantomData;
    use std::ops::Deref;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex};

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

    /// Single-frame-in-flight synchronization and command resources.
    /// The fence starts signaled so the first frame can enter the same path.
    struct AndroidFrameSync {
        device: Arc<Device>,
        command_pool: vk::CommandPool,
        command_buffer: vk::CommandBuffer,
        image_available: vk::Semaphore,
        in_flight_fence: vk::Fence,
        /// Resources returned by the recorder stay alive until the single
        /// in-flight fence signals. The type must own its Vulkan/guest leases.
        retained_resources: Option<Box<dyn super::VulkanFrameResources>>,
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
                retained_resources: None,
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
        manager: Arc<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>>,
        _device_owner: PhantomData<&'device VulkanAndroidDevice>,
    }

    impl VulkanAndroidGpuMemoryManager<'_> {
        /// Clone the internal manager for a frame-resource lease. The frame
        /// owner is retained by VulkanAndroidDevice and is dropped only after
        /// device idle, so this Arc cannot outlive its VkDevice.
        pub fn shared_manager(
            &self,
        ) -> Arc<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>> {
            Arc::clone(&self.manager)
        }
    }

    impl Deref for VulkanAndroidGpuMemoryManager<'_> {
        type Target = TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>;
        fn deref(&self) -> &Self::Target { self.manager.as_ref() }
    }

    pub struct VulkanAndroidDevice {
        _entry: Entry,
        // Release only after VkSurfaceKHR and VkDevice are destroyed.
        _native_window: AndroidNativeWindowLease,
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
        physical_device_name: String,
        buffer_memory_backend: Option<AshVulkanBufferMemoryBackend>,
        swapchain: Option<AndroidVulkanSwapchain>,
        frame_sync: Option<AndroidFrameSync>,
        guest_graphics_pipeline_cache: Option<Arc<Mutex<crate::maxwell_vulkan_graphics::GuestVulkanGraphicsPipelineCache>>>,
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
            // Acquire before any fallible Vulkan work. On bootstrap failure
            // this local lease releases automatically; on success it moves
            // into VulkanAndroidDevice and outlives the Android surface.
            let native_window_lease = unsafe {
                AndroidNativeWindowLease::acquire(native_window)
            };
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
                _native_window: native_window_lease,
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
                physical_device_name,
                buffer_memory_backend: Some(buffer_memory_backend),
                swapchain: None,
                frame_sync: Some(frame_sync),
                guest_graphics_pipeline_cache: None,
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

        /// Register a previously translated, descriptor-free guest vertex /
        /// fragment SPIR-V pair. Shader translation is deliberately not
        /// fabricated by this Vulkan execution backend.
        pub fn register_guest_graphics_program(
            &mut self,
            compatibility_key: u64,
            vertex: crate::parallel_runtime_contracts::ShaderArtifactContract,
            fragment: crate::parallel_runtime_contracts::ShaderArtifactContract,
        ) -> Result<(), crate::maxwell_vulkan_graphics::GuestVulkanPipelineCacheError> {
            if self.guest_graphics_pipeline_cache.is_none() {
                self.guest_graphics_pipeline_cache = Some(Arc::new(Mutex::new(
                    crate::maxwell_vulkan_graphics::GuestVulkanGraphicsPipelineCache::new(
                        Arc::clone(&self.device),
                    ),
                )));
            }
            let cache = self.guest_graphics_pipeline_cache.as_ref()
                .ok_or(crate::maxwell_vulkan_graphics::GuestVulkanPipelineCacheError::AllocationFailure)?;
            cache.lock()
                .unwrap_or_else(|error| error.into_inner())
                .register_program(compatibility_key, vertex, fragment)
        }

        /// Connect one authenticated title's pending guest Maxwell draw queue
        /// to the active swapchain render pass. The frame lease is committed
        /// only after vkQueueSubmit accepts the command buffer and remains
        /// owned until the real frame fence is waited by the next frame or an
        /// explicit wait_for_last_frame call.
        pub fn present_authenticated_title_frame(
            &mut self,
            clear_color: [f32; 4],
            title: &mut crate::authenticated_title_runtime::AuthenticatedTitleRuntime,
            memory_manager: Arc<TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>>,
            frame_sequence: u64,
        ) -> Result<super::VulkanFrameSubmission, vk::Result> {
            if self.guest_graphics_pipeline_cache.is_none() {
                self.guest_graphics_pipeline_cache = Some(Arc::new(Mutex::new(
                    crate::maxwell_vulkan_graphics::GuestVulkanGraphicsPipelineCache::new(
                        Arc::clone(&self.device),
                    ),
                )));
            }
            let cache = self.guest_graphics_pipeline_cache.as_ref()
                .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?
                .clone();
            let mut submission = {
                // Reborrow the caller's title session into the one-shot
                // recorder closure. The borrow ends when frame recording
                // returns, allowing the post-fence acknowledgement below.
                let title_for_frame = &mut *title;
                self.present_frame_with_recording(
                    clear_color,
                    move |device, command_buffer, render_pass, extent| {
                        let mut cache = cache.lock()
                            .unwrap_or_else(|error| error.into_inner());
                        title_for_frame.record_pending_maxwell_vulkan_draws(
                            device,
                            command_buffer,
                            render_pass,
                            extent,
                            memory_manager,
                            frame_sequence,
                            &mut *cache,
                        ).map_err(|_| vk::Result::ERROR_FEATURE_NOT_PRESENT)
                    },
                )?
            };

            if submission.queue_submitted {
                // This first integrated path deliberately waits one frame
                // synchronously. It establishes a real GPU-completion boundary
                // before the guest is told its draw events have been consumed.
                self.wait_for_last_frame()?;
                if submission.resource_tracking_error.is_none() {
                    if title.commit_pending_maxwell_vulkan_draw_events().is_err() {
                        submission.resource_tracking_error =
                            Some(vk::Result::ERROR_VALIDATION_FAILED_EXT);
                    }
                }
            }
            Ok(submission)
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
                manager: Arc::new(manager),
                _device_owner: PhantomData,
            })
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

        /// Waits for the most recently submitted graphics frame. Any guest
        /// resource leases returned by present_frame_with_recording may be
        /// released only after this wait succeeds.
        pub fn wait_for_last_frame(&mut self) -> Result<(), vk::Result> {
            let frame_sync = self.frame_sync.as_mut()
                .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
            if frame_sync.in_flight_fence == vk::Fence::null() {
                return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
            }
            unsafe {
                self.device.wait_for_fences(&[frame_sync.in_flight_fence], true, u64::MAX)?;
            }
            // The fence proves all commands using these resources have retired.
            drop(frame_sync.retained_resources.take());
            Ok(())
        }

        /// Acquires a FIFO swapchain image, begins its render pass, invokes the
        /// caller's recorder, submits the command buffer and presents it.
        ///
        /// The recorder runs inside the active render pass and receives the
        /// exact device, command buffer, render pass and surface extent. It may
        /// record guest draw commands and return resource leases. Those leases
        /// are returned even when presentation fails after queue submit because
        /// an accepted graphics submission still owns the referenced resources.
        ///
        /// Errors returned by this function occur before queue submission; the
        /// acquired image/semaphore/fence state is recovered before returning.
        pub fn present_frame_with_recording<R, F>(
            &mut self,
            clear_color: [f32; 4],
            record: F,
        ) -> Result<super::VulkanFrameSubmission, vk::Result>
        where
            R: super::VulkanFrameResources,
            F: FnOnce(
                &Device,
                vk::CommandBuffer,
                vk::RenderPass,
                vk::Extent2D,
            ) -> Result<R, vk::Result>,
        {
            if clear_color.iter().any(|component| !component.is_finite()) {
                return Err(vk::Result::ERROR_VALIDATION_FAILED_EXT);
            }
            let frame_sync = self.frame_sync.as_mut()
                .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
            if frame_sync.in_flight_fence == vk::Fence::null() {
                return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
            }
            let swapchain = self.swapchain.as_ref()
                .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;

            unsafe {
                self.device.wait_for_fences(&[frame_sync.in_flight_fence], true, u64::MAX)?;
            }
            // Retire the previous frame's resource leases only after its fence.
            drop(frame_sync.retained_resources.take());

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
                    return Ok(super::VulkanFrameSubmission {
                        presentation: super::VulkanFramePresentation::OutOfDate,
                        queue_submitted: false,
                        resource_tracking_error: None,
                    });
                }
                Err(error) => return Err(error),
            };
            let image_index_usize = image_index as usize;
            let framebuffer = match swapchain.framebuffers.get(image_index_usize).copied() {
                Some(framebuffer) => framebuffer,
                None => {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(recovery.err().unwrap_or(vk::Result::ERROR_VALIDATION_FAILED_EXT));
                }
            };
            let render_finished = match swapchain.render_finished_semaphores
                .get(image_index_usize).copied()
            {
                Some(semaphore) => semaphore,
                None => {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(recovery.err().unwrap_or(vk::Result::ERROR_VALIDATION_FAILED_EXT));
                }
            };

            if let Err(error) = unsafe {
                self.device.reset_command_pool(
                    frame_sync.command_pool,
                    vk::CommandPoolResetFlags::empty(),
                )
            } {
                let recovery = frame_sync.recover_after_acquire_failure();
                return Err(recovery.err().unwrap_or(error));
            }
            if let Err(error) = unsafe {
                self.device.begin_command_buffer(
                    frame_sync.command_buffer,
                    &vk::CommandBufferBeginInfo::default(),
                )
            } {
                let recovery = frame_sync.recover_after_acquire_failure();
                return Err(recovery.err().unwrap_or(error));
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

                let mut retained_resources = match record(
                    &self.device,
                    frame_sync.command_buffer,
                    swapchain.render_pass,
                    swapchain.info.extent,
                ) {
                    Ok(resources) => resources,
                    Err(record_error) => {
                        self.device.cmd_end_render_pass(frame_sync.command_buffer);
                        let recovery = frame_sync.recover_after_acquire_failure();
                        return Err(recovery.err().unwrap_or(record_error));
                    }
                };

                self.device.cmd_end_render_pass(frame_sync.command_buffer);
                if let Err(error) = self.device.end_command_buffer(frame_sync.command_buffer) {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(recovery.err().unwrap_or(error));
                }
                if let Err(error) = self.device.reset_fences(&[frame_sync.in_flight_fence]) {
                    let recovery = frame_sync.recover_after_acquire_failure();
                    return Err(recovery.err().unwrap_or(error));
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
                    return Err(recovery.err().unwrap_or(submit_error));
                }

                // Queue acceptance commits memory-manager pins only after
                // Vulkan accepted the submission. A bookkeeping failure is
                // surfaced separately, but the resource object is still retained
                // until the real fence signals.
                let resource_tracking_error =
                    retained_resources.on_queue_submit_accepted().err();
                frame_sync.retained_resources = Some(Box::new(retained_resources));

                let swapchains = [swapchain.handle];
                let image_indices = [image_index];
                let present_waits = [render_finished];
                let present_info = vk::PresentInfoKHR::default()
                    .wait_semaphores(&present_waits)
                    .swapchains(&swapchains)
                    .image_indices(&image_indices);
                let presentation = match swapchain.loader.queue_present(
                    self.present_queue,
                    &present_info,
                ) {
                    Ok(present_suboptimal) if acquire_suboptimal || present_suboptimal => {
                        super::VulkanFramePresentation::Suboptimal
                    }
                    Ok(_) => super::VulkanFramePresentation::Presented,
                    Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                        super::VulkanFramePresentation::OutOfDate
                    }
                    Err(error) => super::VulkanFramePresentation::Failed(error),
                };
                Ok(super::VulkanFrameSubmission {
                    presentation,
                    queue_submitted: true,
                    resource_tracking_error,
                })
            }
        }

        /// Clear-only smoke path; guest renderers should use the recording hook.
        pub fn present_clear_frame(
            &mut self,
            clear_color: [f32; 4],
        ) -> Result<super::SwapchainPresentStatus, vk::Result> {
            let result = self.present_frame_with_recording(
                clear_color,
                |_device, _command_buffer, _render_pass, _extent| Ok(()),
            )?;
            match result.presentation {
                super::VulkanFramePresentation::Presented => {
                    Ok(super::SwapchainPresentStatus::Presented)
                }
                super::VulkanFramePresentation::Suboptimal => {
                    Ok(super::SwapchainPresentStatus::Suboptimal)
                }
                super::VulkanFramePresentation::OutOfDate => {
                    Ok(super::SwapchainPresentStatus::OutOfDate)
                }
                super::VulkanFramePresentation::Failed(error) => Err(error),
            }
        }

    }

    impl Drop for VulkanAndroidDevice {
        fn drop(&mut self) {
            let device_idle = unsafe { self.device.device_wait_idle().is_ok() };
            if device_idle {
                // Fence-retained guest buffers and pipelines are released only
                // after device idle, while VkDevice and its allocator backend
                // are still alive.
                drop(self.frame_sync.take());
                if let Some(cache) = self.guest_graphics_pipeline_cache.take() {
                    cache.lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clear();
                }
                drop(self.swapchain.take());
                drop(self.buffer_memory_backend.take());
            } else {
                // On device loss, it is safer to leak short-lived wrappers and
                // let vkDestroyDevice reclaim native children than call destroy
                // methods on objects whose execution state is not proven idle.
                core::mem::forget(self.frame_sync.take());
                core::mem::forget(self.guest_graphics_pipeline_cache.take());
                core::mem::forget(self.swapchain.take());
                core::mem::forget(self.buffer_memory_backend.take());
            }
            unsafe {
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
