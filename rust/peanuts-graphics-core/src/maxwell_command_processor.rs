//! Transactional bridge from bounded FIFO_DMA packets to Rust-owned Maxwell
//! per-subchannel draw and render state.
//!
//! This joins the existing packet decoder, B197 method-state decoder and raw
//! render-state capture without claiming that unknown GPU methods or shader
//! launch registers are interpreted. All three layers consume the same decoded
//! method-write sequence; semantic errors roll back both state snapshots.

use crate::maxwell_b_state_core::{
    apply_one as apply_b_state_write, MaxwellBStateCore, APPLY_CLASS_BINDING,
    APPLY_RECOGNIZED, APPLY_UNHANDLED,
};
use crate::maxwell_pushbuffer::{
    decode_pushbuffer_into, DecodeError, DecodeFailure, MaxwellMethodWrite,
    MAX_PUSHBUFFER_WORDS, PACKET_IMMEDIATE, PACKET_INCREMENTING,
};
use crate::maxwell_render_state::{
    apply_batch as apply_render_state_batch, CaptureError,
    MaxwellRenderStateCaptureReport, MaxwellRenderStateCaptureState,
    MAX_RENDER_STATE_WRITES,
};

/// Bounds temporary decoded method storage to a small, predictable amount per
/// guest submission (normally <= 512 KiB for the current C ABI representation).
pub const MAXIMUM_COMMAND_WRITES_PER_SUBMISSION: usize = 65_536;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellCommandProcessorError {
    PushbufferDecode(DecodeFailure),
    AllocationFailure,
    InvalidBStateWrite(i32),
    UnexpectedBStateStatus(i32),
    RenderStateCapture(CaptureError),
    CounterOverflow,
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

pub struct MaxwellCommandBatch {
    writes: Vec<MaxwellMethodWrite>,
    report: MaxwellCommandProcessorReport,
}

impl MaxwellCommandBatch {
    pub fn writes(&self) -> &[MaxwellMethodWrite] { &self.writes }
    pub const fn report(&self) -> MaxwellCommandProcessorReport { self.report }
}

/// Owns both state views and their cumulative counters. State is committed only
/// after every B197 method and the full render-state batch have been accepted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellCommandProcessorState {
    b_state: MaxwellBStateCore,
    render_state: MaxwellRenderStateCaptureState,
    committed_batches: u64,
    total_packets: u64,
    total_method_writes: u64,
}

impl MaxwellCommandProcessorState {
    pub const fn new() -> Self {
        Self {
            b_state: MaxwellBStateCore { subchannels: [crate::maxwell_b_state_core::MaxwellBSubchannelState {
                objectClass: 0, index: crate::maxwell_b_state_core::IndexBufferState {
                    address: 0, limitAddress: 0, elementSize: crate::maxwell_b_state_core::IndexElementSize::UInt8,
                    addressValid: false, limitValid: false, sizeValid: false,
                    addressUpperValid: false, addressLowerValid: false,
                    limitUpperValid: false, limitLowerValid: false,
                },
                vertexArrays: [crate::maxwell_b_state_core::VertexStreamState {
                    address: 0, limitAddress: 0, stride: 0, divisor: 0, enabled: false,
                    formatValid: false, addressValid: false, limitValid: false,
                    divisorValid: false, perInstance: false, perInstanceValid: false,
                    addressUpperValid: false, addressLowerValid: false,
                    limitUpperValid: false, limitLowerValid: false,
                }; 16],
                attributes: [crate::maxwell_b_state_core::VertexAttributeState {
                    bufferId: 0, componentFormat: 0, numericType: 0, offset: 0,
                    active: false, swapRedBlue: false, valid: false,
                }; 32],
                drawArraysFirst: 0, drawElementsFirst: 0, vertexBeginValue: 0,
                drawArraysFirstValid: false, drawElementsFirstValid: false, vertexBeginValid: false,
            }; 8] },
            render_state: MaxwellRenderStateCaptureState {
                subchannels: [crate::maxwell_render_state::MaxwellRenderStateSnapshot {
                    object_class: 0, reserved: 0,
                    color_targets: [crate::maxwell_render_state::RawColorTargetState::default(); 8],
                    viewport_transforms: [crate::maxwell_render_state::RawViewportTransformState::default(); 16],
                    viewport_clips: [crate::maxwell_render_state::RawViewportClipState::default(); 16],
                    window_clips: [crate::maxwell_render_state::RawWindowClipState::default(); 8],
                    scissors: [crate::maxwell_render_state::RawScissorState::default(); 16],
                    viewport_z_clip: crate::maxwell_render_state::RawMethodValue { raw: 0, valid: 0 },
                    viewport_pixel: crate::maxwell_render_state::RawMethodValue { raw: 0, valid: 0 },
                    viewport_scale_offset: crate::maxwell_render_state::RawMethodValue { raw: 0, valid: 0 },
                    viewport_clip_control: crate::maxwell_render_state::RawMethodValue { raw: 0, valid: 0 },
                }; 8],
                write_count: 0,
            },
            committed_batches: 0,
            total_packets: 0,
            total_method_writes: 0,
        }
    }

    /// Decode one FIFO_DMA pushbuffer and apply every method write to both
    /// state views. The decoded writes are returned for later GPU-method stages.
    pub fn process_pushbuffer(
        &mut self,
        words: &[u32],
    ) -> Result<MaxwellCommandBatch, MaxwellCommandProcessorError> {
        if words.len() > MAX_PUSHBUFFER_WORDS {
            return Err(MaxwellCommandProcessorError::PushbufferDecode(DecodeFailure {
                error: DecodeError::InputLimitExceeded,
                packets: 0,
            }));
        }
        let capacity = words.len().min(MAXIMUM_COMMAND_WRITES_PER_SUBMISSION);
        let mut writes = Vec::new();
        writes.try_reserve_exact(capacity)
            .map_err(|_| MaxwellCommandProcessorError::AllocationFailure)?;
        writes.resize(capacity, MaxwellMethodWrite::default());

        let decode = decode_pushbuffer_into(
            words,
            MAXIMUM_COMMAND_WRITES_PER_SUBMISSION,
            &mut writes,
        ).map_err(MaxwellCommandProcessorError::PushbufferDecode)?;
        writes.truncate(decode.writes);
        let report = self.commit_decoded_writes(&writes, decode.packets)?;
        Ok(MaxwellCommandBatch { writes, report })
    }

    fn commit_decoded_writes(
        &mut self,
        writes: &[MaxwellMethodWrite],
        packets: usize,
    ) -> Result<MaxwellCommandProcessorReport, MaxwellCommandProcessorError> {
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

        // Apply to local candidates first: neither state view can become partially
        // updated if one method has an invalid B197 enum or render capture fails.
        let mut next_b_state = self.b_state;
        let mut b_class_bindings = 0u64;
        let mut b_recognized = 0u64;
        let mut b_unhandled = 0u64;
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
        }

        let mut next_render_state = self.render_state;
        let render_report: MaxwellRenderStateCaptureReport =
            apply_render_state_batch(&mut next_render_state, writes, MAXIMUM_COMMAND_WRITES_PER_SUBMISSION)
                .map_err(|(error, _partial)| MaxwellCommandProcessorError::RenderStateCapture(error))?;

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
        self.committed_batches = next_batches;
        self.total_packets = next_packets;
        self.total_method_writes = next_writes;
        Ok(report)
    }

    pub const fn b_state(&self) -> &MaxwellBStateCore {
        // const references permit read-only inspection without exposing mutation.
        &self.b_state
    }

    pub const fn render_state(&self) -> &MaxwellRenderStateCaptureState {
        &self.render_state
    }

    pub const fn committed_batches(&self) -> u64 { self.committed_batches }
    pub const fn total_packets(&self) -> u64 { self.total_packets }
    pub const fn total_method_writes(&self) -> u64 { self.total_method_writes }

    pub fn clear(&mut self) {
        *self = Self::new();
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
    match state.process_pushbuffer(&words) {
        Ok(batch) => {
            let b = state.b_state();
            let render = state.render_state();
            batch.writes().len() == 2
                && batch.report().packets == 2
                && batch.report().method_writes == 2
                && batch.report().b_state_class_bindings == 1
                && batch.report().b_state_unhandled_writes == 1
                && batch.report().render_state_class_bindings == 1
                && batch.report().render_state_recognized_writes == 1
                && b.subchannels[0].objectClass == crate::maxwell_b_state_core::MAXWELL_B197_CLASS_ID
                && render.subchannels[0].object_class == crate::maxwell_render_state::MAXWELL_B197_CLASS_ID
                && render.subchannels[0].color_targets[0].width.raw == width_value
                && render.subchannels[0].color_targets[0].width.valid == 1
                && state.committed_batches() == 1
                && state.total_packets() == 2
                && state.total_method_writes() == 2
        }
        Err(_) => false,
    }
}
