//! Horizon `audren:u` (`IAudioRendererManager` / `IAudioRenderer`) service state.
//!
//! Command IDs, revision tags, limits, and struct layouts are verified directly
//! against public ISC-licensed `switchbrew/libnx/nx/source/services/audren.c`
//! and `nx/include/switch/services/audren.h`.
//!
//! Android AAudio output is attached through `AudrenAudioSink`; when no host
//! audio sink is attached, `RequestUpdate` validates headers honestly without
//! fabricating rendered PCM output or voice sample counters.

use crate::horizon_fsp::horizon_result;

pub const AUDREN_MODULE: u32 = 153;
pub const RESULT_AUDREN_INVALID_INPUT: u64 = horizon_result(AUDREN_MODULE, 1);

// Verified libnx `audren.c` command IDs.
pub const AUDREN_MGR_CMD_OPEN_AUDIO_RENDERER: u32 = 0;
pub const AUDREN_MGR_CMD_GET_WORK_BUFFER_SIZE: u32 = 1;

pub const AUDREN_CMD_GET_STATE: u32 = 3;
pub const AUDREN_CMD_REQUEST_UPDATE_OLD: u32 = 4;
pub const AUDREN_CMD_START: u32 = 5;
pub const AUDREN_CMD_STOP: u32 = 6;
pub const AUDREN_CMD_QUERY_SYSTEM_EVENT: u32 = 7;
pub const AUDREN_CMD_SET_RENDERING_TIME_LIMIT: u32 = 8;
pub const AUDREN_CMD_REQUEST_UPDATE_AUTO: u32 = 10;

pub const AUDREN_STATE_STARTED: u32 = 0;
pub const AUDREN_STATE_STOPPED: u32 = 1;

pub const AUDREN_REVISION_1: u32 = 0x3156_4552; // "REV1"
pub const AUDREN_REVISION_6: u32 = 0x3656_4552; // "REV6"
pub const AUDREN_PARAMETER_BYTES: usize = 52; // 13 u32-aligned fields (audren.c)
pub const AUDREN_UPDATE_HEADER_BYTES: usize = 0x40; // 16 * u32

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioRendererParameter {
    pub sample_rate: u32,
    pub sample_count: u32,
    pub mix_buffer_count: u32,
    pub submix_count: u32,
    pub voice_count: u32,
    pub sink_count: u32,
    pub effect_count: u32,
    pub splitter_count: u32,
    pub revision: u32,
}

impl AudioRendererParameter {
    pub fn parse(raw: &[u8]) -> Result<Self, u64> {
        if raw.len() < AUDREN_PARAMETER_BYTES {
            return Err(RESULT_AUDREN_INVALID_INPUT);
        }
        let u32_at = |o: usize| u32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
        let p = Self {
            sample_rate: u32_at(0),
            sample_count: u32_at(4),
            mix_buffer_count: u32_at(8),
            submix_count: u32_at(12),
            voice_count: u32_at(16),
            sink_count: u32_at(20),
            effect_count: u32_at(24),
            splitter_count: u32_at(36),
            revision: u32_at(48),
        };
        if !(p.sample_rate == 32_000 || p.sample_rate == 48_000)
            || p.sample_count == 0
            || p.mix_buffer_count == 0
            || p.mix_buffer_count > 256
            || p.submix_count > 255
            || p.voice_count == 0
            || p.voice_count > 1024
            || p.sink_count == 0
            || p.sink_count > 256
            || p.effect_count > 256
            || p.revision < AUDREN_REVISION_1
            || p.revision > AUDREN_REVISION_6
        {
            return Err(RESULT_AUDREN_INVALID_INPUT);
        }
        Ok(p)
    }

    /// Deterministic page-aligned work-buffer estimate matching `audren.c`.
    pub fn work_buffer_size(&self) -> u64 {
        let base = 0x1000u64
            + u64::from(self.mix_buffer_count) * u64::from(self.sample_count) * 4
            + u64::from(self.submix_count) * 0x400
            + u64::from(self.voice_count) * 0x400
            + u64::from(self.sink_count) * 0x200
            + u64::from(self.effect_count) * 0x400
            + u64::from(self.splitter_count) * 0x200;
        (base + 0xFFF) & !0xFFF
    }
}

/// Optional host audio output sink (Android AAudio binds here in follow-up).
pub trait AudrenAudioSink: Send {
    fn sample_rate(&self) -> u32;
    #[allow(clippy::result_unit_err)] // The output sink ABI intentionally reports only submitted/failed.
    fn submit_pcm_i16_stereo(&mut self, samples: &[i16]) -> Result<(), ()>;
}

use crate::audren_mixer::AudrenMixer;
use crate::guest_memory::GuestMemory;

pub struct AudrenServiceState {
    pub active_param: Option<AudioRendererParameter>,
    pub work_buffer_size: u64,
    pub running: bool,
    pub rendering_time_limit_percent: i32,
    pub system_event: Option<(u32, u32)>,
    pub update_count: u64,
    pub mixer: AudrenMixer,
    audio_sink: Option<Box<dyn AudrenAudioSink>>,
}

impl Default for AudrenServiceState {
    fn default() -> Self {
        Self::new()
    }
}

impl AudrenServiceState {
    pub fn new() -> Self {
        Self {
            active_param: None,
            work_buffer_size: 0,
            running: false,
            rendering_time_limit_percent: 100,
            system_event: None,
            update_count: 0,
            mixer: AudrenMixer::new(),
            audio_sink: None,
        }
    }

    pub fn attach_audio_sink(&mut self, sink: Box<dyn AudrenAudioSink>) {
        self.audio_sink = Some(sink);
    }

    pub fn detach_audio_sink(&mut self) {
        self.audio_sink = None;
    }

    pub fn open_renderer(
        &mut self,
        param: AudioRendererParameter,
        supplied_work_buffer_size: u64,
    ) -> Result<(), u64> {
        let required = param.work_buffer_size();
        if supplied_work_buffer_size < required {
            return Err(RESULT_AUDREN_INVALID_INPUT);
        }
        self.active_param = Some(param);
        self.work_buffer_size = supplied_work_buffer_size;
        self.running = false;
        self.update_count = 0;
        self.mixer.reset();
        Ok(())
    }

    pub fn state(&self) -> u32 {
        if self.running {
            AUDREN_STATE_STARTED
        } else {
            AUDREN_STATE_STOPPED
        }
    }

    /// Validate an `AudioRendererUpdateDataHeader` without guest memory access.
    pub fn process_request_update(&mut self, input: &[u8], out_len: usize) -> Result<Vec<u8>, u64> {
        self.process_request_update_with_memory(input, out_len, None)
    }

    /// Validate an `AudioRendererUpdateDataHeader`, mix real guest voices from
    /// `memory` when `running`, and submit stereo `i16` frames to any attached
    /// `AudrenAudioSink` (Android AAudio).
    pub fn process_request_update_with_memory(
        &mut self,
        input: &[u8],
        out_len: usize,
        memory: Option<&GuestMemory>,
    ) -> Result<Vec<u8>, u64> {
        if input.len() < AUDREN_UPDATE_HEADER_BYTES || out_len < AUDREN_UPDATE_HEADER_BYTES {
            return Err(RESULT_AUDREN_INVALID_INPUT);
        }
        let u32_at = |o: usize| u32::from_le_bytes(input[o..o + 4].try_into().unwrap());
        let revision = u32_at(0);
        let total_sz = u32_at(60) as usize;
        if revision < AUDREN_REVISION_1 || revision > AUDREN_REVISION_6 || total_sz > input.len() {
            return Err(RESULT_AUDREN_INVALID_INPUT);
        }
        self.update_count = self.update_count.saturating_add(1);
        let sink_ref = self
            .audio_sink
            .as_deref_mut()
            .map(|s| s as &mut dyn AudrenAudioSink);
        self.mixer
            .process_update(self.active_param, self.running, input, out_len, memory, sink_ref)
    }
}

pub const fn abi_self_check() -> bool {
    AUDREN_PARAMETER_BYTES == 52
        && AUDREN_UPDATE_HEADER_BYTES == 0x40
        && AUDREN_CMD_REQUEST_UPDATE_AUTO == 10
        && AUDREN_CMD_QUERY_SYSTEM_EVENT == 7
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_audren_params_and_update_header() {
        let mut raw = [0u8; AUDREN_PARAMETER_BYTES];
        raw[0..4].copy_from_slice(&48_000u32.to_le_bytes());
        raw[4..8].copy_from_slice(&240u32.to_le_bytes());
        raw[8..12].copy_from_slice(&24u32.to_le_bytes());
        raw[16..20].copy_from_slice(&16u32.to_le_bytes());
        raw[20..24].copy_from_slice(&1u32.to_le_bytes());
        raw[48..52].copy_from_slice(&AUDREN_REVISION_1.to_le_bytes());
        let p = AudioRendererParameter::parse(&raw).unwrap();
        let req_sz = p.work_buffer_size();
        assert_eq!(req_sz & 0xFFF, 0);

        let mut st = AudrenServiceState::new();
        assert_eq!(st.open_renderer(p, req_sz - 1), Err(RESULT_AUDREN_INVALID_INPUT));
        st.open_renderer(p, req_sz).unwrap();
        assert_eq!(st.state(), AUDREN_STATE_STOPPED);
        st.running = true;
        assert_eq!(st.state(), AUDREN_STATE_STARTED);

        let mut in_hdr = [0u8; AUDREN_UPDATE_HEADER_BYTES];
        in_hdr[0..4].copy_from_slice(&AUDREN_REVISION_1.to_le_bytes());
        in_hdr[60..64].copy_from_slice(&(AUDREN_UPDATE_HEADER_BYTES as u32).to_le_bytes());
        let out_hdr = st
            .process_request_update(&in_hdr, AUDREN_UPDATE_HEADER_BYTES)
            .unwrap();
        assert_eq!(&out_hdr[0..4], &AUDREN_REVISION_1.to_le_bytes());
        assert_eq!(st.update_count, 1);
    }
}
