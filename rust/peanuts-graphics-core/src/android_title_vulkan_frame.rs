//! Production Android frame runner for authenticated title GPU submissions.
//!
//! The runner is the final bridge between the title's nvdrv/Maxwell draw queue,
//! the single-frame-in-flight Vulkan device, and fence-gated nvhost syncpoints.
//! It never acknowledges a guest submission merely because recording or
//! vkQueuePresentKHR returned; the in-flight fence must signal first.

use crate::android_title_session::{AndroidTitleSessionDrawBackend, TitleDrawSessionError};
use crate::ash_vulkan_device::{
    SwapchainInfo, SwapchainPresentOutcome, SwapchainPresentStatus,
    VulkanAndroidBootstrapError, VulkanAndroidDevice,
};
use crate::live_gpu_frame_coordinator::{
    FrameRetireOutcome, LiveFrameCoordinatorError, LiveTitleFrameCoordinator,
};
use crate::maxwell_vulkan_graphics_pipeline::{
    VulkanGraphicsDrawExecutor, VulkanGraphicsExecutorError,
};

#[derive(Debug)]
pub enum AndroidTitleVulkanFrameError {
    GraphicsExecutor(VulkanGraphicsExecutorError),
    FrameRetirement(FrameRetireOutcome),
    Backend(TitleDrawSessionError),
    Coordinator(LiveFrameCoordinatorError),
    Present(ash::vk::Result),
    Swapchain(VulkanAndroidBootstrapError),
}

#[derive(Clone, Debug)]
pub struct AndroidTitleVulkanFrameReport {
    pub present: SwapchainPresentOutcome,
    pub title_batch_submitted: bool,
    pub queued_for_retry: bool,
    pub previous_frame_retirement: FrameRetireOutcome,
}

/// Connects the authenticated title draw queue to one Rust-owned Vulkan
/// Android renderer. It owns the device-bound shader/pipeline/upload caches;
/// drop this runner before the VulkanAndroidDevice.
pub struct AndroidTitleVulkanFrameRunner {
    coordinator: LiveTitleFrameCoordinator,
    backend: AndroidTitleSessionDrawBackend,
    executor: VulkanGraphicsDrawExecutor,
}

impl AndroidTitleVulkanFrameRunner {
    pub fn new(
        device: &VulkanAndroidDevice,
        initial_upload_capacity: u64,
    ) -> Result<Self, AndroidTitleVulkanFrameError> {
        let executor = device.create_graphics_draw_executor(initial_upload_capacity)
            .map_err(AndroidTitleVulkanFrameError::GraphicsExecutor)?;
        Ok(Self {
            coordinator: LiveTitleFrameCoordinator::new(),
            backend: AndroidTitleSessionDrawBackend,
            executor,
        })
    }

    fn retire_previous_frame(
        &mut self,
        device: &VulkanAndroidDevice,
    ) -> Result<FrameRetireOutcome, AndroidTitleVulkanFrameError> {
        let outcome = self.coordinator.retire_in_flight(
            || device.wait_for_in_flight_frame(),
            &mut self.backend,
        );
        match &outcome {
            FrameRetireOutcome::Idle | FrameRetireOutcome::Completed { .. } => Ok(outcome),
            FrameRetireOutcome::FenceFailed { .. }
            | FrameRetireOutcome::BackendError { .. } => {
                Err(AndroidTitleVulkanFrameError::FrameRetirement(outcome))
            }
        }
    }

    /// Render the next authenticated-title batch, if one is queued.
    ///
    /// A pre-submit OUT_OF_DATE result keeps the exact batch queued for retry.
    /// A successful queue submit moves the batch to in-flight, but the guest
    /// syncpoints are not completed until the next call observes its fence.
    /// Returns None when no title work is ready.
    pub fn render_next_frame(
        &mut self,
        device: &mut VulkanAndroidDevice,
        clear_color: [f32; 4],
    ) -> Result<Option<AndroidTitleVulkanFrameReport>, AndroidTitleVulkanFrameError> {
        let previous_frame_retirement = self.retire_previous_frame(device)?;
        let limits = device.graphics_device_limits();

        // Keep the queued batch borrow scoped to command recording. The
        // coordinator is mutated only after Vulkan has returned its submit status.
        let present_result = {
            let queued = self.coordinator
                .prepare_next_batch(&limits, &mut self.backend)
                .map_err(AndroidTitleVulkanFrameError::Backend)?;
            match queued {
                Some(batch) => Some(device.present_graphics_draws_tracked(
                    clear_color,
                    &mut self.executor,
                    batch,
                )),
                None => None,
            }
        };

        let Some(present_result) = present_result else {
            return Ok(None);
        };

        match present_result {
            Ok(present) => {
                let queued_for_retry = !present.submitted
                    && present.status == SwapchainPresentStatus::OutOfDate;
                self.coordinator.record_present_result(
                    present.submitted,
                    queued_for_retry,
                    &mut self.backend,
                ).map_err(AndroidTitleVulkanFrameError::Coordinator)?;
                Ok(Some(AndroidTitleVulkanFrameReport {
                    present,
                    title_batch_submitted: present.submitted,
                    queued_for_retry,
                    previous_frame_retirement,
                }))
            }
            Err(error) => {
                // If queue_submit already succeeded, the coordinator keeps the
                // batch in-flight so the next call waits its fence. If it did
                // not submit, the backend cancels its pending syncpoint IDs.
                self.coordinator.record_present_result(
                    error.submitted,
                    false,
                    &mut self.backend,
                ).map_err(AndroidTitleVulkanFrameError::Coordinator)?;
                Err(AndroidTitleVulkanFrameError::Present(error.error))
            }
        }
    }

    /// Recreate the swapchain only after any submitted title batch has been
    /// fence-retired. A queued pre-submit batch is preserved for the next frame.
    pub fn recreate_swapchain(
        &mut self,
        device: &mut VulkanAndroidDevice,
        width: u32,
        height: u32,
    ) -> Result<SwapchainInfo, AndroidTitleVulkanFrameError> {
        let _ = self.retire_previous_frame(device)?;
        device.create_or_resize_swapchain(width, height)
            .map_err(AndroidTitleVulkanFrameError::Swapchain)
    }

    /// Call before destroying/releasing the Android window or Vulkan device.
    /// It waits for and acknowledges an in-flight submission, and cancels any
    /// queued batch that was never accepted by vkQueueSubmit.
    pub fn finish_before_window_release(
        &mut self,
        device: &VulkanAndroidDevice,
    ) -> FrameRetireOutcome {
        self.coordinator.finish_and_cancel_all(
            || device.wait_for_in_flight_frame(),
            &mut self.backend,
        )
    }
}
