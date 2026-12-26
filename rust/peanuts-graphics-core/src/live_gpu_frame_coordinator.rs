//! Host-testable live frame submission and honest fence-retirement coordinator.
//!
//! Connects drained `AuthenticatedTitleRuntime` Maxwell draw batches to the
//! single-frame-in-flight Vulkan presentation loop while enforcing strict
//! syncpoint honesty:
//! - Draining a batch from guest memory never advances syncpoint `min_value`.
//! - Returning from `vkQueueSubmit` / `vkQueuePresentKHR` moves the batch into
//!   `in_flight` without advancing `min_value`.
//! - `min_value` advances ONLY when `retire_in_flight` confirms that the
//!   Vulkan fence signaled (`vkWaitForFences` returned `Ok(())`) and the guest
//!   backend successfully acknowledges completion.
//! - A failed fence wait retains the in-flight record: an error is not proof
//!   of GPU quiescence and cannot authorize resource retirement.
//! - Pre-submit `OutOfDate` preserves the queued batch for retry after
//!   swapchain recreation; only work proven not to have been submitted may be
//!   cancelled without waiting for GPU completion.

use crate::authenticated_title_runtime::PendingGpuDrawBatch;
use crate::maxwell_live_draw_resources::StagedGuestDrawResources;
use crate::maxwell_texture_upload::TextureDeviceCapabilities;
use crate::maxwell_vulkan_graphics_pipeline::{GraphicsDeviceLimits, StagedGraphicsDrawBatch};
use crate::nvhost_syncpoint::NvHostFence;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LiveFrameCoordinatorError {
    PreviousFrameStillInFlight,
    BackendCancellationFailed { session_handle: u64, error: String },
    BackendOperationFailed { session_handle: u64, error: String },
}

#[derive(Clone, Debug)]
pub struct PendingTitleDrawSubmission {
    pub session_handle: u64,
    pub batch: PendingGpuDrawBatch,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InFlightTitleSubmissions {
    pub session_handle: u64,
    pub submission_ids: Vec<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FrameRetireOutcome {
    Idle,
    Completed {
        session_handle: u64,
        fences: Vec<NvHostFence>,
    },
    FenceFailed {
        session_handle: u64,
        submission_count: usize,
        error: String,
    },
    BackendError {
        session_handle: u64,
        error: String,
    },
}

/// Narrow port implemented by the global Android title session registry in
/// production and by direct `AuthenticatedTitleRuntime` fixtures in host tests.
pub trait LiveTitleDrawBackend {
    type Error: core::fmt::Debug;

    fn active_session_handle(&self) -> Option<u64>;

    fn drain_pending_draws(
        &mut self,
        session_handle: u64,
        limits: &GraphicsDeviceLimits,
    ) -> Result<Option<PendingGpuDrawBatch>, Self::Error>;

    fn drain_pending_draws_with_caps(
        &mut self,
        session_handle: u64,
        limits: &GraphicsDeviceLimits,
        _texture_caps: &TextureDeviceCapabilities,
    ) -> Result<Option<PendingGpuDrawBatch>, Self::Error> {
        self.drain_pending_draws(session_handle, limits)
    }

    fn complete_submissions(
        &mut self,
        session_handle: u64,
        submission_ids: &[u64],
    ) -> Result<Vec<NvHostFence>, Self::Error>;

    fn fail_submissions(
        &mut self,
        session_handle: u64,
        submission_ids: &[u64],
    ) -> Result<(), Self::Error>;

    /// Invoked strictly after the real Vulkan swapchain finishes presenting a
    /// frame (`SwapchainPresentStatus::Presented`), signaling the guest `vi:u`
    /// vsync event and releasing the oldest queued `nvnflinger` slot.
    fn on_frame_presented(&mut self, _session_handle: u64) {}
}

pub type PreparedLiveFrameBatch<'a> = (&'a StagedGraphicsDrawBatch, &'a [Option<StagedGuestDrawResources>], u64);

#[derive(Default)]
pub struct LiveTitleFrameCoordinator {
    queued: Option<PendingTitleDrawSubmission>,
    in_flight: Option<InFlightTitleSubmissions>,
}

impl LiveTitleFrameCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_queued(&self) -> bool {
        self.queued.is_some()
    }

    pub fn has_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn queued_session_handle(&self) -> Option<u64> {
        self.queued.as_ref().map(|entry| entry.session_handle)
    }

    pub fn in_flight_session_handle(&self) -> Option<u64> {
        self.in_flight.as_ref().map(|entry| entry.session_handle)
    }

    /// Wait for the previous frame's Vulkan fence and retire or cancel its
    /// `nvdrv` submissions honestly. Must run before submitting a new frame,
    /// before recreating the swapchain render pass, and on window teardown.
    pub fn retire_in_flight<F, E, B>(
        &mut self,
        wait_for_fence: F,
        backend: &mut B,
    ) -> FrameRetireOutcome
    where
        F: FnOnce() -> Result<(), E>,
        E: core::fmt::Debug,
        B: LiveTitleDrawBackend,
    {
        let Some(in_flight) = self.in_flight.take() else {
            return FrameRetireOutcome::Idle;
        };
        match wait_for_fence() {
            Ok(()) => match backend
                .complete_submissions(in_flight.session_handle, &in_flight.submission_ids)
            {
                Ok(fences) => FrameRetireOutcome::Completed {
                    session_handle: in_flight.session_handle,
                    fences,
                },
                Err(error) => {
                    // The Vulkan fence has signaled, but guest submission
                    // acknowledgement did not commit. Retain the exact IDs so
                    // the caller can retry; dropping this batch here would
                    // strand guest syncpoints permanently below max_value.
                    let session_handle = in_flight.session_handle;
                    self.in_flight = Some(in_flight);
                    FrameRetireOutcome::BackendError {
                        session_handle,
                        error: format!("{error:?}"),
                    }
                },
            },
            Err(fence_error) => {
                // A failed fence wait does not prove that the GPU has stopped
                // accessing resources referenced by this submission. Keep the
                // submission owned by the coordinator and retry the wait; do
                // not acknowledge or cancel guest work on an ambiguous result.
                let session_handle = in_flight.session_handle;
                let submission_count = in_flight.submission_ids.len();
                self.in_flight = Some(in_flight);
                FrameRetireOutcome::FenceFailed {
                    session_handle,
                    submission_count,
                    error: format!("{fence_error:?}"),
                }
            }
        }
    }

    /// Return the currently queued batch (preserving submission order across
    /// pre-submit retries) or drain the next atomic batch from the active
    /// authenticated title session.
    pub fn prepare_next_batch<B: LiveTitleDrawBackend>(
        &mut self,
        limits: &GraphicsDeviceLimits,
        backend: &mut B,
     ) -> Result<Option<&StagedGraphicsDrawBatch>, LiveFrameCoordinatorError> {
        // Do not drain another guest batch while the previous queue submission
        // is still in flight. The caller must wait for its Vulkan fence first;
        // leaving the guest FIFO untouched prevents accidental cancellation of
        // work merely because the renderer is enforcing one frame in flight.
        if self.in_flight.is_some() {
            return Ok(None);
        }
        let active = backend.active_session_handle();
        if let Some((session_handle, submission_ids)) = self.queued.as_ref()
            .filter(|queued| Some(queued.session_handle) != active)
            .map(|queued| (queued.session_handle, queued.batch.submission_ids.clone()))
        {
            backend.fail_submissions(session_handle, &submission_ids).map_err(|error| {
                LiveFrameCoordinatorError::BackendCancellationFailed {
                    session_handle,
                    error: format!("{error:?}"),
                }
            })?;
            self.queued.take();
        }
        if self.queued.is_none() {
            if let Some(session_handle) = active {
                if let Some(batch) = backend.drain_pending_draws(session_handle, limits).map_err(|error| LiveFrameCoordinatorError::BackendOperationFailed { session_handle, error: format!("{error:?}") })? {
                    self.queued = Some(PendingTitleDrawSubmission {
                        session_handle,
                        batch,
                    });
                }
            }
        }
        Ok(self.queued.as_ref().map(|entry| &entry.batch.batch))
    }

    /// Resource-aware variant used by the Android production frame loop.
    /// Queue ownership and fence retirement remain governed by the same
    /// coordinator state machine as the legacy draw path.
    pub fn prepare_next_batch_with_caps<B: LiveTitleDrawBackend>(
        &mut self,
        limits: &GraphicsDeviceLimits,
        texture_caps: &TextureDeviceCapabilities,
        backend: &mut B,
    ) -> Result<Option<PreparedLiveFrameBatch<'_>>, LiveFrameCoordinatorError> {
        // Keep pending guest FIFO work in the authenticated runtime until the
        // previous Vulkan submission has retired. Returning None here prevents
        // the Android loop from draining and then cancelling an unsubmitted
        // batch while a prior frame's fence is still pending.
        if self.in_flight.is_some() {
            return Ok(None);
        }
        let active = backend.active_session_handle();
        if let Some((session_handle, submission_ids)) = self.queued.as_ref()
            .filter(|queued| Some(queued.session_handle) != active)
            .map(|queued| (queued.session_handle, queued.batch.submission_ids.clone()))
        {
            backend.fail_submissions(session_handle, &submission_ids).map_err(|error| {
                LiveFrameCoordinatorError::BackendCancellationFailed {
                    session_handle,
                    error: format!("{error:?}"),
                }
            })?;
            self.queued.take();
        }
        if self.queued.is_none() {
            if let Some(session_handle) = active {
                if let Some(batch) =
                    backend.drain_pending_draws_with_caps(session_handle, limits, texture_caps).map_err(|error| LiveFrameCoordinatorError::BackendOperationFailed { session_handle, error: format!("{error:?}") })?
                {
                    self.queued = Some(PendingTitleDrawSubmission {
                        session_handle,
                        batch,
                    });
                }
            }
        }
        Ok(self
            .queued
            .as_ref()
            .map(|entry| (
                &entry.batch.batch,
                entry.batch.draw_resources.as_slice(),
                entry.session_handle,
            )))
    }

    /// Record the exact outcome of presenting the queued live batch.
    ///
    /// - `submitted == true`: GPU accepted the command buffer with the
    ///   in-flight fence attached; move the batch to `in_flight` without
    ///   advancing any syncpoint yet.
    /// - `submitted == false, retry_if_unsubmitted == true`: e.g.,
    ///   `acquire_next_image` returned `OutOfDate` before `queue_submit`;
    ///   keep the batch queued so the next frame retries after resize.
    /// - `submitted == false, retry_if_unsubmitted == false`: unrecoverable
    ///   pre-submit failure (e.g., unsupported shader/vertex layout or missing
    ///   executor); cancel the submission without advancing `min_value`.
    pub fn record_present_result<B: LiveTitleDrawBackend>(
        &mut self,
        submitted: bool,
        retry_if_unsubmitted: bool,
        backend: &mut B,
    ) -> Result<(), LiveFrameCoordinatorError> {
        if self.queued.is_none() {
            return Ok(());
        }
        if submitted {
            if self.in_flight.is_some() {
                return Err(LiveFrameCoordinatorError::PreviousFrameStillInFlight);
            }
            if let Some(queued) = self.queued.take() {
                self.in_flight = Some(InFlightTitleSubmissions {
                    session_handle: queued.session_handle,
                    submission_ids: queued.batch.submission_ids,
                });
            }
            Ok(())
        } else if retry_if_unsubmitted {
            Ok(())
        } else {
            if let Some((session_handle, submission_ids)) = self.queued.as_ref()
                .map(|queued| (queued.session_handle, queued.batch.submission_ids.clone()))
            {
                backend.fail_submissions(session_handle, &submission_ids).map_err(|error| {
                    LiveFrameCoordinatorError::BackendCancellationFailed {
                        session_handle,
                        error: format!("{error:?}"),
                    }
                })?;
                self.queued.take();
            }
            Ok(())
        }
    }

    /// Retire any already-submitted GPU batch via its fence and cancel any
    /// unsubmitted queued batch on window termination or teardown.
    pub fn finish_and_cancel_all<F, E, B>(
        &mut self,
        wait_for_fence: F,
        backend: &mut B,
    ) -> FrameRetireOutcome
    where
        F: FnOnce() -> Result<(), E>,
        E: core::fmt::Debug,
        B: LiveTitleDrawBackend,
    {
        let retired = self.retire_in_flight(wait_for_fence, backend);
        if let Some((session_handle, submission_ids)) = self.queued.as_ref()
            .map(|queued| (queued.session_handle, queued.batch.submission_ids.clone()))
        {
            if let Err(error) = backend.fail_submissions(session_handle, &submission_ids) {
                return FrameRetireOutcome::BackendError {
                    session_handle,
                    error: format!("queued submission cancellation failed: {error:?}"),
                };
            }
            self.queued.take();
        }
        retired
    }
}

pub const fn abi_self_check() -> bool {
    core::mem::size_of::<LiveTitleFrameCoordinator>() > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authenticated_title_runtime::{
        AuthenticatedTitleRuntime, AuthenticatedTitleRuntimeConfig,
        AuthenticatedTitleRuntimeError, PendingDrawStageError,
    };
    use crate::guest_memory::{GuestMemory, MEMORY_ATTRIBUTE_UNCACHED, Permissions, PAGE_SIZE};
    use crate::guest_process_coordinator::GuestProcessSessionCoordinator;
    use crate::maxwell_vulkan_graphics_pipeline::MaxwellBringupTriangleFixture;
    use crate::nso_loader::LoadedNsoModule;
    use crate::nvdrv::{
        NvDrvDevice, NvResultCode, NVGPU_AS_FLAG_FIXED_OFFSET, NVGPU_AS_IOCTL_ALLOC_AS_EX,
        NVGPU_AS_IOCTL_BIND_CHANNEL, NVGPU_AS_IOCTL_MAP_BUFFER_EX,
        NVGPU_GPFIFO_ENTRY_PUSHBUFFER, NVGPU_GPFIFO_ENTRY_SIZE_SHIFT,
        NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO, NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD,
        NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, NVMAP_ALLOC_FLAG_READ_WRITE,
        NVMAP_ALLOC_FLAG_WAS_UNCACHED, NVMAP_IOC_ALLOC, NVMAP_IOC_CREATE,
    };
    use crate::nvhost_syncpoint::NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET;
    use crate::title_program_loader::LoadedAuthenticatedProgramNso;

    struct SingleRuntimeBackend {
        handle: u64,
        active: bool,
        runtime: AuthenticatedTitleRuntime,
        cancelled_calls: Vec<(u64, Vec<u64>)>,
        fail_next_completion: bool,
    }

    impl LiveTitleDrawBackend for SingleRuntimeBackend {
        type Error = String;

        fn active_session_handle(&self) -> Option<u64> {
            self.active.then_some(self.handle)
        }

        fn drain_pending_draws(
            &mut self,
            session_handle: u64,
            limits: &GraphicsDeviceLimits,
        ) -> Result<Option<PendingGpuDrawBatch>, Self::Error> {
            if session_handle != self.handle {
                return Err("session_not_found".to_owned());
            }
            self.runtime
                .drain_and_stage_pending_maxwell_draws(limits)
                .map_err(|err: PendingDrawStageError| format!("{err:?}"))
        }

        fn complete_submissions(
            &mut self,
            session_handle: u64,
            submission_ids: &[u64],
        ) -> Result<Vec<NvHostFence>, Self::Error> {
            if session_handle != self.handle {
                return Err("session_not_found".to_owned());
            }
            if self.fail_next_completion {
                self.fail_next_completion = false;
                return Err("injected_completion_failure".to_owned());
            }
            self.runtime
                .complete_gpu_submissions(submission_ids)
                .map_err(|err: AuthenticatedTitleRuntimeError| format!("{err:?}"))
        }

        fn fail_submissions(
            &mut self,
            session_handle: u64,
            submission_ids: &[u64],
        ) -> Result<(), Self::Error> {
            self.cancelled_calls
                .push((session_handle, submission_ids.to_vec()));
            if session_handle != self.handle {
                return Err("session_not_found".to_owned());
            }
            self.runtime
                .fail_gpu_submissions(submission_ids)
                .map_err(|err: AuthenticatedTitleRuntimeError| format!("{err:?}"))
        }
    }

    fn setup_runtime_with_triangle() -> (SingleRuntimeBackend, u32, [u8; 8]) {
        let fixture = MaxwellBringupTriangleFixture::new();
        let vertex_cpu_va = 0x10_000u64;
        let index_cpu_va = 0x11_000u64;
        let push_cpu_va = 0x12_000u64;
        let push_gpu_va = 0x22_0000u64;
        let push_bytes: Vec<u8> = fixture
            .pushbuffer_words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();

        let mut memory = GuestMemory::new(8 * 1024 * 1024).unwrap();
        const NOP: u32 = 0xD503_201F;
        let code: Vec<u8> = [NOP].into_iter().flat_map(u32::to_le_bytes).collect();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code)).unwrap();

        for (va, bytes) in [
            (vertex_cpu_va, fixture.vertex_bytes.as_slice()),
            (index_cpu_va, fixture.index_bytes.as_slice()),
            (push_cpu_va, push_bytes.as_slice()),
        ] {
            let mut page = vec![0u8; PAGE_SIZE];
            page[..bytes.len()].copy_from_slice(bytes);
            memory.map(va, PAGE_SIZE, Permissions::READ_WRITE, Some(&page)).unwrap();
            memory
                .set_memory_attribute(
                    va,
                    PAGE_SIZE,
                    MEMORY_ATTRIBUTE_UNCACHED,
                    MEMORY_ATTRIBUTE_UNCACHED,
                )
                .unwrap();
        }

        let mut coordinator = GuestProcessSessionCoordinator::new();
        let token = coordinator.create_process(memory).unwrap();
        let loaded = LoadedAuthenticatedProgramNso {
            module: LoadedNsoModule {
                module_base: 0x1000,
                image_size: PAGE_SIZE as u64,
                text_address: 0x1000,
                rodata_address: None,
                data_address: None,
                bss_address: None,
                mapped_segment_count: 1,
                mapped_bytes: PAGE_SIZE as u64,
            },
            npdm: crate::authenticated_title_runtime::tests::authenticated_test_metadata(),
        };
        let config = AuthenticatedTitleRuntimeConfig {
            guest_memory_budget_bytes: 8 * 1024 * 1024,
            main_stack_base: 0x3000,
            main_stack_size: PAGE_SIZE,
            module_base: 0x1000,
            ..AuthenticatedTitleRuntimeConfig::default()
        };
        let mut runtime = AuthenticatedTitleRuntime::publish_loaded_program_for_tests(
            coordinator,
            token,
            loaded,
            &config,
        )
        .unwrap();

        let nvmap_fd = runtime.nvdrv_open(NvDrvDevice::NvMap).unwrap();
        let as_fd = runtime.nvdrv_open(NvDrvDevice::NvHostAsGpu).unwrap();
        let gpu_fd = runtime.nvdrv_open(NvDrvDevice::NvHostGpu).unwrap();

        let mut as_ex = [0u8; 40];
        as_ex[0..4].copy_from_slice(&0x1_0000u32.to_le_bytes());
        as_ex[16..24].copy_from_slice(&0x10_0000u64.to_le_bytes());
        as_ex[24..32].copy_from_slice(&0x40_0000u64.to_le_bytes());
        as_ex[32..40].copy_from_slice(&0x30_0000u64.to_le_bytes());
        assert_eq!(
            runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX, &as_ex).unwrap().result,
            NvResultCode::Success
        );

        for (cpu_va, gpu_va) in [
            (vertex_cpu_va, fixture.vertex_gpu_va),
            (index_cpu_va, fixture.index_gpu_va),
            (push_cpu_va, push_gpu_va),
        ] {
            let mut create = [0u8; 8];
            create[0..4].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
            let reply = runtime.nvdrv_ioctl(nvmap_fd, NVMAP_IOC_CREATE, &create).unwrap();
            let handle = u32::from_le_bytes(reply.output[4..8].try_into().unwrap());
            let mut alloc = [0u8; 32];
            alloc[0..4].copy_from_slice(&handle.to_le_bytes());
            alloc[8..12].copy_from_slice(
                &(NVMAP_ALLOC_FLAG_READ_WRITE | NVMAP_ALLOC_FLAG_WAS_UNCACHED).to_le_bytes(),
            );
            alloc[12..16].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
            alloc[24..32].copy_from_slice(&cpu_va.to_le_bytes());
            assert_eq!(
                runtime.nvdrv_ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &alloc).unwrap().result,
                NvResultCode::Success
            );
            let mut map = [0u8; 40];
            map[0..4].copy_from_slice(&NVGPU_AS_FLAG_FIXED_OFFSET.to_le_bytes());
            map[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
            map[8..12].copy_from_slice(&handle.to_le_bytes());
            map[24..32].copy_from_slice(&(PAGE_SIZE as u64).to_le_bytes());
            map[32..40].copy_from_slice(&gpu_va.to_le_bytes());
            assert_eq!(
                runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map).unwrap().result,
                NvResultCode::Success
            );
        }

        assert_eq!(
            runtime.nvdrv_ioctl(gpu_fd, NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD, &nvmap_fd.to_le_bytes()).unwrap().result,
            NvResultCode::Success
        );
        assert_eq!(
            runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_BIND_CHANNEL, &gpu_fd.to_le_bytes()).unwrap().result,
            NvResultCode::Success
        );
        let mut alloc_gp = [0u8; 8];
        alloc_gp[0..4].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(
            runtime.nvdrv_ioctl(gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO, &alloc_gp).unwrap().result,
            NvResultCode::Success
        );

        let entry0 = push_gpu_va as u32;
        let entry1 = ((push_gpu_va >> 32) as u32 & 0xff)
            | NVGPU_GPFIFO_ENTRY_PUSHBUFFER
            | ((fixture.pushbuffer_words.len() as u32) << NVGPU_GPFIFO_ENTRY_SIZE_SHIFT);
        let mut inline_entry = [0u8; 8];
        inline_entry[0..4].copy_from_slice(&entry0.to_le_bytes());
        inline_entry[4..8].copy_from_slice(&entry1.to_le_bytes());

        (
            SingleRuntimeBackend {
                handle: 42,
                active: true,
                runtime,
                cancelled_calls: Vec::new(),
                fail_next_completion: false,
            },
            gpu_fd,
            inline_entry,
        )
    }

    fn submit_triangle(backend: &mut SingleRuntimeBackend, gpu_fd: u32, inline_entry: &[u8; 8]) -> u32 {
        let mut hdr = [0u8; 24];
        hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        hdr[12..16].copy_from_slice(&NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET.to_le_bytes());
        let reply = backend
            .runtime
            .nvdrv_ioctl2(gpu_fd, NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, &hdr, inline_entry)
            .unwrap();
        assert_eq!(reply.result, NvResultCode::Success);
        u32::from_le_bytes(reply.output[20..24].try_into().unwrap())
    }

    #[test]
    fn two_frame_cycle_retires_syncpoint_only_after_fence_wait() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();

        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        let batch = coord.prepare_next_batch(&limits, &mut backend).unwrap().unwrap();
        assert_eq!(batch.draws.len(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        // Moving to in_flight after queue_submit must NOT advance min_value yet.
        coord.record_present_result(true, false, &mut backend).unwrap();
        assert!(coord.has_in_flight());
        assert!(!coord.has_queued());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);

        // A second guest draw may arrive while frame 1 is in flight, but it
        // must remain in the guest FIFO. The coordinator must not drain it and
        // let the Android loop cancel it just because only one frame may be
        // submitted at a time.
        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 2);
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_none());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 2);

        // Only once wait_for_fence returns Ok(()) does frame 1 advance min_value to 1.
        let outcome = coord.retire_in_flight(|| Ok::<(), &str>(()), &mut backend);
        assert_eq!(
            outcome,
            FrameRetireOutcome::Completed {
                session_handle: 42,
                fences: vec![NvHostFence { id: 0, value: 1 }],
            }
        );
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 2);

        // Once frame 1 retires, the still-pending guest FIFO batch can be drained,
        // submitted and retired cleanly as frame 2.
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());
        coord.record_present_result(true, false, &mut backend).unwrap();
        let outcome2 = coord.retire_in_flight(|| Ok::<(), &str>(()), &mut backend);
        assert_eq!(
            outcome2,
            FrameRetireOutcome::Completed {
                session_handle: 42,
                fences: vec![NvHostFence { id: 0, value: 2 }],
            }
        );
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 2);
        backend.runtime.stop_and_release().unwrap();
    }

    #[test]
    fn resource_aware_path_keeps_guest_fifo_pending_until_previous_fence_retires() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let caps = TextureDeviceCapabilities::vulkan_1_1_adreno_baseline();
        let mut coord = LiveTitleFrameCoordinator::new();

        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        assert!(coord.prepare_next_batch_with_caps(&limits, &caps, &mut backend).unwrap().is_some());
        coord.record_present_result(true, false, &mut backend).unwrap();

        // Keep the second guest submission in the runtime while frame 1 is
        // still in flight; the production resource-aware path must not drain it.
        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 2);
        assert!(coord.prepare_next_batch_with_caps(&limits, &caps, &mut backend).unwrap().is_none());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 2);

        assert!(matches!(
            coord.retire_in_flight(|| Ok::<(), &str>(()), &mut backend),
            FrameRetireOutcome::Completed { session_handle: 42, .. }
        ));
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);

        assert!(coord.prepare_next_batch_with_caps(&limits, &caps, &mut backend).unwrap().is_some());
        coord.record_present_result(true, false, &mut backend).unwrap();
        assert!(matches!(
            coord.retire_in_flight(|| Ok::<(), &str>(()), &mut backend),
            FrameRetireOutcome::Completed { session_handle: 42, .. }
        ));
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 2);
        backend.runtime.stop_and_release().unwrap();
    }

    #[test]
    fn backend_acknowledgement_failure_retains_fenced_batch_for_retry() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();

        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());
        coord.record_present_result(true, false, &mut backend).unwrap();
        assert!(coord.has_in_flight());

        // The Vulkan fence is already signaled, but the title backend
        // transiently fails to acknowledge the guest submission.
        backend.fail_next_completion = true;
        let failed = coord.retire_in_flight(|| Ok::<(), &str>(()), &mut backend);
        assert!(matches!(failed, FrameRetireOutcome::BackendError { session_handle: 42, .. }));
        assert!(coord.has_in_flight());
        assert_eq!(coord.in_flight_session_handle(), Some(42));
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        // Retry acknowledgement without re-submitting or waiting on a new frame.
        let retried = coord.retire_in_flight(|| Ok::<(), &str>(()), &mut backend);
        assert_eq!(
            retried,
            FrameRetireOutcome::Completed {
                session_handle: 42,
                fences: vec![NvHostFence { id: 0, value: 1 }],
            }
        );
        assert!(!coord.has_in_flight());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);
        backend.runtime.stop_and_release().unwrap();
    }

    #[test]
    fn out_of_date_before_submit_preserves_batch_and_errors_cancel_without_advancing() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();

        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());

        // Pre-submit OutOfDate preserves queued batch for retry after resize.
        coord.record_present_result(false, true, &mut backend).unwrap();
        assert!(coord.has_queued());
        assert!(!coord.has_in_flight());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        // A failed fence wait leaves GPU completion unknown. Retain the
        // in-flight submission and its guest syncpoint for a later retry.
        coord.record_present_result(true, false, &mut backend).unwrap();
        let failed = coord.retire_in_flight(|| Err("TRANSIENT_WAIT_ERROR"), &mut backend);
        assert!(matches!(failed, FrameRetireOutcome::FenceFailed { submission_count: 1, .. }));
        assert!(coord.has_in_flight());
        assert_eq!(coord.in_flight_session_handle(), Some(42));
        assert!(backend.cancelled_calls.is_empty());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        // Once the fence is observed signaled, completion advances the syncpoint.
        let retried = coord.retire_in_flight(|| Ok::<(), &str>(()), &mut backend);
        assert_eq!(
            retried,
            FrameRetireOutcome::Completed {
                session_handle: 42,
                fences: vec![NvHostFence { id: 0, value: 1 }],
            }
        );
        assert!(!coord.has_in_flight());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        // A separate pre-submit record error may safely cancel its queued batch.
        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 2);
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());
        coord.record_present_result(false, false, &mut backend).unwrap();
        assert!(!coord.has_queued());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        backend.runtime.stop_and_release().unwrap();
    }

    #[test]
    fn finish_and_cancel_all_retires_in_flight_and_cancels_queued() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();

        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());
        coord.record_present_result(true, false, &mut backend).unwrap();

        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 2);
        // The first batch still owns the single in-flight Vulkan frame. The
        // second guest submission must remain in the runtime FIFO and must not
        // be drained into the coordinator until the first fence retires.
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_none());
        assert!(coord.has_in_flight());
        assert!(!coord.has_queued());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 2);

        let retired = coord.finish_and_cancel_all(|| Ok::<(), &str>(()), &mut backend);
        assert_eq!(
            retired,
            FrameRetireOutcome::Completed {
                session_handle: 42,
                fences: vec![NvHostFence { id: 0, value: 1 }],
            }
        );
        assert!(!coord.has_in_flight());
        assert!(!coord.has_queued());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 2);

        // Once the first fence has retired, the second FIFO batch may be
        // drained and explicitly cancelled during teardown. Cancellation must
        // not advance the guest's completed syncpoint.
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());
        assert!(coord.has_queued());
        assert_eq!(
            coord.finish_and_cancel_all(|| Ok::<(), &str>(()), &mut backend),
            FrameRetireOutcome::Idle
        );
        assert!(!coord.has_queued());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        backend.runtime.stop_and_release().unwrap();
    }

    #[test]
    fn stale_queued_batch_is_cancelled_when_active_session_changes() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();

        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());
        backend.active = false;

        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_none());
        assert!(!coord.has_queued());
        assert_eq!(backend.cancelled_calls.len(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 0);
        assert!(abi_self_check());

        backend.runtime.stop_and_release().unwrap();
    }
}
