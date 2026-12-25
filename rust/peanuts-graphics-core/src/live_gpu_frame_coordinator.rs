//! Host-testable live frame submission and honest fence-retirement coordinator.
//!
//! Connects drained `AuthenticatedTitleRuntime` Maxwell draw batches to the
//! single-frame-in-flight Vulkan presentation loop while enforcing strict
//! syncpoint honesty:
//! - Draining a batch from guest memory never advances syncpoint `min_value`.
//! - Returning from `vkQueueSubmit` / `vkQueuePresentKHR` moves the batch into
//!   `in_flight` without advancing `min_value`.
//! - `min_value` advances ONLY when `retire_in_flight` confirms that the
//!   Vulkan fence signaled (`vkWaitForFences` returned `Ok(())`).
//! - Pre-submit `OutOfDate` preserves the queued batch for retry after
//!   swapchain recreation. Failed fence waits retain in-flight ownership until
//!   a later successful wait proves GPU completion; failed cancellation keeps
//!   queued ownership until the backend confirms cancellation.

use crate::authenticated_title_runtime::{
    PendingGpuDrawBatch, PendingGpuDrawBatchWithUniforms, StagedGuestUniformBufferBinding,
};
use crate::maxwell_vulkan_graphics_pipeline::{GraphicsDeviceLimits, StagedGraphicsDrawBatch};
use crate::nvhost_syncpoint::NvHostFence;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LiveFrameCoordinatorError {
    PreviousFrameStillInFlight,
    WrongQueuedBatchKind,
    BackendCancellationFailed(String),
}

#[derive(Clone, Debug)]
pub struct PendingTitleDrawSubmission {
    pub session_handle: u64,
    pub batch: PendingGpuDrawBatch,
}

#[derive(Clone, Debug)]
pub struct PendingTitleUniformDrawSubmission {
    pub session_handle: u64,
    pub batch: PendingGpuDrawBatchWithUniforms,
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
}

/// Extension port for a backend that can preserve the per-draw UBO payloads.
/// The default keeps existing backends source-compatible and returns empty UBO metadata.
pub trait LiveTitleUniformDrawBackend: LiveTitleDrawBackend {
    fn drain_pending_draws_with_uniforms(
        &mut self,
        session_handle: u64,
        limits: &GraphicsDeviceLimits,
    ) -> Result<Option<PendingGpuDrawBatchWithUniforms>, Self::Error> {
        self.drain_pending_draws(session_handle, limits).map(|batch| {
            batch.map(|pending| PendingGpuDrawBatchWithUniforms {
                pending,
                uniform_buffers: Vec::new(),
            })
        })
    }
}

#[derive(Default)]
pub struct LiveTitleFrameCoordinator {
    queued: Option<PendingTitleDrawSubmission>,
    uniform_queued: Option<PendingTitleUniformDrawSubmission>,
    in_flight: Option<InFlightTitleSubmissions>,
}

impl LiveTitleFrameCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_queued(&self) -> bool {
        self.queued.is_some() || self.uniform_queued.is_some()
    }

    pub fn has_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn queued_session_handle(&self) -> Option<u64> {
        self.queued.as_ref().map(|entry| entry.session_handle)
            .or_else(|| self.uniform_queued.as_ref().map(|entry| entry.session_handle))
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
                // A failed fence wait is not proof that the GPU stopped
                // executing the submitted command buffer. Preserve ownership
                // and syncpoint state until a later wait succeeds.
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
    ) -> Result<Option<&StagedGraphicsDrawBatch>, B::Error> {
        let active = backend.active_session_handle();
        if let Some(stale) = self.uniform_queued.as_ref() {
            if Some(stale.session_handle) != active {
                backend.fail_submissions(stale.session_handle, &stale.batch.pending.submission_ids)?;
                self.uniform_queued = None;
            }
        }
        if self.uniform_queued.is_some() {
            return Ok(None);
        }
        if let Some(stale) = self.queued.as_ref() {
            if Some(stale.session_handle) != active {
                backend.fail_submissions(stale.session_handle, &stale.batch.submission_ids)?;
                self.queued = None;
            }
        }
        if self.queued.is_none() {
            if let Some(session_handle) = active {
                if let Some(batch) = backend.drain_pending_draws(session_handle, limits)? {
                    self.queued = Some(PendingTitleDrawSubmission {
                        session_handle,
                        batch,
                    });
                }
            }
        }
        Ok(self.queued.as_ref().map(|entry| &entry.batch.batch))
    }

    /// Return the UBO-aware batch currently queued or drain the next atomic
    /// batch from the active authenticated title session. The legacy and UBO
    /// queues are mutually exclusive but share the same fence-retirement state.
    pub fn prepare_next_batch_with_uniforms<B: LiveTitleUniformDrawBackend>(
        &mut self,
        limits: &GraphicsDeviceLimits,
        backend: &mut B,
    ) -> Result<Option<(&StagedGraphicsDrawBatch, &[StagedGuestUniformBufferBinding])>, B::Error> {
        let active = backend.active_session_handle();
        if let Some(stale) = self.queued.as_ref() {
            if Some(stale.session_handle) != active {
                backend.fail_submissions(stale.session_handle, &stale.batch.submission_ids)?;
                self.queued = None;
            }
        }
        if self.queued.is_some() {
            return Ok(None);
        }
        if let Some(stale) = self.uniform_queued.as_ref() {
            if Some(stale.session_handle) != active {
                backend.fail_submissions(stale.session_handle, &stale.batch.pending.submission_ids)?;
                self.uniform_queued = None;
            }
        }
        if self.uniform_queued.is_none() {
            if let Some(session_handle) = active {
                if let Some(batch) = backend.drain_pending_draws_with_uniforms(session_handle, limits)? {
                    self.uniform_queued = Some(PendingTitleUniformDrawSubmission { session_handle, batch });
                }
            }
        }
        Ok(self.uniform_queued.as_ref().map(|entry| {
            (&entry.batch.pending.batch, entry.batch.uniform_buffers.as_slice())
        }))
    }

    /// Record the presentation outcome for the queued UBO-aware batch.
    pub fn record_uniform_present_result<B: LiveTitleDrawBackend>(
        &mut self,
        submitted: bool,
        retry_if_unsubmitted: bool,
        backend: &mut B,
    ) -> Result<(), LiveFrameCoordinatorError> {
        if self.uniform_queued.is_none() {
            return if self.queued.is_some() { Err(LiveFrameCoordinatorError::WrongQueuedBatchKind) } else { Ok(()) };
        }
        if submitted {
            if self.in_flight.is_some() {
                return Err(LiveFrameCoordinatorError::PreviousFrameStillInFlight);
            }
            if let Some(queued) = self.uniform_queued.take() {
                self.in_flight = Some(InFlightTitleSubmissions {
                    session_handle: queued.session_handle,
                    submission_ids: queued.batch.pending.submission_ids,
                });
            }
            Ok(())
        } else if retry_if_unsubmitted {
            Ok(())
        } else {
            if let Some(queued) = self.uniform_queued.as_ref() {
                backend.fail_submissions(queued.session_handle, &queued.batch.pending.submission_ids)
                    .map_err(|error| LiveFrameCoordinatorError::BackendCancellationFailed(format!("{error:?}")))?;
                self.uniform_queued = None;
            }
            Ok(())
        }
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
            return if self.uniform_queued.is_some() { Err(LiveFrameCoordinatorError::WrongQueuedBatchKind) } else { Ok(()) };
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
            if let Some(queued) = self.queued.as_ref() {
                backend.fail_submissions(queued.session_handle, &queued.batch.submission_ids)
                    .map_err(|error| LiveFrameCoordinatorError::BackendCancellationFailed(format!("{error:?}")))?;
                self.queued = None;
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
        if let Some(queued) = self.queued.as_ref() {
            if let Err(error) = backend.fail_submissions(queued.session_handle, &queued.batch.submission_ids) {
                return FrameRetireOutcome::BackendError {
                    session_handle: queued.session_handle,
                    error: format!("queued submission cancellation failed: {error:?}"),
                };
            }
            self.queued = None;
        }
        if let Some(queued) = self.uniform_queued.as_ref() {
            if let Err(error) = backend.fail_submissions(queued.session_handle, &queued.batch.pending.submission_ids) {
                return FrameRetireOutcome::BackendError {
                    session_handle: queued.session_handle,
                    error: format!("queued UBO submission cancellation failed: {error:?}"),
                };
            }
            self.uniform_queued = None;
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
        fail_next_cancellation: bool,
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
            if self.fail_next_cancellation {
                self.fail_next_cancellation = false;
                return Err("injected_cancellation_failure".to_owned());
            }
            if session_handle != self.handle {
                return Err("session_not_found".to_owned());
            }
            self.runtime
                .fail_gpu_submissions(submission_ids)
                .map_err(|err: AuthenticatedTitleRuntimeError| format!("{err:?}"))
        }
    }

    impl LiveTitleUniformDrawBackend for SingleRuntimeBackend {
        fn drain_pending_draws_with_uniforms(
            &mut self,
            session_handle: u64,
            limits: &GraphicsDeviceLimits,
        ) -> Result<Option<PendingGpuDrawBatchWithUniforms>, Self::Error> {
            if session_handle != self.handle {
                return Err("session_not_found".to_owned());
            }
            self.runtime
                .drain_and_stage_pending_maxwell_draws_with_uniforms(limits)
                .map_err(|err: PendingDrawStageError| format!("{err:?}"))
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
                fail_next_cancellation: false,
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
    fn ubo_aware_batch_uses_same_fence_gated_submission_lifecycle() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();

        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        let (batch, uniforms) = coord
            .prepare_next_batch_with_uniforms(&limits, &mut backend)
            .unwrap()
            .unwrap();
        assert_eq!(batch.draws.len(), 1);
        assert!(uniforms.is_empty());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);

        // An unsubmitted out-of-date result retains the exact UBO-aware batch.
        coord.record_uniform_present_result(false, true, &mut backend).unwrap();
        assert!(coord.has_queued());
        assert_eq!(coord.queued_session_handle(), Some(42));

        coord.record_uniform_present_result(true, false, &mut backend).unwrap();
        assert!(coord.has_in_flight());
        assert!(!coord.has_queued());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);

        let failed = coord.retire_in_flight(|| Err("ERROR_DEVICE_LOST"), &mut backend);
        assert!(matches!(failed, FrameRetireOutcome::FenceFailed { submission_count: 1, .. }));
        assert!(coord.has_in_flight());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        let retired = coord.retire_in_flight(|| Ok::<(), &str>(()), &mut backend);
        assert_eq!(retired, FrameRetireOutcome::Completed {
            session_handle: 42,
            fences: vec![NvHostFence { id: 0, value: 1 }],
        });
        assert!(!coord.has_in_flight());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        backend.runtime.stop_and_release().unwrap();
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

        // Attempting to overwrite an unretired in-flight frame is rejected.
        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 2);
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());
        assert_eq!(
            coord.record_present_result(true, false, &mut backend),
            Err(LiveFrameCoordinatorError::PreviousFrameStillInFlight)
        );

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

        // Now frame 2 submits and retires cleanly to 2.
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

        // A failed fence wait is not proof of GPU quiescence: retain the
        // in-flight submission and its pending syncpoint for a later retry.
        coord.record_present_result(true, false, &mut backend).unwrap();
        let failed = coord.retire_in_flight(|| Err("ERROR_DEVICE_LOST"), &mut backend);
        assert!(matches!(failed, FrameRetireOutcome::FenceFailed { submission_count: 1, .. }));
        assert!(coord.has_in_flight());
        assert_eq!(coord.in_flight_session_handle(), Some(42));
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        // A later successful fence wait is the only operation that retires it.
        let retried = coord.retire_in_flight(|| Ok::<(), &str>(()), &mut backend);
        assert!(matches!(retried, FrameRetireOutcome::Completed { session_handle: 42, .. }));
        assert!(!coord.has_in_flight());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        // Unrecoverable pre-submit record failure cancels a fresh queued batch.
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
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());
        assert!(coord.has_in_flight());
        assert!(coord.has_queued());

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
        // Submission 1 retired at 1; submission 2 was cancelled without advancing min_value.
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        backend.runtime.stop_and_release().unwrap();
    }

    #[test]
    fn legacy_queued_batch_is_retained_when_cancellation_fails() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();
        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        assert!(coord.prepare_next_batch(&limits, &mut backend).unwrap().is_some());

        backend.fail_next_cancellation = true;
        assert!(matches!(
            coord.record_present_result(false, false, &mut backend),
            Err(LiveFrameCoordinatorError::BackendCancellationFailed(_))
        ));
        assert!(coord.has_queued());
        assert_eq!(coord.queued_session_handle(), Some(42));
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        coord.record_present_result(false, false, &mut backend).unwrap();
        assert!(!coord.has_queued());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 0);
        backend.runtime.stop_and_release().unwrap();
    }

    #[test]
    fn ubo_queued_batch_is_retained_when_cancellation_fails() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();
        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        assert!(coord.prepare_next_batch_with_uniforms(&limits, &mut backend).unwrap().is_some());

        backend.fail_next_cancellation = true;
        assert!(matches!(
            coord.record_uniform_present_result(false, false, &mut backend),
            Err(LiveFrameCoordinatorError::BackendCancellationFailed(_))
        ));
        assert!(coord.has_queued());
        assert_eq!(coord.queued_session_handle(), Some(42));
        assert_eq!(backend.runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        coord.record_uniform_present_result(false, false, &mut backend).unwrap();
        assert!(!coord.has_queued());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 0);
        backend.runtime.stop_and_release().unwrap();
    }

    #[test]
    fn finish_and_cancel_all_retains_queued_batch_when_cancellation_fails() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();
        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        assert!(coord.prepare_next_batch_with_uniforms(&limits, &mut backend).unwrap().is_some());

        backend.fail_next_cancellation = true;
        let failed = coord.finish_and_cancel_all(|| Ok::<(), &str>(()), &mut backend);
        assert!(matches!(failed, FrameRetireOutcome::BackendError { session_handle: 42, .. }));
        assert!(coord.has_queued());
        assert_eq!(coord.queued_session_handle(), Some(42));

        let retried = coord.finish_and_cancel_all(|| Ok::<(), &str>(()), &mut backend);
        assert_eq!(retried, FrameRetireOutcome::Idle);
        assert!(!coord.has_queued());
        backend.runtime.stop_and_release().unwrap();
    }

    #[test]
    fn stale_ubo_batch_is_retained_when_backend_cancellation_fails() {
        let (mut backend, gpu_fd, inline_entry) = setup_runtime_with_triangle();
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut coord = LiveTitleFrameCoordinator::new();
        assert_eq!(submit_triangle(&mut backend, gpu_fd, &inline_entry), 1);
        assert!(coord.prepare_next_batch_with_uniforms(&limits, &mut backend).unwrap().is_some());

        backend.active = false;
        backend.fail_next_cancellation = true;
        assert!(coord.prepare_next_batch_with_uniforms(&limits, &mut backend).is_err());
        assert!(coord.has_queued());
        assert_eq!(coord.queued_session_handle(), Some(42));
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        assert!(coord.prepare_next_batch_with_uniforms(&limits, &mut backend).unwrap().is_none());
        assert!(!coord.has_queued());
        assert_eq!(backend.runtime.nvdrv_syncpoint_read_max(0).unwrap(), 0);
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
