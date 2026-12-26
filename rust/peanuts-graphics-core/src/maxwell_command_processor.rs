#![allow(clippy::items_after_test_module)] // Keep focused subsystem regression modules beside the state and ABI they verify.

//! Transactional bridge from bounded FIFO_DMA packets to Rust-owned Maxwell
//! per-subchannel draw and render state.
//!
//! This joins the existing packet decoder, B197 method-state decoder and raw
//! render-state capture without claiming that unknown GPU methods or shader
//! launch registers are interpreted. All three layers consume the same decoded
//! method-write sequence; semantic errors roll back both state snapshots.
//! A bounded per-process scratch vector is reused across submissions.

use crate::maxwell_b_state_core::{
    apply_one as apply_b_state_write, IndexBufferState, MaxwellBStateCore,
    VertexAttributeState, VertexStreamState, APPLY_CLASS_BINDING, APPLY_RECOGNIZED,
    APPLY_UNHANDLED,
};
use crate::maxwell_draw_validation::{validate_guest_draw, MaxwellDrawValidationInput};
use crate::maxwell_render_state::MaxwellRenderStateSnapshot;
use crate::maxwell_pipeline_state::{
    apply_one as apply_pipeline_state_write, MaxwellPipelineStateError,
    MaxwellSubchannelPipelineState,
};
use crate::maxwell_vertex_format::{map_topology, BackendTopology};
use crate::maxwell_shader_state::{
    apply_one as apply_shader_state_write, MaxwellShaderStateCapture,
    MaxwellShaderSubchannelState,
    APPLY_RECOGNIZED as SHADER_RECOGNIZED, APPLY_UNHANDLED as SHADER_UNHANDLED,
};
use crate::maxwell_texture_state::{
    apply_one as apply_texture_state_write, MaxwellTextureStateCapture,
    MaxwellTextureSubchannelState, APPLY_RECOGNIZED as TEXTURE_RECOGNIZED,
    APPLY_UNHANDLED as TEXTURE_UNHANDLED,
};
use crate::maxwell_render_state::{
    apply_target_one as apply_render_target_write, MaxwellRenderTargetCaptureState,
    MaxwellRenderTargetState,
};
use crate::maxwell_pushbuffer::{
    decode_pushbuffer_into, DecodeError, DecodeFailure, MaxwellMethodWrite,
    MAX_PUSHBUFFER_WORDS, PACKET_IMMEDIATE, PACKET_INCREMENTING,
};
use crate::maxwell_render_state::{
    apply_one as apply_render_state_write, CaptureError,
    MaxwellRenderStateCaptureReport, MaxwellRenderStateCaptureState,
    MAX_RENDER_STATE_WRITES,
};

/// Bounds temporary decoded method storage to a small, predictable amount per
/// guest submission (normally <= 512 KiB for the current C ABI representation).
pub const MAXIMUM_COMMAND_WRITES_PER_SUBMISSION: usize = 65_536;
pub const MAXIMUM_DRAW_EVENTS_PER_SUBMISSION: usize = 4_096;

const METHOD_DRAW_ARRAYS_COUNT: u16 = 0x0d78;
const METHOD_DRAW_ELEMENTS_COUNT: u16 = 0x17e0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellCommandProcessorError {
    PushbufferDecode(DecodeFailure),
    AllocationFailure,
    InvalidBStateWrite(i32),
    UnexpectedBStateStatus(i32),
    RenderStateCapture(CaptureError),
    CounterOverflow,
    DrawValidation(i32),
    DrawEventLimitExceeded,
    DrawEventAllocationFailure,
    UnsupportedTopology(u32),
    InvalidShaderState(i32),
    InvalidTextureState(i32),
    InvalidRenderTargetState(i32),
    InvalidPipelineState(MaxwellPipelineStateError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellDrawKind {
    Arrays,
    Indexed,
}

/// Immutable, validated snapshot of a B197 draw trigger. It deliberately
/// retains raw vertex/index register state and render state: downstream Vulkan
/// translation must still reject unsupported formats, bindings and targets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellDrawEvent {
    pub subchannel: u8,
    pub kind: MaxwellDrawKind,
    pub raw_topology: u8,
    pub first: u32,
    pub count: u32,
    pub topology: BackendTopology,
    pub instance_subsequent: u32,
    pub index: IndexBufferState,
    pub vertex_streams: [VertexStreamState; 16],
    pub vertex_attributes: [VertexAttributeState; 32],
    pub render_state: MaxwellRenderStateSnapshot,
    pub render_target_state: MaxwellRenderTargetState,
    pub shader_state: MaxwellShaderSubchannelState,
    pub texture_state: MaxwellTextureSubchannelState,
    pub pipeline_state: MaxwellSubchannelPipelineState,
}

impl MaxwellDrawEvent {
    pub const fn indexed(&self) -> bool {
        matches!(self.kind, MaxwellDrawKind::Indexed)
    }
}

#[allow(clippy::too_many_arguments)] // Draw capture combines snapshots from each independently owned Maxwell state bank.
fn capture_draw_event(
    write: MaxwellMethodWrite,
    b_state: &MaxwellBStateCore,
    render_state: &MaxwellRenderStateCaptureState,
    shader_state: &MaxwellShaderStateCapture,
    texture_state: &MaxwellTextureStateCapture,
    render_target_state: &MaxwellRenderTargetCaptureState,
    pipeline_state: &[MaxwellSubchannelPipelineState; 8],
    current_draw_count: usize,
) -> Result<Option<MaxwellDrawEvent>, MaxwellCommandProcessorError> {
    let kind = match write.method {
        METHOD_DRAW_ARRAYS_COUNT => MaxwellDrawKind::Arrays,
        METHOD_DRAW_ELEMENTS_COUNT => MaxwellDrawKind::Indexed,
        _ => return Ok(None),
    };
    let subchannel = usize::from(write.subchannel);
    let Some(state) = b_state.subchannels.get(subchannel) else {
        return Err(MaxwellCommandProcessorError::DrawValidation(
            crate::maxwell_draw_validation::DRAW_VALIDATION_INVALID_POINTER,
        ));
    };
    if state.objectClass != crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID {
        return Ok(None);
    }
    if current_draw_count >= MAXIMUM_DRAW_EVENTS_PER_SUBMISSION {
        return Err(MaxwellCommandProcessorError::DrawEventLimitExceeded);
    }
    let indexed = matches!(kind, MaxwellDrawKind::Indexed);
    let first = if indexed { state.drawElementsFirst } else { state.drawArraysFirst };
    let first_valid = if indexed { state.drawElementsFirstValid } else { state.drawArraysFirstValid };
    let input = MaxwellDrawValidationInput {
        indexed: u8::from(indexed),
        first_valid: u8::from(first_valid),
        vertex_begin_valid: u8::from(state.vertexBeginValid),
        index_address_valid: u8::from(state.index.addressValid),
        index_limit_valid: u8::from(state.index.limitValid),
        index_size_valid: u8::from(state.index.sizeValid),
        index_element_size: state.index.elementSize as u8,
        first,
        count: write.value,
        vertex_begin_value: state.vertexBeginValue,
        draw_count: current_draw_count as u32,
        max_draw_count: MAXIMUM_DRAW_EVENTS_PER_SUBMISSION as u32,
        index_address: state.index.address,
        index_limit_address: state.index.limitAddress,
        ..MaxwellDrawValidationInput::default()
    };
    let validated = validate_guest_draw(&input)
        .map_err(MaxwellCommandProcessorError::DrawValidation)?;
    if validated.topology > u32::from(u8::MAX) {
        return Err(MaxwellCommandProcessorError::UnsupportedTopology(validated.topology));
    }
    let topology = map_topology(validated.topology as u8);
    if topology == BackendTopology::Unsupported {
        return Err(MaxwellCommandProcessorError::UnsupportedTopology(
            validated.topology,
        ));
    }

    let render = render_state.subchannels.get(subchannel)
        .copied()
        .unwrap_or_default();
    Ok(Some(MaxwellDrawEvent {
        subchannel: write.subchannel,
        kind,
        raw_topology: validated.topology as u8,
        first,
        count: write.value,
        topology,
        instance_subsequent: validated.instance_subsequent,
        index: state.index,
        vertex_streams: state.vertexArrays,
        vertex_attributes: state.attributes,
        render_state: render,
        render_target_state: render_target_state.subchannels[subchannel],
        shader_state: shader_state.subchannels[subchannel],
        texture_state: texture_state.subchannels[subchannel],
        pipeline_state: pipeline_state[subchannel],
    }))
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellCommandProcessorReport {
    pub packets: u64,
    pub method_writes: u64,
    pub b_state_class_bindings: u64,
    pub b_state_recognized_writes: u64,
    pub b_state_unhandled_writes: u64,
    pub render_state_class_bindings: u64,
    pub render_state_recognized_writes: u64,
}

/// Borrowed view of the just-decoded writes. The borrow prevents the owning
/// process from reusing its scratch storage until the downstream method stage
/// has consumed this batch.
pub struct MaxwellCommandBatch<'a> {
    writes: &'a [MaxwellMethodWrite],
    draws: &'a [MaxwellDrawEvent],
    report: MaxwellCommandProcessorReport,
}

impl MaxwellCommandBatch<'_> {
    pub fn writes(&self) -> &[MaxwellMethodWrite] { self.writes }
    pub fn draws(&self) -> &[MaxwellDrawEvent] { self.draws }
    pub const fn report(&self) -> MaxwellCommandProcessorReport { self.report }
}

/// Owns both state views and one reusable, bounded decoded-write buffer. State
/// is committed only after every B197 method and the complete render-state
/// batch have been accepted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MaxwellCommandProcessorState {
    b_state: MaxwellBStateCore,
    render_state: MaxwellRenderStateCaptureState,
    scratch_writes: Vec<MaxwellMethodWrite>,
    draw_events: Vec<MaxwellDrawEvent>,
    shader_state: MaxwellShaderStateCapture,
    texture_state: MaxwellTextureStateCapture,
    render_target_state: MaxwellRenderTargetCaptureState,
    pipeline_state: [MaxwellSubchannelPipelineState; 8],
    committed_batches: u64,
    total_packets: u64,
    total_method_writes: u64,
}

impl MaxwellCommandProcessorState {
    pub fn new() -> Self { Self::default() }

    /// Decode one FIFO_DMA pushbuffer and apply every method write to both
    /// state views. Reuses this process's scratch capacity across submissions.
    pub fn process_pushbuffer(
        &mut self,
        words: &[u32],
    ) -> Result<MaxwellCommandBatch<'_>, MaxwellCommandProcessorError> {
        self.process_pushbuffer_segments(&[words])
    }

    /// Process a complete GPFIFO submission containing multiple pushbuffer
    /// entries. Every segment is validated and decoded first, then both
    /// process-owned method-state views are committed once for the entire
    /// submission. A malformed later entry cannot leave earlier state applied.
    pub fn process_pushbuffer_segments<'a>(
        &'a mut self,
        segments: &[&[u32]],
    ) -> Result<MaxwellCommandBatch<'a>, MaxwellCommandProcessorError> {
        let mut total_words = 0usize;
        for segment in segments {
            total_words = total_words.checked_add(segment.len())
                .ok_or(MaxwellCommandProcessorError::PushbufferDecode(DecodeFailure {
                    error: DecodeError::InputLimitExceeded,
                    packets: 0,
                }))?;
            if total_words > MAX_PUSHBUFFER_WORDS {
                return Err(MaxwellCommandProcessorError::PushbufferDecode(DecodeFailure {
                    error: DecodeError::InputLimitExceeded,
                    packets: 0,
                }));
            }
        }

        let capacity = total_words.min(MAXIMUM_COMMAND_WRITES_PER_SUBMISSION);
        self.scratch_writes.clear();
        self.scratch_writes.try_reserve_exact(capacity)
            .map_err(|_| MaxwellCommandProcessorError::AllocationFailure)?;
        self.scratch_writes.resize(capacity, MaxwellMethodWrite::default());

        let mut writes = 0usize;
        let mut packets = 0usize;
        for segment in segments {
            let remaining = MAXIMUM_COMMAND_WRITES_PER_SUBMISSION.saturating_sub(writes);
            let tail = self.scratch_writes.get_mut(writes..)
                .ok_or(MaxwellCommandProcessorError::PushbufferDecode(DecodeFailure {
                    error: DecodeError::OutputBufferTooSmall,
                    packets,
                }))?;
            let decode = decode_pushbuffer_into(segment, remaining, tail)
                .map_err(|mut failure| {
                    failure.packets = failure.packets.saturating_add(packets);
                    MaxwellCommandProcessorError::PushbufferDecode(failure)
                })?;
            writes = writes.checked_add(decode.writes)
                .ok_or(MaxwellCommandProcessorError::PushbufferDecode(DecodeFailure {
                    error: DecodeError::WriteLimitExceeded,
                    packets,
                }))?;
            packets = packets.checked_add(decode.packets)
                .ok_or(MaxwellCommandProcessorError::PushbufferDecode(DecodeFailure {
                    error: DecodeError::InputLimitExceeded,
                    packets,
                }))?;
        }

        self.scratch_writes.truncate(writes);
        let draw_start = self.draw_events.len();
        let report = self.commit_decoded_writes(packets)?;
        Ok(MaxwellCommandBatch {
            writes: &self.scratch_writes,
            draws: &self.draw_events[draw_start..],
            report,
        })
    }

    fn commit_decoded_writes(
        &mut self,
        packets: usize,
    ) -> Result<MaxwellCommandProcessorReport, MaxwellCommandProcessorError> {
        let writes = self.scratch_writes.as_slice();
        if writes.len() > MAXIMUM_COMMAND_WRITES_PER_SUBMISSION
            || writes.len() > MAX_RENDER_STATE_WRITES
        {
            return Err(MaxwellCommandProcessorError::PushbufferDecode(DecodeFailure {
                error: DecodeError::WriteLimitExceeded,
                packets,
            }));
        }
        let next_batches = self.committed_batches.checked_add(1)
            .ok_or(MaxwellCommandProcessorError::CounterOverflow)?;
        let next_packets = self.total_packets.checked_add(packets as u64)
            .ok_or(MaxwellCommandProcessorError::CounterOverflow)?;
        let next_writes = self.total_method_writes.checked_add(writes.len() as u64)
            .ok_or(MaxwellCommandProcessorError::CounterOverflow)?;

        // Apply both state views in guest command order to local candidates.
        // Capture draw state at the exact trigger point, rather than attaching
        // the final state of a whole GPFIFO batch to every draw in that batch.
        // Any malformed method/draw drops all candidates and emits no events.
        let mut next_b_state = self.b_state;
        let mut next_render_state = self.render_state;
        let mut next_shader_state = self.shader_state;
        let mut next_texture_state = self.texture_state;
        let mut next_render_target_state = self.render_target_state;
        let mut next_pipeline_state = self.pipeline_state;
        let mut render_report = MaxwellRenderStateCaptureReport::default();
        let mut b_class_bindings = 0u64;
        let mut b_recognized = 0u64;
        let mut b_unhandled = 0u64;
        let potential_draws = writes.iter().filter(|write| {
            matches!(write.method, METHOD_DRAW_ARRAYS_COUNT | METHOD_DRAW_ELEMENTS_COUNT)
        }).count().min(MAXIMUM_DRAW_EVENTS_PER_SUBMISSION);
        let mut next_draw_events = Vec::new();
        let pending_capacity = self.draw_events.len()
            .checked_add(potential_draws)
            .ok_or(MaxwellCommandProcessorError::DrawEventAllocationFailure)?;
        next_draw_events.try_reserve(pending_capacity.min(MAXIMUM_DRAW_EVENTS_PER_SUBMISSION))
            .map_err(|_| MaxwellCommandProcessorError::DrawEventAllocationFailure)?;
        next_draw_events.extend_from_slice(&self.draw_events);

        for write in writes {
            let status = apply_b_state_write(
                &mut next_b_state, write.subchannel, write.method, write.value,
            );
            match status {
                APPLY_CLASS_BINDING => b_class_bindings += 1,
                APPLY_RECOGNIZED => b_recognized += 1,
                APPLY_UNHANDLED => b_unhandled += 1,
                value if value < 0 => {
                    return Err(MaxwellCommandProcessorError::InvalidBStateWrite(value));
                }
                value => return Err(MaxwellCommandProcessorError::UnexpectedBStateStatus(value)),
            }

            if next_b_state.subchannels[usize::from(write.subchannel)].objectClass
                == crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID
            {
                match apply_texture_state_write(
                    &mut next_texture_state,
                    write.subchannel,
                    write.method,
                    write.value,
                ) {
                    TEXTURE_RECOGNIZED | TEXTURE_UNHANDLED => {}
                    value => return Err(MaxwellCommandProcessorError::InvalidTextureState(value)),
                }
                match apply_shader_state_write(
                    &mut next_shader_state,
                    write.subchannel,
                    write.method,
                    write.value,
                ) {
                    SHADER_RECOGNIZED | SHADER_UNHANDLED => {}
                    value => return Err(MaxwellCommandProcessorError::InvalidShaderState(value)),
                }
                apply_pipeline_state_write(
                    &mut next_pipeline_state[usize::from(write.subchannel)],
                    write.method,
                    write.value,
                ).map_err(MaxwellCommandProcessorError::InvalidPipelineState)?;
            }

            let object_class = next_b_state.subchannels[usize::from(write.subchannel)].objectClass;
            match apply_render_target_write(&mut next_render_target_state, *write, object_class) {
                Ok(_) => {}
                Err(error) => return Err(MaxwellCommandProcessorError::InvalidRenderTargetState(error as i32)),
            }

            let one = apply_render_state_write(&mut next_render_state, *write)
                .map_err(MaxwellCommandProcessorError::RenderStateCapture)?;
            render_report.writes = render_report.writes.checked_add(one.writes)
                .ok_or(MaxwellCommandProcessorError::CounterOverflow)?;
            render_report.class_bindings = render_report.class_bindings.checked_add(one.class_bindings)
                .ok_or(MaxwellCommandProcessorError::CounterOverflow)?;
            render_report.recognized_render_writes = render_report.recognized_render_writes
                .checked_add(one.recognized_render_writes)
                .ok_or(MaxwellCommandProcessorError::CounterOverflow)?;

            if matches!(write.method, METHOD_DRAW_ARRAYS_COUNT | METHOD_DRAW_ELEMENTS_COUNT) {
                if let Some(event) = capture_draw_event(
                    *write,
                    &next_b_state,
                    &next_render_state,
                    &next_shader_state,
                    &next_texture_state,
                    &next_render_target_state,
                    &next_pipeline_state,
                    next_draw_events.len(),
                )? {
                    next_draw_events.push(event);
                }
            }
        }
        render_report.ok = 1;

        let report = MaxwellCommandProcessorReport {
            packets: packets as u64,
            method_writes: writes.len() as u64,
            b_state_class_bindings: b_class_bindings,
            b_state_recognized_writes: b_recognized,
            b_state_unhandled_writes: b_unhandled,
            render_state_class_bindings: render_report.class_bindings,
            render_state_recognized_writes: render_report.recognized_render_writes,
        };

        // Single commit point after all validation/decoding has succeeded.
        self.b_state = next_b_state;
        self.render_state = next_render_state;
        self.shader_state = next_shader_state;
        self.texture_state = next_texture_state;
        self.render_target_state = next_render_target_state;
        self.pipeline_state = next_pipeline_state;
        self.draw_events = next_draw_events;
        self.committed_batches = next_batches;
        self.total_packets = next_packets;
        self.total_method_writes = next_writes;
        Ok(report)
    }

    pub const fn b_state(&self) -> &MaxwellBStateCore { &self.b_state }
    pub const fn render_state(&self) -> &MaxwellRenderStateCaptureState { &self.render_state }
    /// All validated draws waiting for downstream GPU consumption.
    pub fn draw_events(&self) -> &[MaxwellDrawEvent] { &self.draw_events }

    /// Transfer pending draw snapshots to the Vulkan integration layer.
    /// The register state remains committed; only already-consumed one-shot
    /// draw events are removed.
    pub fn take_draw_events(&mut self) -> Vec<MaxwellDrawEvent> {
        core::mem::take(&mut self.draw_events)
    }
    pub const fn shader_state(&self) -> &MaxwellShaderStateCapture { &self.shader_state }
    pub const fn texture_state(&self) -> &MaxwellTextureStateCapture { &self.texture_state }
    pub const fn render_target_state(&self) -> &MaxwellRenderTargetCaptureState { &self.render_target_state }
    pub const fn pipeline_state(&self) -> &[MaxwellSubchannelPipelineState; 8] { &self.pipeline_state }
    pub const fn committed_batches(&self) -> u64 { self.committed_batches }
    pub const fn total_packets(&self) -> u64 { self.total_packets }
    pub const fn total_method_writes(&self) -> u64 { self.total_method_writes }
    pub fn scratch_capacity(&self) -> usize { self.scratch_writes.capacity() }

    pub fn clear(&mut self) {
        self.b_state = MaxwellBStateCore::default();
        self.render_state = MaxwellRenderStateCaptureState::default();
        self.scratch_writes.clear();
        self.draw_events.clear();
        self.shader_state = MaxwellShaderStateCapture::default();
        self.texture_state = MaxwellTextureStateCapture::default();
        self.render_target_state = MaxwellRenderTargetCaptureState::default();
        self.pipeline_state = [MaxwellSubchannelPipelineState::default(); 8];
        self.committed_batches = 0;
        self.total_packets = 0;
        self.total_method_writes = 0;
    }
}

#[cfg(test)]
mod draw_event_tests {
    use super::*;

    fn write(method: u16, value: u32) -> MaxwellMethodWrite {
        MaxwellMethodWrite { subchannel: 0, method, value }
    }

    #[test]
    fn draw_events_capture_render_state_at_each_guest_trigger() {
        let mut processor = MaxwellCommandProcessorState::new();
        processor.scratch_writes = vec![
            write(0x0000, crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID as u32),
            write(0x1608, 0x12),    // shader program region IOVA high
            write(0x160c, 0x10000),  // shader program region IOVA low
            write(0x2000, 1),        // VertexA enabled, stage ID 0
            write(0x2004, 0x1000),   // VertexA program offset
            write(0x200c, 32),       // VertexA GPR allocation
            write(0x1618, 4),       // triangle-list primitive
            write(0x0808, 640),     // color target 0 width before first draw
            write(0x0d74, 0),       // array first
            write(0x0d78, 3),       // first draw
            write(0x2004, 0x2000),   // program changed between draws
            write(0x0808, 800),     // render state changed between draws
            write(0x0d74, 3),
            write(0x0d78, 6),       // second draw
        ];

        let report = processor.commit_decoded_writes(14).unwrap();
        assert_eq!(report.method_writes, 14);
        assert_eq!(processor.draw_events.len(), 2);
        let first = processor.draw_events[0];
        let second = processor.draw_events[1];

        assert_eq!(first.kind, MaxwellDrawKind::Arrays);
        assert_eq!((first.first, first.count), (0, 3));
        assert_eq!(first.topology, BackendTopology::TriangleList);
        assert_eq!(first.render_state.color_targets[0].width.raw, 640);
        assert_eq!(second.kind, MaxwellDrawKind::Arrays);
        assert_eq!((second.first, second.count), (3, 6));
        assert_eq!(second.render_state.color_targets[0].width.raw, 800);
        assert_eq!(first.shader_state.stages[0].program_gpu_va(first.shader_state.program_region), Some(0x12_0001_1000));
        assert_eq!(second.shader_state.stages[0].program_gpu_va(second.shader_state.program_region), Some(0x12_0001_2000));
        assert_eq!(first.shader_state.stages[0].num_registers, 32);
        assert_eq!(processor.shader_state.subchannels[0].stages[0].offset, 0x2000);
        assert_eq!(processor.render_state.subchannels[0].color_targets[0].width.raw, 800);
    }

    #[test]
    fn pending_draw_events_survive_later_submissions_until_consumed() {
        let mut processor = MaxwellCommandProcessorState::new();
        processor.scratch_writes = vec![
            write(0x0000, crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID as u32),
            write(0x1618, 4),
            write(0x0d74, 0),
            write(0x0d78, 3),
        ];
        processor.commit_decoded_writes(4).unwrap();
        assert_eq!(processor.draw_events().len(), 1);

        processor.scratch_writes = vec![
            write(0x0d74, 3),
            write(0x0d78, 6),
        ];
        processor.commit_decoded_writes(2).unwrap();
        assert_eq!(processor.draw_events().len(), 2);

        let consumed = processor.take_draw_events();
        assert_eq!(consumed.len(), 2);
        assert_eq!(processor.draw_events().len(), 0);
        assert_eq!(processor.b_state.subchannels[0].drawArraysFirst, 3);
    }

    #[test]
    fn captures_b197_pipeline_state_at_the_draw_trigger() {
        let mut processor = MaxwellCommandProcessorState::new();
        processor.scratch_writes = vec![
            write(0x0000, crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID as u32),
            write(crate::maxwell_pipeline_state::METHOD_SET_DEPTH_TEST, 1),
            write(crate::maxwell_pipeline_state::METHOD_SET_DEPTH_WRITE, 1),
            write(crate::maxwell_pipeline_state::METHOD_SET_DEPTH_FUNC, 0x203),
            write(0x1618, 4),
            write(0x0d74, 0),
            write(0x0d78, 3),
        ];
        processor.commit_decoded_writes(7).unwrap();
        let state = processor.draw_events()[0].pipeline_state;
        assert_eq!(state.to_vk_depth_state().unwrap(), Some(
            crate::maxwell_vulkan_graphics_pipeline::GraphicsPipelineDepthState {
                depth_test_enable: true,
                depth_write_enable: true,
                compare_op: ash::vk::CompareOp::LESS_OR_EQUAL,
            }
        ));
    }

    #[test]
    fn captures_b197_raster_and_blend_state_per_draw_trigger() {
        use crate::maxwell_pipeline_state::{
            METHOD_OGL_SET_CULL, METHOD_OGL_SET_CULL_FACE, METHOD_OGL_SET_FRONT_FACE,
            METHOD_SET_BLEND_BASE, METHOD_SET_BLEND_COLOR_OP,
            METHOD_SET_BLEND_COLOR_SOURCE_COEFF, METHOD_SET_BLEND_COLOR_DEST_COEFF,
        };

        let mut processor = MaxwellCommandProcessorState::new();
        processor.scratch_writes = vec![
            write(0x0000, crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID as u32),
            write(METHOD_OGL_SET_CULL, 1),
            write(METHOD_OGL_SET_FRONT_FACE, 0x0900),
            write(METHOD_OGL_SET_CULL_FACE, 0x0405),
            write(METHOD_SET_BLEND_BASE, 1),
            write(METHOD_SET_BLEND_COLOR_OP, 0x8006),
            write(METHOD_SET_BLEND_COLOR_SOURCE_COEFF, 0x4302),
            write(METHOD_SET_BLEND_COLOR_DEST_COEFF, 0x4303),
            write(0x1618, 4),
            write(0x0d74, 0),
            write(0x0d78, 3),
            // Change the raster state after the first draw. The first draw
            // must retain its immutable snapshot rather than seeing live state.
            write(METHOD_OGL_SET_CULL, 0),
            write(METHOD_SET_BLEND_BASE, 0),
            write(0x0d74, 3),
            write(0x0d78, 3),
        ];

        processor.commit_decoded_writes(15).unwrap();
        assert_eq!(processor.draw_events().len(), 2);

        let first = processor.draw_events()[0]
            .pipeline_state.to_vk_raster_state(1).unwrap();
        assert_eq!(first.cull_mode, ash::vk::CullModeFlags::BACK);
        assert_eq!(first.front_face, ash::vk::FrontFace::CLOCKWISE);
        assert!(first.color_attachments[0].blend_enable);
        assert_eq!(first.color_attachments[0].color_blend_op, ash::vk::BlendOp::ADD);
        assert_eq!(
            first.color_attachments[0].src_color_blend_factor,
            ash::vk::BlendFactor::SRC_ALPHA,
        );
        assert_eq!(
            first.color_attachments[0].dst_color_blend_factor,
            ash::vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        );

        let second = processor.draw_events()[1]
            .pipeline_state.to_vk_raster_state(1).unwrap();
        assert_eq!(second.cull_mode, ash::vk::CullModeFlags::NONE);
        assert!(!second.color_attachments[0].blend_enable);
        // The first snapshot is still immutable after the second draw.
        assert_eq!(first.cull_mode, ash::vk::CullModeFlags::BACK);
        assert!(first.color_attachments[0].blend_enable);
    }

    #[test]
    fn invalid_b197_pipeline_method_rolls_back_pipeline_and_draw_state() {
        let mut processor = MaxwellCommandProcessorState::new();
        let before = processor.pipeline_state;
        processor.scratch_writes = vec![
            write(0x0000, crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID as u32),
            write(crate::maxwell_pipeline_state::METHOD_SET_DEPTH_TEST, 1),
            write(crate::maxwell_pipeline_state::METHOD_SET_DEPTH_FUNC, 0x999),
        ];
        assert!(matches!(
            processor.commit_decoded_writes(3),
            Err(MaxwellCommandProcessorError::InvalidPipelineState(
                crate::maxwell_pipeline_state::MaxwellPipelineStateError::InvalidDepthFunc(0x999)
            ))
        ));
        assert_eq!(processor.pipeline_state, before);
        assert!(processor.draw_events.is_empty());
        assert_eq!(processor.committed_batches(), 0);
    }

    #[test]
    fn invalid_indexed_draw_rolls_back_all_command_and_render_state() {
        let mut processor = MaxwellCommandProcessorState::new();
        let before_b = processor.b_state;
        let before_render = processor.render_state;
        processor.scratch_writes = vec![
            write(0x0000, crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID as u32),
            write(0x1618, 4),
            write(0x17dc, 0),
            write(0x17e0, 3),
        ];

        assert!(matches!(
            processor.commit_decoded_writes(4),
            Err(MaxwellCommandProcessorError::DrawValidation(
                crate::maxwell_draw_validation::DRAW_VALIDATION_INCOMPLETE_INDEX_BUFFER
            ))
        ));
        assert_eq!(processor.b_state, before_b);
        assert_eq!(processor.render_state, before_render);
        assert!(processor.draw_events.is_empty());
        assert_eq!(processor.committed_batches, 0);
    }
}

/// Included in the graphics-core startup ABI check. Exercises packet-to-state
/// wiring without fabricating or interpreting any unsupported Maxwell method.
pub fn abi_self_check() -> bool {
    let mut state = MaxwellCommandProcessorState::default();
    let class_header = (PACKET_INCREMENTING << 29) | (1 << 16);
    let width_value = 0x1234u32;
    let width_header = (PACKET_IMMEDIATE << 29) | (width_value << 16) | (0x0808 >> 2);
    let words = [class_header, 0xb197, width_header];
    let (write_count, report) = match state.process_pushbuffer(&words) {
        Ok(batch) => (batch.writes().len(), batch.report()),
        Err(_) => return false,
    };
    let b = state.b_state();
    let render = state.render_state();
    write_count == 2
        && report.packets == 2
        && report.method_writes == 2
        && report.b_state_class_bindings == 1
        && report.b_state_unhandled_writes == 1
        && report.render_state_class_bindings == 1
        && report.render_state_recognized_writes == 1
        && b.subchannels[0].objectClass == crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID
        && render.subchannels[0].object_class == crate::maxwell_render_state::MAXWELL_B197_CLASS_ID
        && render.subchannels[0].color_targets[0].width.raw == width_value
        && render.subchannels[0].color_targets[0].width.valid == 1
        && state.committed_batches() == 1
        && state.total_packets() == 2
        && state.total_method_writes() == 2
}
