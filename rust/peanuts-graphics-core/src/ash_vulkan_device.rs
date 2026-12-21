//! Android Vulkan instance, surface and device bootstrap owned by Rust.
//!
//! This module creates the Vulkan objects needed by the Android renderer and
//! instantiates the Ash buffer-memory backend. It deliberately does not create
//! a swapchain or submit draws; those are subsequent renderer stages.

use ash::vk;

pub fn queue_supports_graphics_compute_present(
    flags: vk::QueueFlags,
    supports_present: bool,
) -> bool {
    flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
        && supports_present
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
}

#[cfg(target_os = "android")]
mod android {
    use super::queue_supports_graphics_compute_present;
    use crate::ash_vulkan_memory::{
        AshVulkanBufferMemoryBackend, AshVulkanMemoryError,
    };
    use ash::{vk, Device, Entry, Instance};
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
        physical_device_name: String,
        buffer_memory_backend: Option<AshVulkanBufferMemoryBackend>,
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
                physical_device_name,
                buffer_memory_backend: Some(buffer_memory_backend),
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

    }

    impl Drop for VulkanAndroidDevice {
        fn drop(&mut self) {
            unsafe {
                let _ = self.device.device_wait_idle();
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
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
