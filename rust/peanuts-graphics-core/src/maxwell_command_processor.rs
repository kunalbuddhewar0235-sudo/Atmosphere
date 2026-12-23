//! Transactional bridge from bounded FIFO_DMA packets to Rust-owned Maxwell
//! per-subchannel draw and render state.
//!
//! This joins the existing packet decoder, B197 method-state decoder and raw
//! render-state capture without claiming that unknown GPU methods or shader
//! launch registers are interpreted. All three layers consume the same decoded
//! method-write sequence; semantic errors roll back both state snapshots.
//! A bounded per-process scratch vector is reused across submissions.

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

/// Borrowed view of the just-decoded writes. The borrow prevents the owning
/// process from reusing its scratch storage until the downstream method stage
/// has consumed this batch.
pub struct MaxwellCommandBatch<'a> {
    writes: &'a [MaxwellMethodWrite],
    report: MaxwellCommandProcessorReport,
}

impl MaxwellCommandBatch<'_> {
    pub fn writes(&self) -> &[MaxwellMethodWrite] { self.writes }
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
        if words.len() > MAX_PUSHBUFFER_WORDS {
            return Err(MaxwellCommandProcessorError::PushbufferDecode(DecodeFailure {
                error: DecodeError::InputLimitExceeded,
                packets: 0,
            }));
        }
        let capacity = words.len().min(MAXIMUM_COMMAND_WRITES_PER_SUBMISSION);
        self.scratch_writes.clear();
        self.scratch_writes.try_reserve_exact(capacity)
            .map_err(|_| MaxwellCommandProcessorError::AllocationFailure)?;
        self.scratch_writes.resize(capacity, MaxwellMethodWrite::default());

        let decode = decode_pushbuffer_into(
            words,
            MAXIMUM_COMMAND_WRITES_PER_SUBMISSION,
            &mut self.scratch_writes,
        ).map_err(MaxwellCommandProcessorError::PushbufferDecode)?;
        self.scratch_writes.truncate(decode.writes);
        let report = self.commit_decoded_writes(decode.packets)?;
        Ok(MaxwellCommandBatch {
            writes: &self.scratch_writes,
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

    pub const fn b_state(&self) -> &MaxwellBStateCore { &self.b_state }
    pub const fn render_state(&self) -> &MaxwellRenderStateCaptureState { &self.render_state }
    pub const fn committed_batches(&self) -> u64 { self.committed_batches }
    pub const fn total_packets(&self) -> u64 { self.total_packets }
    pub const fn total_method_writes(&self) -> u64 { self.total_method_writes }
    pub fn scratch_capacity(&self) -> usize { self.scratch_writes.capacity() }

    pub fn clear(&mut self) {
        self.b_state = MaxwellBStateCore::default();
        self.render_state = MaxwellRenderStateCaptureState::default();
        self.scratch_writes.clear();
        self.committed_batches = 0;
        self.total_packets = 0;
        self.total_method_writes = 0;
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


#[cfg(test)]
mod tests {
    use super::*;

    fn valid_b197_width_pushbuffer() -> [u32; 3] {
        let class_header = (PACKET_INCREMENTING << 29) | (1 << 16);
        let width_value = 0x1234u32;
        let width_header =
            (PACKET_IMMEDIATE << 29) | (width_value << 16) | (0x0808 >> 2);
        [class_header, 0xb197, width_header]
    }

    #[test]
    fn pushbuffer_commit_is_repeatable_and_reuses_bounded_scratch() {
        let mut state = MaxwellCommandProcessorState::new();
        let words = valid_b197_width_pushbuffer();

        let first = state.process_pushbuffer(&words).unwrap();
        assert_eq!(first.writes().len(), 2);
        assert_eq!(first.report().method_writes, 2);
        drop(first);
        let capacity = state.scratch_capacity();
        assert!(capacity <= MAXIMUM_COMMAND_WRITES_PER_SUBMISSION);

        let second = state.process_pushbuffer(&words).unwrap();
        assert_eq!(second.writes().len(), 2);
        assert_eq!(second.report().packets, 2);
        drop(second);

        assert_eq!(state.committed_batches(), 2);
        assert_eq!(state.total_packets(), 4);
        assert_eq!(state.total_method_writes(), 4);
        assert_eq!(state.scratch_capacity(), capacity);
        assert_eq!(
            state.render_state().subchannels[0].color_targets[0].width.raw,
            0x1234
        );
    }

    #[test]
    fn oversized_pushbuffer_is_rejected_without_committing_state() {
        let mut state = MaxwellCommandProcessorState::new();
        let oversized = vec![0u32; MAX_PUSHBUFFER_WORDS + 1];

        assert_eq!(
            state.process_pushbuffer(&oversized).err(),
            Some(MaxwellCommandProcessorError::PushbufferDecode(DecodeFailure {
                error: DecodeError::InputLimitExceeded,
                packets: 0,
            }))
        );
        assert_eq!(state.committed_batches(), 0);
        assert_eq!(state.total_packets(), 0);
        assert_eq!(state.total_method_writes(), 0);
        assert_eq!(state.scratch_capacity(), 0);
    }

    #[test]
    fn production_abi_self_check_covers_packet_to_state_path() {
        assert!(abi_self_check());
    }
}
