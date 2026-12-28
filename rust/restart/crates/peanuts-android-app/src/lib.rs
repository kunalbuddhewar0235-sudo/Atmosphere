//! Rust NativeActivity entry point and minimal 16:9 launcher surface.

pub const ANDROID_APP_ABI_VERSION: u32 = 1;
pub const GUEST_PAGE_SIZE: usize = peanuts_memory::PAGE_SIZE;
pub const NCA_METADATA_AREA_BYTES: usize = peanuts_package::NCA_ENCRYPTED_HEADER_BYTES;
pub const GUEST_MEMORY_BUDGET_BYTES: u64 = peanuts_runtime::MAX_GUEST_MEMORY_BUDGET_BYTES;
pub const A64_STATE_BYTES: usize = core::mem::size_of::<peanuts_cpu::A64State>();

pub const fn android_app_abi_version() -> u32 {
    ANDROID_APP_ABI_VERSION
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LauncherPanel {
    #[default]
    Overview,
    Package,
    System,
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Viewport16x9 {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

#[cfg(any(target_os = "android", test))]
fn viewport_16_9(width: usize, height: usize) -> Viewport16x9 {
    if width == 0 || height == 0 {
        return Viewport16x9 { left: 0, top: 0, width: 0, height: 0 };
    }
    if (width as u64) * 9 > (height as u64) * 16 {
        let content_width = height.saturating_mul(16) / 9;
        Viewport16x9 {
            left: width.saturating_sub(content_width) / 2,
            top: 0,
            width: content_width,
            height,
        }
    } else {
        let content_height = width.saturating_mul(9) / 16;
        Viewport16x9 {
            left: 0,
            top: height.saturating_sub(content_height) / 2,
            width,
            height: content_height,
        }
    }
}

#[cfg(any(target_os = "android", test))]
fn launcher_panel_at(x: f32, y: f32, width: usize, height: usize) -> Option<LauncherPanel> {
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
        return None;
    }
    let viewport = viewport_16_9(width, height);
    if viewport.width == 0 || viewport.height == 0 {
        return None;
    }
    let scale = (viewport.width as f32 / 1600.0)
        .min(viewport.height as f32 / 900.0);
    if scale <= 0.0 {
        return None;
    }
    let local_x = (x - viewport.left as f32) / scale;
    let local_y = (y - viewport.top as f32) / scale;
    if local_y < 155.0 && (80.0..940.0).contains(&local_x) {
        return Some(LauncherPanel::Overview);
    }
    if !(190.0..=660.0).contains(&local_y) {
        return None;
    }
    if (80.0..940.0).contains(&local_x) {
        Some(LauncherPanel::Package)
    } else if (968.0..1520.0).contains(&local_x) {
        Some(LauncherPanel::System)
    } else {
        None
    }
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

#[cfg(any(target_os = "android", test))]
struct Canvas<'a> {
    pixels: &'a mut [u8],
    width: usize,
    height: usize,
    stride: usize,
}

#[cfg(any(target_os = "android", test))]
impl<'a> Canvas<'a> {
    fn new(pixels: &'a mut [u8], width: usize, height: usize, stride: usize) -> Option<Self> {
        if width == 0 || height == 0 || stride < width {
            return None;
        }
        let required = stride.checked_mul(height)?.checked_mul(4)?;
        if required > pixels.len() {
            return None;
        }
        Some(Self { pixels, width, height, stride })
    }

    fn fill(&mut self, rect: Rect, color: [u8; 4]) {
        let right = rect.x.saturating_add(rect.width).min(self.width);
        let bottom = rect.y.saturating_add(rect.height).min(self.height);
        let left = rect.x.min(self.width);
        let top = rect.y.min(self.height);
        for y in top..bottom {
            for x in left..right {
                let Some(offset) = y
                    .checked_mul(self.stride)
                    .and_then(|row| row.checked_add(x))
                    .and_then(|pixel| pixel.checked_mul(4))
                else {
                    return;
                };
                let Some(destination) = self.pixels.get_mut(offset..offset + 4) else {
                    return;
                };
                destination.copy_from_slice(&color);
            }
        }
    }

    fn glyph(character: u8) -> [u8; 5] {
        match character {
            b'A' => [2, 5, 7, 5, 5],
            b'B' => [6, 5, 6, 5, 6],
            b'C' => [3, 4, 4, 4, 3],
            b'D' => [6, 5, 5, 5, 6],
            b'E' => [7, 4, 6, 4, 7],
            b'F' => [7, 4, 6, 4, 4],
            b'G' => [3, 4, 5, 5, 3],
            b'H' => [5, 5, 7, 5, 5],
            b'I' => [7, 2, 2, 2, 7],
            b'J' => [1, 1, 1, 5, 2],
            b'K' => [5, 5, 6, 5, 5],
            b'L' => [4, 4, 4, 4, 7],
            b'M' => [5, 7, 7, 5, 5],
            b'N' => [5, 7, 7, 7, 5],
            b'O' => [2, 5, 5, 5, 2],
            b'P' => [6, 5, 6, 4, 4],
            b'Q' => [2, 5, 5, 7, 3],
            b'R' => [6, 5, 6, 5, 5],
            b'S' => [3, 4, 2, 1, 6],
            b'T' => [7, 2, 2, 2, 2],
            b'U' => [5, 5, 5, 5, 7],
            b'V' => [5, 5, 5, 5, 2],
            b'W' => [5, 5, 7, 7, 5],
            b'X' => [5, 5, 2, 5, 5],
            b'Y' => [5, 5, 2, 2, 2],
            b'Z' => [7, 1, 2, 4, 7],
            b'0' => [7, 5, 5, 5, 7],
            b'1' => [2, 6, 2, 2, 7],
            b'2' => [6, 1, 2, 4, 7],
            b'3' => [6, 1, 2, 1, 6],
            b'4' => [5, 5, 7, 1, 1],
            b'5' => [7, 4, 6, 1, 6],
            b'6' => [3, 4, 6, 5, 2],
            b'7' => [7, 1, 2, 2, 2],
            b'8' => [2, 5, 2, 5, 2],
            b'9' => [2, 5, 3, 1, 6],
            b':' => [0, 2, 0, 2, 0],
            b'/' => [1, 1, 2, 4, 4],
            b'-' => [0, 0, 7, 0, 0],
            b'.' => [0, 0, 0, 2, 2],
            _ => [0; 5],
        }
    }

    fn draw_text(
        &mut self,
        viewport: Viewport16x9,
        text: &str,
        x: usize,
        y: usize,
        scale: usize,
        color: [u8; 4],
    ) {
        if scale == 0 {
            return;
        }
        let origin_x = viewport.left.saturating_add(x);
        let origin_y = viewport.top.saturating_add(y);
        for (index, character) in text.bytes().enumerate() {
            let glyph = Self::glyph(character);
            let advance = index.saturating_mul(4).saturating_mul(scale);
            for (row, bits) in glyph.iter().enumerate() {
                for column in 0..3 {
                    if bits & (1 << (2 - column)) != 0 {
                        self.fill(
                            Rect {
                                x: origin_x.saturating_add(advance).saturating_add(column * scale),
                                y: origin_y.saturating_add(row * scale),
                                width: scale,
                                height: scale,
                            },
                            color,
                        );
                    }
                }
            }
        }
    }
}

#[cfg(any(target_os = "android", test))]
fn draw_launcher_rgba8888(pixels: &mut [u8], width: usize, height: usize, stride: usize, panel: LauncherPanel, vulkan_ready: bool) {
    let Some(mut canvas) = Canvas::new(pixels, width, height, stride) else {
        return;
    };
    canvas.fill(Rect { x: 0, y: 0, width, height }, [5, 8, 16, 255]);
    let viewport = viewport_16_9(width, height);
    if viewport.width == 0 || viewport.height == 0 {
        return;
    }
    let scale = (viewport.width / 1600).min(viewport.height / 900).max(1);
    canvas.fill(
        Rect { x: viewport.left, y: viewport.top, width: viewport.width, height: viewport.height },
        [12, 19, 32, 255],
    );
    canvas.fill(
        Rect { x: viewport.left, y: viewport.top, width: viewport.width, height: 8 * scale },
        [58, 220, 174, 255],
    );

    canvas.draw_text(viewport, "PEANUTS ATMOSPHERE", 80 * scale, 65 * scale, 4 * scale, [235, 245, 255, 255]);
    canvas.draw_text(viewport, "RUST REWRITE ARM64", 84 * scale, 105 * scale, 2 * scale, [139, 165, 194, 255]);

    let left = viewport.left + 80 * scale;
    let top = viewport.top + 190 * scale;
    let left_width = 860 * scale;
    let right_x = left + left_width + 28 * scale;
    let right_width = viewport.width.saturating_sub(80 * scale + 80 * scale + left_width + 28 * scale);
    canvas.fill(Rect { x: left, y: top, width: left_width, height: 470 * scale }, [22, 32, 51, 255]);
    canvas.fill(Rect { x: right_x, y: top, width: right_width, height: 470 * scale }, [22, 32, 51, 255]);
    canvas.fill(Rect { x: left, y: top, width: 7 * scale, height: 470 * scale }, [58, 220, 174, 255]);

    canvas.draw_text(viewport, "NATIVE ACTIVITY READY", 116 * scale, 225 * scale, 4 * scale, [104, 235, 188, 255]);
    canvas.draw_text(viewport, "GUEST MEMORY 4 GB", 116 * scale, 295 * scale, 3 * scale, [235, 245, 255, 255]);
    canvas.draw_text(viewport, "PACKAGE AUTH RSA ECDSA HMAC", 116 * scale, 360 * scale, 3 * scale, [188, 207, 229, 255]);
    canvas.draw_text(viewport, "PFS0 HFS0 NCA CNMT PARSERS", 116 * scale, 415 * scale, 3 * scale, [188, 207, 229, 255]);
    canvas.draw_text(viewport, "RENDERER NOT INITIALIZED", 116 * scale, 520 * scale, 3 * scale, [255, 195, 111, 255]);
    canvas.draw_text(viewport, "GAME LAUNCH NOT CONNECTED", 116 * scale, 580 * scale, 3 * scale, [255, 195, 111, 255]);
    canvas.draw_text(viewport, "SYSTEM STATUS", 980 * scale, 225 * scale, 4 * scale, [235, 245, 255, 255]);
    canvas.draw_text(viewport, "RUST CORE PRESENT", 980 * scale, 295 * scale, 3 * scale, [104, 235, 188, 255]);
    let vulkan_status = if vulkan_ready { "VULKAN SURFACE READY" } else { "VULKAN PENDING" };
    let vulkan_color = if vulkan_ready { [104, 235, 188, 255] } else { [255, 195, 111, 255] };
    canvas.draw_text(viewport, vulkan_status, 980 * scale, 360 * scale, 3 * scale, vulkan_color);
    canvas.draw_text(viewport, "SWAPCHAIN NOT CREATED", 980 * scale, 470 * scale, 2 * scale, [255, 195, 111, 255]);
    canvas.draw_text(viewport, "HORIZON IPC PENDING", 980 * scale, 415 * scale, 3 * scale, [255, 195, 111, 255]);
    canvas.draw_text(viewport, "16 9 LAUNCHER PREVIEW", 80 * scale, 825 * scale, 2 * scale, [139, 165, 194, 255]);
    let selected_label = match panel {
        LauncherPanel::Overview => "OVERVIEW",
        LauncherPanel::Package => "PACKAGE",
        LauncherPanel::System => "SYSTEM",
    };
    canvas.draw_text(viewport, selected_label, 650 * scale, 825 * scale, 2 * scale, [104, 235, 188, 255]);
}

#[cfg(target_os = "android")]
struct VulkanSurfaceContext {
    _entry: ash::Entry,
    instance: ash::Instance,
    surface_loader: ash::khr::surface::Instance,
    surface: Option<ash::vk::SurfaceKHR>,
    physical_device: Option<ash::vk::PhysicalDevice>,
    queue_family_index: Option<u32>,
    surface_format: Option<ash::vk::SurfaceFormatKHR>,
    present_mode: Option<ash::vk::PresentModeKHR>,
    device_name: Option<String>,
    device: Option<ash::Device>,
    queue: Option<ash::vk::Queue>,
    swapchain_loader: Option<ash::khr::swapchain::Device>,
    swapchain: Option<ash::vk::SwapchainKHR>,
    swapchain_images: Vec<ash::vk::Image>,
    image_initialized: Vec<bool>,
    extent: ash::vk::Extent2D,
    command_pool: Option<ash::vk::CommandPool>,
    command_buffer: Option<ash::vk::CommandBuffer>,
    image_available: Option<ash::vk::Semaphore>,
    render_finished: Vec<ash::vk::Semaphore>,
    in_flight_fence: Option<ash::vk::Fence>,
    staging_buffer: Option<ash::vk::Buffer>,
    staging_memory: Option<ash::vk::DeviceMemory>,
    staging_size: u64,
    frame_pixels: Vec<u8>,
    bgra_surface: bool,
}

#[cfg(target_os = "android")]
impl VulkanSurfaceContext {
    fn create(window: &ndk::native_window::NativeWindow) -> Result<Self, String> {
        use ash::vk;
        use std::ffi::{CStr, CString};

        let entry = unsafe { ash::Entry::load() }
            .map_err(|error| format!("Vulkan loader unavailable: {error:?}"))?;
        let instance_extensions = unsafe { entry.enumerate_instance_extension_properties(None) }
            .map_err(|error| format!("Vulkan extension enumeration failed: {error:?}"))?;

        let has_instance_extension = |required: &CStr| {
            instance_extensions.iter().any(|property| unsafe {
                CStr::from_ptr(property.extension_name.as_ptr()) == required
            })
        };
        if !has_instance_extension(ash::khr::surface::NAME)
            || !has_instance_extension(ash::khr::android_surface::NAME)
        {
            return Err("VK_KHR_surface or VK_KHR_android_surface is unavailable".to_owned());
        }

        let application_name = CString::new("Peanuts Atmosphere")
            .map_err(|error| error.to_string())?;
        let engine_name = CString::new("Peanuts Rust Runtime")
            .map_err(|error| error.to_string())?;
        let application_info = vk::ApplicationInfo::default()
            .application_name(&application_name)
            .application_version(1)
            .engine_name(&engine_name)
            .engine_version(1)
            .api_version(vk::API_VERSION_1_1);
        let enabled_extensions = [
            ash::khr::surface::NAME.as_ptr(),
            ash::khr::android_surface::NAME.as_ptr(),
        ];
        let instance_info = vk::InstanceCreateInfo::default()
            .application_info(&application_info)
            .enabled_extension_names(&enabled_extensions);

        let instance = unsafe { entry.create_instance(&instance_info, None) }
            .map_err(|error| format!("Vulkan instance creation failed: {error:?}"))?;
        let surface_loader = ash::khr::surface::Instance::new(&entry, &instance);
        let android_surface_loader = ash::khr::android_surface::Instance::new(&entry, &instance);
        let mut context = Self {
            _entry: entry,
            instance,
            surface_loader,
            surface: None,
            physical_device: None,
            queue_family_index: None,
            surface_format: None,
            present_mode: None,
            device_name: None,
            device: None,
            queue: None,
            swapchain_loader: None,
            swapchain: None,
            swapchain_images: Vec::new(),
            image_initialized: Vec::new(),
            extent: vk::Extent2D::default(),
            command_pool: None,
            command_buffer: None,
            image_available: None,
            render_finished: Vec::new(),
            in_flight_fence: None,
            staging_buffer: None,
            staging_memory: None,
            staging_size: 0,
            frame_pixels: Vec::new(),
            bgra_surface: false,
        };

        let surface_info = vk::AndroidSurfaceCreateInfoKHR::default()
            .window(window.ptr().as_ptr().cast::<vk::ANativeWindow>());
        let surface = unsafe {
            android_surface_loader.create_android_surface(&surface_info, None)
        }
        .map_err(|error| format!("Android Vulkan surface creation failed: {error:?}"))?;
        context.surface = Some(surface);

        let physical_devices = unsafe { context.instance.enumerate_physical_devices() }
            .map_err(|error| format!("Vulkan physical-device enumeration failed: {error:?}"))?;

        for physical_device in physical_devices {
            let properties = unsafe {
                context.instance.get_physical_device_properties(physical_device)
            };
            if properties.api_version < vk::API_VERSION_1_1 {
                continue;
            }

            let queue_families = unsafe {
                context.instance.get_physical_device_queue_family_properties(physical_device)
            };
            let mut compatible_queue = None;
            for (index, queue_family) in queue_families.iter().enumerate() {
                if queue_family.queue_count == 0
                    || !queue_family.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                {
                    continue;
                }
                let queue_index = u32::try_from(index)
                    .map_err(|_| "Vulkan queue-family index overflow".to_owned())?;
                let present_supported = unsafe {
                    context.surface_loader.get_physical_device_surface_support(
                        physical_device,
                        queue_index,
                        surface,
                    )
                }
                .map_err(|error| format!("Vulkan surface support query failed: {error:?}"))?;
                if present_supported {
                    compatible_queue = Some(queue_index);
                    break;
                }
            }
            let Some(queue_family_index) = compatible_queue else {
                continue;
            };

            let device_extensions = unsafe {
                context.instance.enumerate_device_extension_properties(physical_device)
            }
            .map_err(|error| format!("Vulkan device-extension enumeration failed: {error:?}"))?;
            let has_swapchain = device_extensions.iter().any(|property| unsafe {
                CStr::from_ptr(property.extension_name.as_ptr()) == ash::khr::swapchain::NAME
            });
            if !has_swapchain {
                continue;
            }

            let surface_formats = unsafe {
                context.surface_loader.get_physical_device_surface_formats(physical_device, surface)
            }
            .map_err(|error| format!("Vulkan surface-format query failed: {error:?}"))?;
            let present_modes = unsafe {
                context.surface_loader.get_physical_device_surface_present_modes(physical_device, surface)
            }
            .map_err(|error| format!("Vulkan present-mode query failed: {error:?}"))?;
            if surface_formats.is_empty() || present_modes.is_empty() {
                continue;
            }

            let surface_capabilities = unsafe {
                context.surface_loader.get_physical_device_surface_capabilities(
                    physical_device,
                    surface,
                )
            }
            .map_err(|error| format!("Vulkan surface-capability query failed: {error:?}"))?;
            if surface_capabilities.min_image_count == 0
                || !surface_capabilities.supported_usage_flags.contains(vk::ImageUsageFlags::TRANSFER_DST)
            {
                continue;
            }

            let selected_format = surface_formats
                .iter()
                .find(|format| {
                    format.format == vk::Format::R8G8B8A8_UNORM
                        || format.format == vk::Format::R8G8B8A8_SRGB
                })
                .or_else(|| surface_formats.iter().find(|format| {
                    format.format == vk::Format::B8G8R8A8_UNORM
                        || format.format == vk::Format::B8G8R8A8_SRGB
                }))
                .copied();
            let Some(selected_format) = selected_format else {
                continue;
            };
            let selected_present_mode = if present_modes.contains(&vk::PresentModeKHR::MAILBOX) {
                vk::PresentModeKHR::MAILBOX
            } else if present_modes.contains(&vk::PresentModeKHR::FIFO) {
                vk::PresentModeKHR::FIFO
            } else {
                present_modes[0]
            };
            let device_name = unsafe { CStr::from_ptr(properties.device_name.as_ptr()) }
                .to_string_lossy()
                .into_owned();

            context.physical_device = Some(physical_device);
            context.queue_family_index = Some(queue_family_index);
            context.surface_format = Some(selected_format);
            context.present_mode = Some(selected_present_mode);
            context.device_name = Some(device_name);
            break;
        }

        let physical_device = context.physical_device
            .ok_or_else(|| "No transfer-capable Vulkan graphics/present queue with VK_KHR_swapchain was found".to_owned())?;
        let queue_family_index = context.queue_family_index
            .ok_or_else(|| "No compatible Vulkan queue family".to_owned())?;
        let surface_format = context.surface_format
            .ok_or_else(|| "No supported RGBA/BGRA 8-bit swapchain format".to_owned())?;
        let present_mode = context.present_mode
            .ok_or_else(|| "No Vulkan present mode is available".to_owned())?;

        let queue_priorities = [1.0f32];
        let queue_info = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family_index)
            .queue_priorities(&queue_priorities)];
        let device_extensions = [ash::khr::swapchain::NAME.as_ptr()];
        let device_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_info)
            .enabled_extension_names(&device_extensions);
        let device = unsafe {
            context.instance.create_device(physical_device, &device_info, None)
        }
        .map_err(|error| format!("Vulkan logical-device creation failed: {error:?}"))?;
        context.queue = Some(unsafe { device.get_device_queue(queue_family_index, 0) });
        context.swapchain_loader = Some(ash::khr::swapchain::Device::new(&context.instance, &device));
        context.device = Some(device);

        context.create_swapchain(window, surface_format, present_mode)?;
        Ok(context)
    }

    fn create_swapchain(
        &mut self,
        window: &ndk::native_window::NativeWindow,
        surface_format: ash::vk::SurfaceFormatKHR,
        present_mode: ash::vk::PresentModeKHR,
    ) -> Result<(), String> {
        use ash::vk;
        let surface = self.surface.ok_or_else(|| "Vulkan surface is missing".to_owned())?;
        let physical_device = self.physical_device.ok_or_else(|| "Vulkan physical device is missing".to_owned())?;
        let queue_family_index = self.queue_family_index.ok_or_else(|| "Vulkan queue family is missing".to_owned())?;
        let capabilities = unsafe {
            self.surface_loader.get_physical_device_surface_capabilities(physical_device, surface)
        }
        .map_err(|error| format!("Vulkan surface capabilities failed: {error:?}"))?;

        let requested_extent = if capabilities.current_extent.width != u32::MAX {
            capabilities.current_extent
        } else {
            vk::Extent2D {
                width: u32::try_from(window.width()).unwrap_or(1)
                    .clamp(capabilities.min_image_extent.width, capabilities.max_image_extent.width),
                height: u32::try_from(window.height()).unwrap_or(1)
                    .clamp(capabilities.min_image_extent.height, capabilities.max_image_extent.height),
            }
        };
        if requested_extent.width == 0 || requested_extent.height == 0 {
            return Err("Android Vulkan surface has zero extent".to_owned());
        }

        let desired_images = capabilities.min_image_count.saturating_add(1);
        let image_count = if capabilities.max_image_count > 0 {
            desired_images.min(capabilities.max_image_count)
        } else {
            desired_images
        };
        let supported_alpha = capabilities.supported_composite_alpha;
        let composite_alpha = [
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::INHERIT,
        ]
        .into_iter()
        .find(|flag| supported_alpha.contains(*flag))
        .ok_or_else(|| "No compatible Vulkan composite-alpha mode".to_owned())?;
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(surface)
            .min_image_count(image_count)
            .image_format(surface_format.format)
            .image_color_space(surface_format.color_space)
            .image_extent(requested_extent)
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::TRANSFER_DST)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(capabilities.current_transform)
            .composite_alpha(composite_alpha)
            .present_mode(present_mode)
            .clipped(true);
        let loader = self.swapchain_loader.as_ref()
            .ok_or_else(|| "Vulkan swapchain loader is missing".to_owned())?;
        let swapchain = unsafe { loader.create_swapchain(&info, None) }
            .map_err(|error| format!("Vulkan swapchain creation failed: {error:?}"))?;
        self.swapchain = Some(swapchain);
        self.extent = requested_extent;
        self.swapchain_images = unsafe { loader.get_swapchain_images(swapchain) }
            .map_err(|error| format!("Vulkan swapchain image query failed: {error:?}"))?;
        if self.swapchain_images.is_empty() {
            return Err("Vulkan swapchain returned no images".to_owned());
        }
        self.image_initialized = vec![false; self.swapchain_images.len()];

        let device = self.device.as_ref()
            .ok_or_else(|| "Vulkan device is missing".to_owned())?;
        let command_pool_info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(queue_family_index);
        self.command_pool = Some(unsafe { device.create_command_pool(&command_pool_info, None) }
            .map_err(|error| format!("Vulkan command-pool creation failed: {error:?}"))?);
        let command_pool = self.command_pool.ok_or_else(|| "Vulkan command pool is missing".to_owned())?;
        let command_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let command_buffers = unsafe { device.allocate_command_buffers(&command_info) }
            .map_err(|error| format!("Vulkan command-buffer allocation failed: {error:?}"))?;
        self.command_buffer = command_buffers.first().copied();

        let semaphore_info = vk::SemaphoreCreateInfo::default();
        self.image_available = Some(unsafe { device.create_semaphore(&semaphore_info, None) }
            .map_err(|error| format!("Vulkan acquire semaphore failed: {error:?}"))?);
        self.render_finished.try_reserve_exact(self.swapchain_images.len())
            .map_err(|_| "Vulkan present-semaphore metadata allocation failed".to_owned())?;
        for _ in 0..self.swapchain_images.len() {
            let semaphore = unsafe { device.create_semaphore(&semaphore_info, None) }
                .map_err(|error| format!("Vulkan per-image present semaphore failed: {error:?}"))?;
            self.render_finished.push(semaphore);
        }
        let fence_info = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
        self.in_flight_fence = Some(unsafe { device.create_fence(&fence_info, None) }
            .map_err(|error| format!("Vulkan frame fence failed: {error:?}"))?);

        let byte_count = u64::from(requested_extent.width)
            .checked_mul(u64::from(requested_extent.height))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| "Vulkan staging-buffer size overflow".to_owned())?;
        let buffer_info = vk::BufferCreateInfo::default()
            .size(byte_count)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { device.create_buffer(&buffer_info, None) }
            .map_err(|error| format!("Vulkan staging buffer creation failed: {error:?}"))?;
        self.staging_buffer = Some(buffer);
        let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
        let memory_properties = unsafe {
            self.instance.get_physical_device_memory_properties(physical_device)
        };
        let mut selected_memory_type = None;
        for index in 0..memory_properties.memory_type_count as usize {
            if requirements.memory_type_bits & (1u32 << index) == 0 {
                continue;
            }
            let flags = memory_properties.memory_types[index].property_flags;
            if flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT) {
                selected_memory_type = Some(index as u32);
                break;
            }
        }
        let memory_type_index = selected_memory_type
            .ok_or_else(|| "No host-visible coherent Vulkan staging memory type".to_owned())?;
        let allocation_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type_index);
        let memory = unsafe { device.allocate_memory(&allocation_info, None) }
            .map_err(|error| format!("Vulkan staging memory allocation failed: {error:?}"))?;
        self.staging_memory = Some(memory);
        unsafe { device.bind_buffer_memory(buffer, memory, 0) }
            .map_err(|error| format!("Vulkan staging memory bind failed: {error:?}"))?;
        self.staging_size = byte_count;
        let frame_len = usize::try_from(byte_count)
            .map_err(|_| "Vulkan CPU frame size exceeds host address space".to_owned())?;
        self.frame_pixels.try_reserve_exact(frame_len)
            .map_err(|_| "Vulkan CPU frame buffer allocation failed".to_owned())?;
        self.frame_pixels.resize(frame_len, 0);
        self.bgra_surface = matches!(
            surface_format.format,
            vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB
        );
        Ok(())
    }

    fn render(&mut self, panel: LauncherPanel) -> Result<(), String> {
        use ash::vk;
        let device = self.device.as_ref().ok_or_else(|| "Vulkan device is missing".to_owned())?;
        let loader = self.swapchain_loader.as_ref().ok_or_else(|| "Vulkan swapchain loader is missing".to_owned())?;
        let swapchain = self.swapchain.ok_or_else(|| "Vulkan swapchain is missing".to_owned())?;
        let queue = self.queue.ok_or_else(|| "Vulkan queue is missing".to_owned())?;
        let command_buffer = self.command_buffer.ok_or_else(|| "Vulkan command buffer is missing".to_owned())?;
        let acquire_semaphore = self.image_available.ok_or_else(|| "Vulkan acquire semaphore is missing".to_owned())?;
        let fence = self.in_flight_fence.ok_or_else(|| "Vulkan frame fence is missing".to_owned())?;
        let buffer = self.staging_buffer.ok_or_else(|| "Vulkan staging buffer is missing".to_owned())?;
        let memory = self.staging_memory.ok_or_else(|| "Vulkan staging memory is missing".to_owned())?;

        unsafe { device.wait_for_fences(&[fence], true, u64::MAX) }
            .map_err(|error| format!("Vulkan frame fence wait failed: {error:?}"))?;

        let width = usize::try_from(self.extent.width)
            .map_err(|_| "Vulkan frame width overflow".to_owned())?;
        let height = usize::try_from(self.extent.height)
            .map_err(|_| "Vulkan frame height overflow".to_owned())?;
        let stride = width;
        let byte_count = width.checked_mul(height).and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| "CPU launcher frame size overflow".to_owned())?;
        if self.frame_pixels.len() != byte_count {
            return Err("Vulkan CPU frame buffer size does not match the swapchain".to_owned());
        }
        self.frame_pixels.fill(0);
        draw_launcher_rgba8888(&mut self.frame_pixels, width, height, stride, panel, true);
        if self.bgra_surface {
            for pixel in self.frame_pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }

        let mapped = unsafe { device.map_memory(memory, 0, self.staging_size, vk::MemoryMapFlags::empty()) }
            .map_err(|error| format!("Vulkan staging map failed: {error:?}"))?;
        unsafe {
            core::ptr::copy_nonoverlapping(self.frame_pixels.as_ptr(), mapped.cast::<u8>(), self.frame_pixels.len());
            device.unmap_memory(memory);
        }

        let (image_index, _suboptimal) = unsafe {
            loader.acquire_next_image(swapchain, u64::MAX, acquire_semaphore, vk::Fence::null())
        }
        .map_err(|error| format!("Vulkan swapchain image acquisition failed: {error:?}"))?;
        let image = *self.swapchain_images.get(image_index as usize)
            .ok_or_else(|| "Vulkan returned an invalid swapchain image index".to_owned())?;
        let present_semaphore = *self.render_finished.get(image_index as usize)
            .ok_or_else(|| "Vulkan per-image present semaphore is missing".to_owned())?;

        let old_layout = if *self.image_initialized.get(image_index as usize)
            .ok_or_else(|| "Vulkan image-layout metadata is missing".to_owned())?
        {
            vk::ImageLayout::PRESENT_SRC_KHR
        } else {
            vk::ImageLayout::UNDEFINED
        };

        unsafe { device.reset_command_buffer(command_buffer, vk::CommandBufferResetFlags::empty()) }
            .map_err(|error| format!("Vulkan command-buffer reset failed: {error:?}"))?;
        let begin_info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        unsafe { device.begin_command_buffer(command_buffer, &begin_info) }
            .map_err(|error| format!("Vulkan command-buffer begin failed: {error:?}"))?;

        let subresource = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .base_mip_level(0)
            .level_count(1)
            .base_array_layer(0)
            .layer_count(1);
        let to_transfer = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .old_layout(old_layout)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(subresource);
        unsafe {
            device.cmd_pipeline_barrier(
                command_buffer,
                if old_layout == vk::ImageLayout::UNDEFINED {
                    vk::PipelineStageFlags::TOP_OF_PIPE
                } else {
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE
                },
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_transfer],
            );
        }

        let region = vk::BufferImageCopy::default()
            .buffer_offset(0)
            .buffer_row_length(0)
            .buffer_image_height(0)
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .mip_level(0)
                    .base_array_layer(0)
                    .layer_count(1),
            )
            .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
            .image_extent(vk::Extent3D { width: self.extent.width, height: self.extent.height, depth: 1 });
        unsafe {
            device.cmd_copy_buffer_to_image(
                command_buffer,
                buffer,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
        }

        let to_present = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::empty())
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(subresource);
        unsafe {
            device.cmd_pipeline_barrier(
                command_buffer,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_present],
            );
            device.end_command_buffer(command_buffer)
        }
        .map_err(|error| format!("Vulkan command-buffer end failed: {error:?}"))?;

        unsafe { device.reset_fences(&[fence]) }
            .map_err(|error| format!("Vulkan frame-fence reset failed: {error:?}"))?;
        let wait_semaphores = [acquire_semaphore];
        let wait_stages = [vk::PipelineStageFlags::TRANSFER];
        let command_buffers = [command_buffer];
        let signal_semaphores = [present_semaphore];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&wait_semaphores)
            .wait_dst_stage_mask(&wait_stages)
            .command_buffers(&command_buffers)
            .signal_semaphores(&signal_semaphores);
        unsafe { device.queue_submit(queue, &[submit], fence) }
            .map_err(|error| format!("Vulkan frame submission failed: {error:?}"))?;

        let swapchains = [swapchain];
        let image_indices = [image_index];
        let present = vk::PresentInfoKHR::default()
            .wait_semaphores(&signal_semaphores)
            .swapchains(&swapchains)
            .image_indices(&image_indices);
        unsafe { loader.queue_present(queue, &present) }
            .map_err(|error| format!("Vulkan frame presentation failed: {error:?}"))?;
        self.image_initialized[image_index as usize] = true;
        Ok(())
    }
}

#[cfg(target_os = "android")]
impl Drop for VulkanSurfaceContext {
    fn drop(&mut self) {
        unsafe {
            if let Some(device) = self.device.as_ref() {
                let _ = device.device_wait_idle();
                if let Some(fence) = self.in_flight_fence.take() {
                    device.destroy_fence(fence, None);
                }
                if let Some(semaphore) = self.image_available.take() {
                    device.destroy_semaphore(semaphore, None);
                }
                for semaphore in self.render_finished.drain(..) {
                    device.destroy_semaphore(semaphore, None);
                }
                if let Some(pool) = self.command_pool.take() {
                    device.destroy_command_pool(pool, None);
                }
                if let Some(buffer) = self.staging_buffer.take() {
                    device.destroy_buffer(buffer, None);
                }
                if let Some(memory) = self.staging_memory.take() {
                    device.free_memory(memory, None);
                }
            }
            if let (Some(loader), Some(swapchain)) = (self.swapchain_loader.as_ref(), self.swapchain.take()) {
                loader.destroy_swapchain(swapchain, None);
            }
            if let Some(device) = self.device.take() {
                device.destroy_device(None);
            }
            if let Some(surface) = self.surface.take() {
                self.surface_loader.destroy_surface(surface, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

#[cfg(target_os = "android")]
fn render_native_window(window: &ndk::native_window::NativeWindow, panel: LauncherPanel, vulkan_ready: bool) {
    let native_window = window.ptr().as_ptr() as *mut ndk_sys::ANativeWindow;
    unsafe {
        let geometry_status = ndk_sys::ANativeWindow_setBuffersGeometry(native_window, 0, 0, 1);
        if geometry_status != 0 {
            return;
        }
        let mut buffer = core::mem::MaybeUninit::<ndk_sys::ANativeWindow_Buffer>::zeroed().assume_init();
        let mut dirty = ndk_sys::ARect { left: 0, top: 0, right: 0, bottom: 0 };
        if ndk_sys::ANativeWindow_lock(native_window, &mut buffer, &mut dirty) != 0 {
            return;
        }
        if buffer.format == 1 && !buffer.bits.is_null() {
            let width = usize::try_from(buffer.width).unwrap_or(0);
            let height = usize::try_from(buffer.height).unwrap_or(0);
            let stride = usize::try_from(buffer.stride).unwrap_or(0);
            if let Some(byte_count) = stride.checked_mul(height).and_then(|count| count.checked_mul(4)) {
                let pixel_bytes = core::slice::from_raw_parts_mut(buffer.bits.cast::<u8>(), byte_count);
                draw_launcher_rgba8888(pixel_bytes, width, height, stride, panel, vulkan_ready);
            }
        }
        let _ = ndk_sys::ANativeWindow_unlockAndPost(native_window);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: android_activity::AndroidApp) {
    use android_activity::input::{InputEvent, MotionAction};
    use android_activity::{InputStatus, MainEvent, PollEvent};
    use std::time::Duration;

    let mut destroy_requested = false;
    let mut active_panel = LauncherPanel::Overview;
    let mut vulkan_renderer: Option<VulkanSurfaceContext> = None;
    while !destroy_requested {
        app.poll_events(Some(Duration::from_millis(16)), |event| match event {
            PollEvent::Main(MainEvent::Destroy) => destroy_requested = true,
            PollEvent::Main(MainEvent::InputAvailable) => {
                let dimensions = app.native_window().map(|window| (
                    usize::try_from(window.width()).unwrap_or(0),
                    usize::try_from(window.height()).unwrap_or(0),
                ));
                let mut selection = None;
                if let Ok(mut iterator) = app.input_events_iter() {
                    loop {
                        let has_event = iterator.next(|input_event| {
                            let InputEvent::MotionEvent(motion) = input_event else {
                                return InputStatus::Unhandled;
                            };
                            if motion.action() != MotionAction::Up {
                                return InputStatus::Unhandled;
                            }
                            let Some(pointer) = motion.pointers().next() else {
                                return InputStatus::Unhandled;
                            };
                            let Some((width, height)) = dimensions else {
                                return InputStatus::Unhandled;
                            };
                            if let Some(panel) = launcher_panel_at(pointer.x(), pointer.y(), width, height) {
                                selection = Some(panel);
                                InputStatus::Handled
                            } else {
                                InputStatus::Unhandled
                            }
                        });
                        if !has_event {
                            break;
                        }
                    }
                }
                if let Some(panel) = selection {
                    active_panel = panel;
                    if let Some(renderer) = vulkan_renderer.as_mut() {
                        if let Err(error) = renderer.render(active_panel) {
                            eprintln!("Vulkan presentation failed; falling back to NativeWindow: {error}");
                            vulkan_renderer = None;
                        }
                    }
                    if vulkan_renderer.is_none() {
                        if let Some(window) = app.native_window() {
                            render_native_window(&window, active_panel, false);
                        }
                    }
                }
            }
            PollEvent::Main(MainEvent::WindowResized { .. }) => {
                // Android may change the native buffer extent while retaining the Activity.
                // Tear down the old surface/device/swapchain before creating replacements.
                vulkan_renderer = None;
                if let Some(window) = app.native_window() {
                    match VulkanSurfaceContext::create(&window) {
                        Ok(renderer) => {
                            vulkan_renderer = Some(renderer);
                        }
                        Err(error) => {
                            eprintln!("Vulkan resize recreation failed; using NativeWindow fallback: {error}");
                        }
                    }
                    if let Some(renderer) = vulkan_renderer.as_mut() {
                        if let Err(error) = renderer.render(active_panel) {
                            eprintln!("Vulkan resized frame failed; using NativeWindow fallback: {error}");
                            vulkan_renderer = None;
                        }
                    }
                    if vulkan_renderer.is_none() {
                        render_native_window(&window, active_panel, false);
                    }
                }
            }
            PollEvent::Main(MainEvent::InitWindow { .. })
            | PollEvent::Main(MainEvent::RedrawNeeded { .. })
            | PollEvent::Main(MainEvent::GainedFocus) => {
                if let Some(window) = app.native_window() {
                    if vulkan_renderer.is_none() {
                        match VulkanSurfaceContext::create(&window) {
                            Ok(renderer) => {
                                if let Some(name) = renderer.device_name.as_deref() {
                                    eprintln!("Vulkan swapchain initialized on {name}");
                                }
                                vulkan_renderer = Some(renderer);
                            }
                            Err(error) => {
                                eprintln!("Vulkan swapchain unavailable; using NativeWindow fallback: {error}");
                            }
                        }
                    }
                    if let Some(renderer) = vulkan_renderer.as_mut() {
                        if let Err(error) = renderer.render(active_panel) {
                            eprintln!("Vulkan frame failed; using NativeWindow fallback: {error}");
                            vulkan_renderer = None;
                        }
                    }
                    if vulkan_renderer.is_none() {
                        render_native_window(&window, active_panel, false);
                    }
                }
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                vulkan_renderer = None;
                eprintln!("Peanuts Rust rewrite surface detached");
            }
            _ => {}
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_app_contract_is_stable() {
        assert_eq!(android_app_abi_version(), 1);
        assert_eq!(GUEST_PAGE_SIZE, 4096);
        assert_eq!(NCA_METADATA_AREA_BYTES, 0xC00);
        assert_eq!(GUEST_MEMORY_BUDGET_BYTES, 4 * 1024 * 1024 * 1024);
        assert!(A64_STATE_BYTES >= 31 * core::mem::size_of::<u64>());
    }

    #[test]
    fn viewport_is_centered_at_sixteen_nine() {
        assert_eq!(
            viewport_16_9(1280, 720),
            Viewport16x9 { left: 0, top: 0, width: 1280, height: 720 }
        );
        let wide = viewport_16_9(2392, 1080);
        assert_eq!(wide, Viewport16x9 { left: 236, top: 0, width: 1920, height: 1080 });
        let portrait = viewport_16_9(1080, 2392);
        assert!(portrait.width * 9 >= portrait.height * 16);
        assert!(portrait.width * 9 - portrait.height * 16 < 16);
    }

    #[test]
    fn launcher_touch_selects_panels_without_leaving_the_viewport() {
        assert_eq!(launcher_panel_at(200.0, 250.0, 1600, 900), Some(LauncherPanel::Package));
        assert_eq!(launcher_panel_at(1100.0, 250.0, 1600, 900), Some(LauncherPanel::System));
        assert_eq!(launcher_panel_at(200.0, 80.0, 1600, 900), Some(LauncherPanel::Overview));
        assert_eq!(launcher_panel_at(850.0, 800.0, 1600, 900), None);
        assert_eq!(launcher_panel_at(f32::NAN, 200.0, 1600, 900), None);
    }

    #[test]
    fn launcher_draws_pixels_and_preserves_stride() {
        let width = 1200usize;
        let height = 675usize;
        let stride = width + 8;
        let mut pixels = vec![0u8; stride * height * 4];
        draw_launcher_rgba8888(&mut pixels, width, height, stride, LauncherPanel::Overview, false);
        let bottom_left = ((height - 1) * stride) * 4;
        assert_eq!(&pixels[bottom_left..bottom_left + 4], &[12, 19, 32, 255]);
        let middle = (height / 2 * stride + width / 2) * 4;
        assert_ne!(&pixels[middle..middle + 4], &[5, 8, 16, 255]);
    }
}
