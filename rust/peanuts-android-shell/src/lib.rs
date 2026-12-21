//! Experimental Rust-only Android NativeActivity entry point.
//!
//! This shell owns Activity lifecycle, the native window and the Vulkan
//! instance/surface/device. Swapchain creation, UI, rendering and SAF remain
//! separate integration stages.

#[cfg(target_os = "android")]
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
#[cfg(target_os = "android")]
use android_activity::ndk::native_window::NativeWindow;
#[cfg(target_os = "android")]
use peanuts_graphics_core::ash_vulkan_device::{VulkanAndroidDevice, VulkanFrameStatus};
#[cfg(target_os = "android")]
use std::time::Duration;

/// Version of the narrow C ABI used by Android packaging smoke checks.
pub const ANDROID_SHELL_ABI_VERSION: u32 = 1;

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_abi_version() -> u32 {
    ANDROID_SHELL_ABI_VERSION
}

#[cfg(target_os = "android")]
struct ActiveVulkanWindow {
    // Destroy Vulkan children before releasing the Activity's native window.
    _gpu: VulkanAndroidDevice,
    _window: NativeWindow,
}

/// Android NativeActivity calls this exported Rust-ABI entry point on its
/// dedicated app thread. Rendering is initialized only while a native window
/// is available; Vulkan objects are destroyed on TerminateWindow before the
/// Activity releases that window.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    let mut destroy_requested = false;
    let mut native_window_available = app.native_window().is_some();
    let mut input_events_seen = 0_u64;
    let mut active_vulkan_window: Option<ActiveVulkanWindow> = None;

    while !destroy_requested {
        app.poll_events(Some(Duration::from_millis(250)), |event| {
            match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    drop(active_vulkan_window.take());
                    native_window_available = app.native_window().is_some();
                    if let Some(window) = app.native_window() {
                        // SAFETY: window is an acquired NativeWindow retained in ActiveVulkanWindow.
                        match unsafe { VulkanAndroidDevice::create(window.ptr().cast()) } {
                            Ok(mut gpu) => {
                                let width = window.width().max(0) as u32;
                                let height = window.height().max(0) as u32;
                                match gpu.create_or_resize_swapchain(width, height) {
                                    Ok(swapchain) => {
                                        eprintln!(
                                            "Peanuts Vulkan initialized: {}; swapchain {}x{} with {} images",
                                            gpu.physical_device_name(),
                                            swapchain.extent.width,
                                            swapchain.extent.height,
                                            swapchain.image_count
                                        );
                                        let first_frame = gpu.render_clear_frame([0.035, 0.045, 0.065, 1.0]);
                                        let frame_result = match first_frame {
                                            Ok(VulkanFrameStatus::Presented) => Ok(()),
                                            Ok(VulkanFrameStatus::RecreateSwapchain) => {
                                                gpu.create_or_resize_swapchain(width, height)
                                                    .and_then(|_| gpu.render_clear_frame([0.035, 0.045, 0.065, 1.0])
                                                        .map(|status| match status {
                                                            VulkanFrameStatus::Presented => (),
                                                            VulkanFrameStatus::RecreateSwapchain => (),
                                                        }))
                                                    .map(|_| ())
                                            }
                                            Err(error) => Err(error),
                                        };
                                        match frame_result {
                                            Ok(()) => {
                                                eprintln!("Peanuts Vulkan diagnostic clear frame submitted for presentation");
                                                active_vulkan_window = Some(ActiveVulkanWindow {
                                                    _gpu: gpu,
                                                    _window: window,
                                                });
                                            }
                                            Err(error) => {
                                                eprintln!("Peanuts Vulkan diagnostic frame failed: {error:?}");
                                            }
                                        }
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan swapchain initialization failed: {error:?}");
                                    }
                                }
                            }
                            Err(error) => {
                                eprintln!("Peanuts Vulkan initialization failed: {error:?}");
                            }
                        }
                    }
                }
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                    // Destroy swapchain/surface/device before the Activity releases the window.
                    drop(active_vulkan_window.take());
                    native_window_available = false;
                }
                PollEvent::Main(MainEvent::WindowResized { .. }) => {
                    let resize_error = active_vulkan_window.as_mut().and_then(|active| {
                        let width = active._window.width().max(0) as u32;
                        let height = active._window.height().max(0) as u32;
                        if width == 0 || height == 0 {
                            return None;
                        }
                        match active._gpu.create_or_resize_swapchain(width, height) {
                            Ok(_) => match active._gpu.render_clear_frame([0.035, 0.045, 0.065, 1.0]) {
                                Ok(VulkanFrameStatus::Presented) => None,
                                Ok(VulkanFrameStatus::RecreateSwapchain) => {
                                    // A second resize is deferred to the next
                                    // native-window event rather than spinning.
                                    Some("surface requested another swapchain recreation".to_owned())
                                }
                                Err(error) => Some(format!("{error:?}")),
                            },
                            Err(error) => Some(format!("{error:?}")),
                        }
                    });
                    if let Some(error) = resize_error {
                        eprintln!("Peanuts Vulkan resize/frame submission failed: {error}");
                        drop(active_vulkan_window.take());
                    }
                }
                PollEvent::Main(MainEvent::InputAvailable) => {
                    if let Ok(mut input_events) = app.input_events_iter() {
                        while input_events.next(|_input| {
                            input_events_seen = input_events_seen.saturating_add(1);
                            InputStatus::Unhandled
                        }) {}
                    }
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    drop(active_vulkan_window.take());
                    destroy_requested = true;
                }
                PollEvent::Wake | PollEvent::Timeout => {}
                _ => {}
            }
        });
    }

    let _final_state = (
        native_window_available,
        input_events_seen,
        active_vulkan_window.is_some(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_abi_version_is_stable() {
        assert_eq!(peanuts_android_shell_abi_version(), 1);
    }
}
