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
use peanuts_graphics_core::ash_vulkan_device::VulkanAndroidDevice;
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_shader_spirv::emit_sm53_fadd_spirv;
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_sm53_fadd::{
    lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions,
};
#[cfg(target_os = "android")]
use peanuts_graphics_core::maxwell_vulkan_compute_pipeline::OwnedVulkanComputePipeline;
#[cfg(target_os = "android")]
use peanuts_graphics_core::parallel_runtime_contracts::ResourceAccess;
#[cfg(target_os = "android")]
use std::time::Duration;

/// Version of the narrow C ABI used by Android packaging smoke checks.
pub const ANDROID_SHELL_ABI_VERSION: u32 = 1;

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_abi_version() -> u32 {
    ANDROID_SHELL_ABI_VERSION
}

#[cfg(target_os = "android")]
fn smoke_test_tegra_gpu_memory_ownership(gpu: &VulkanAndroidDevice) -> Result<(), String> {
    let manager = gpu
        .create_tegra_gpu_memory_manager(
            0x4000_0000,
            4096,
            1024,
            4 * 1024 * 1024,
        )
        .map_err(|error| format!("manager creation: {error:?}"))?;
    let allocation = manager
        .allocate(4096, 4096, ResourceAccess::ReadWrite)
        .map_err(|error| format!("Vulkan backing allocation: {error:?}"))?;
    let payload = [0x50u8, 0x45, 0x41, 0x4E, 0x55, 0x54, 0x53, 0x21];

    let operation = (|| {
        manager.write_cpu(allocation, 0, &payload)
            .map_err(|error| format!("mapped Vulkan buffer write: {error:?}"))?;
        manager.flush_cpu_writes(allocation, 0, payload.len() as u64)
            .map_err(|error| format!("Vulkan flush: {error:?}"))?;
        let readback = manager.read_cpu(allocation, 0, payload.len())
            .map_err(|error| format!("Vulkan invalidate/readback: {error:?}"))?;
        if readback.as_slice() != payload {
            return Err("Vulkan buffer readback did not match the written bytes".to_owned());
        }
        let resolved = manager.resolve_gpu_address(
            allocation.gpu_virtual_address,
            allocation.byte_len,
            ResourceAccess::ReadWrite,
        ).map_err(|error| format!("generation-qualified GPU VA resolve: {error:?}"))?;
        if resolved.allocation != allocation
            || resolved.allocation_offset != 0
            || resolved.contiguous_bytes < allocation.byte_len
        {
            return Err("GPU VA resolve returned a different allocation generation/range".to_owned());
        }
        manager.release(allocation)
            .map_err(|error| format!("Vulkan allocation release: {error:?}"))?;
        if manager.resolve_gpu_address(
            allocation.gpu_virtual_address,
            1,
            ResourceAccess::ReadWrite,
        ).is_ok() {
            return Err("released GPU VA still resolved to a live allocation".to_owned());
        }
        let stats = manager.stats();
        if stats.allocation_count != 0 || stats.used_bytes != 0 {
            return Err("GPU memory accounting did not return to zero after release".to_owned());
        }
        Ok(())
    })();
    operation
}

#[cfg(target_os = "android")]
fn smoke_test_sm53_fadd_compute_pipeline(gpu: &VulkanAndroidDevice) -> Result<(), String> {
    // R3 = R1 + R2, predicate PT (always true). Phase 3.62 initializes
    // R1=1.25 and R2=2.75 and checks R3=4.0; use that exact instruction now
    // so this pipeline smoke and the next dispatch phase share one fixture.
    let program_words = [
        0xaaaa_0000_0000_0000u64,
        0x5c58_0000_0027_0103u64,
    ];
    // The instruction image is fixed at 16 bytes. Keep it on the stack rather
    // than allocating a temporary Vec on Activity initialization.
    let mut program_image = [0u8; 16];
    program_image[..8].copy_from_slice(&program_words[0].to_le_bytes());
    program_image[8..].copy_from_slice(&program_words[1].to_le_bytes());
    let semantic_ir = lower_sm53_fadd_compute_program(
        &program_image,
        MaxwellSm53FAddOptions::default(),
    ).map_err(|error| format!("SM53 FADD lowering: {error:?}"))?;
    let spirv = emit_sm53_fadd_spirv(&semantic_ir)
        .map_err(|error| format!("SM53 FADD SPIR-V emission: {error:?}"))?;
    // Borrow the device dispatch owner: the pipeline cannot outlive the
    // VulkanAndroidDevice that destroys the underlying VkDevice.
    let pipeline = OwnedVulkanComputePipeline::create(
        gpu.device(),
        &spirv,
    ).map_err(|error| format!("SM53 FADD Vulkan compute pipeline: {error:?}"))?;

    if pipeline.descriptor_binding_count() != 3 {
        return Err("SM53 FADD pipeline descriptor ABI did not expose three storage bindings".to_owned());
    }
    // Pipeline creation is the Phase 3.61 gate. No descriptor sets are bound
    // and no dispatch is submitted by this smoke path.
    drop(pipeline);
    Ok(())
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
                                match smoke_test_tegra_gpu_memory_ownership(&gpu) {
                                    Ok(()) => eprintln!(
                                        "Peanuts Rust Tegra GPU backing/VA lifecycle smoke passed"
                                    ),
                                    Err(error) => eprintln!(
                                        "Peanuts Rust Tegra GPU backing/VA lifecycle smoke failed: {error}"
                                    ),
                                }
                                match smoke_test_sm53_fadd_compute_pipeline(&gpu) {
                                    Ok(()) => eprintln!(
                                        "Peanuts Rust SM53 FADD Vulkan compute pipeline creation passed (not dispatched)"
                                    ),
                                    Err(error) => eprintln!(
                                        "Peanuts Rust SM53 FADD Vulkan compute pipeline creation failed: {error}"
                                    ),
                                }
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
                                    }
                                    Err(error) => {
                                        eprintln!("Peanuts Vulkan swapchain initialization failed: {error:?}");
                                    }
                                }
                                // Keep the device/window pair alive even when initial
                                // swapchain negotiation fails; a later resize may retry.
                                active_vulkan_window = Some(ActiveVulkanWindow {
                                    _gpu: gpu,
                                    _window: window,
                                });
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
                        // A zero-sized surface can occur while the Activity is
                        // minimized. Keep the previous swapchain and retry on
                        // the next nonzero resize instead of destroying the device.
                        if width == 0 || height == 0 {
                            return None;
                        }
                        active
                            ._gpu
                            .create_or_resize_swapchain(width, height)
                            .err()
                            .map(|error| format!("{error:?}"))
                    });
                    if let Some(error) = resize_error {
                        eprintln!("Peanuts Vulkan swapchain resize failed: {error}");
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
