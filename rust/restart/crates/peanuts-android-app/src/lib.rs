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
            if surface_capabilities.min_image_count == 0 {
                continue;
            }

            let selected_format = surface_formats
                .iter()
                .find(|format| {
                    format.format == vk::Format::B8G8R8A8_SRGB
                        && format.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
                })
                .copied()
                .unwrap_or(surface_formats[0]);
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
            return Ok(context);
        }

        Err("No Vulkan 1.1 graphics/present queue with VK_KHR_swapchain was found".to_owned())
    }
}

#[cfg(target_os = "android")]
impl Drop for VulkanSurfaceContext {
    fn drop(&mut self) {
        unsafe {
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
    let mut vulkan_surface: Option<VulkanSurfaceContext> = None;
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
                    if let Some(window) = app.native_window() {
                        render_native_window(&window, active_panel, vulkan_surface.is_some());
                    }
                }
            }
            PollEvent::Main(MainEvent::InitWindow { .. })
            | PollEvent::Main(MainEvent::WindowResized { .. })
            | PollEvent::Main(MainEvent::RedrawNeeded { .. })
            | PollEvent::Main(MainEvent::GainedFocus) => {
                if let Some(window) = app.native_window() {
                    if vulkan_surface.is_none() {
                        match VulkanSurfaceContext::create(&window) {
                            Ok(context) => {
                                if let Some(name) = context.device_name.as_deref() {
                                    eprintln!("Vulkan surface ready on {name}");
                                }
                                if let (Some(queue), Some(format), Some(mode), Some(device)) = (
                                    context.queue_family_index,
                                    context.surface_format,
                                    context.present_mode,
                                    context.physical_device,
                                ) {
                                    eprintln!(
                                        "Vulkan presentation capability: device={device:?}, queue={queue}, format={}, mode={}",
                                        format.format.as_raw(),
                                        mode.as_raw()
                                    );
                                }
                                vulkan_surface = Some(context);
                            }
                            Err(error) => {
                                eprintln!("Vulkan initialization pending: {error}");
                            }
                        }
                    }
                    render_native_window(&window, active_panel, vulkan_surface.is_some());
                }
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                vulkan_surface = None;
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
