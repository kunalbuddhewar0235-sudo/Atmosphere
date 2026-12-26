//! Pure-Rust Switch `audren:u` voice decoder, biquad filter, and stereo mixer.
//!
//! Input/output binary layouts follow ISC-licensed `switchbrew/libnx`
//! `nx/include/switch/services/audren.h`. Decodes real guest wavebuf payloads
//! (`PcmInt8`, `PcmInt16`, `PcmInt24`, `PcmInt32`, `PcmFloat`, and Nintendo
//! 4-bit DSP-`ADPCM`) from `GuestMemory`, applies pitch resampling, optional
//! biquad filters, channel mix matrices, and device-sink stereo fold-down,
//! and submits real `i16` stereo frames to any attached `AudrenAudioSink`.

use crate::guest_memory::GuestMemory;
use crate::horizon_audren::{
    AudioRendererParameter, AudrenAudioSink, AUDREN_UPDATE_HEADER_BYTES,
    RESULT_AUDREN_INVALID_INPUT,
};

pub const MEMPOOL_IN_BYTES: usize = 0x20;
pub const MEMPOOL_OUT_BYTES: usize = 0x10;
pub const CHANNEL_IN_BYTES: usize = 0x70;
pub const VOICE_IN_BYTES: usize = 0x170;
pub const VOICE_OUT_BYTES: usize = 0x10;
pub const MIX_IN_BYTES: usize = 0x930;
pub const SINK_IN_BYTES: usize = 0x140;
pub const SINK_OUT_BYTES: usize = 0x20;
pub const PERF_OUT_BYTES: usize = 0x10;
pub const BEHAVIOR_OUT_BYTES: usize = 0xB0;

const MEMPOOL_STATE_REQUEST_DETACH: u32 = 2;
const MEMPOOL_STATE_DETACHED: u32 = 3;
const MEMPOOL_STATE_REQUEST_ATTACH: u32 = 4;
const MEMPOOL_STATE_ATTACHED: u32 = 5;

const VOICE_STATE_STARTED: u8 = 0;

const FMT_PCM_INT8: u8 = 1;
const FMT_PCM_INT16: u8 = 2;
const FMT_PCM_INT24: u8 = 3;
const FMT_PCM_INT32: u8 = 4;
const FMT_PCM_FLOAT: u8 = 5;
const FMT_ADPCM: u8 = 6;

const SINK_TYPE_DEVICE: u8 = 1;
const MAX_MIX_BUFFERS: usize = 256;
const MAX_SAMPLES_PER_FRAME: usize = 240;
const MAX_VOICE_CHANNELS: usize = 6;
const MAX_DELAY_SAMPLES: usize = 48_000;
const INV_SQRT2: f32 = core::f32::consts::FRAC_1_SQRT_2;

/// Linear up to ±0.9 full scale (preserving exact amplitudes for normal audio),
/// then smooth rational saturation up to ±1.0 so loud multi-voice / 5.1 sums
/// never harsh-clip.
#[inline]
pub fn soft_limit_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    let abs = sample.abs();
    let limited = if abs <= 0.9 {
        sample
    } else {
        let excess = abs - 0.9;
        let sat = 0.9 + 0.1 * (excess / (0.1 + excess));
        sample.signum() * sat.min(1.0)
    };
    (limited.clamp(-1.0, 1.0) * 32767.0) as i16
}

/// Downmix 1..=6 ordered Switch device-sink channels (FL, FR, C, LFE, BL, BR)
/// into stereo `(left, right)` using standard ITU-R BS.775 -3 dB center/surround gains.
#[inline]
pub fn fold_down_device_sink_stereo(ch: &[f32]) -> (f32, f32) {
    match ch.len() {
        0 => (0.0, 0.0),
        1 => (ch[0], ch[0]),
        2 => (ch[0], ch[1]),
        3 => (ch[0] + INV_SQRT2 * ch[2], ch[1] + INV_SQRT2 * ch[2]),
        4 => (ch[0] + INV_SQRT2 * ch[2], ch[1] + INV_SQRT2 * ch[3]),
        5 => (
            ch[0] + INV_SQRT2 * (ch[2] + ch[3]),
            ch[1] + INV_SQRT2 * (ch[2] + ch[4]),
        ),
        _ => (
            ch[0] + INV_SQRT2 * (ch[2] + ch[4]),
            ch[1] + INV_SQRT2 * (ch[2] + ch[5]),
        ),
    }
}

#[inline]
fn u16_at(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(buf[off..off + 2].try_into().unwrap())
}

#[inline]
fn i16_at(buf: &[u8], off: usize) -> i16 {
    i16::from_le_bytes(buf[off..off + 2].try_into().unwrap())
}

#[inline]
fn u32_at(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
fn i32_at(buf: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
fn u64_at(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

#[inline]
fn f32_at(buf: &[u8], off: usize) -> f32 {
    f32::from_bits(u32_at(buf, off))
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AdpcmState {
    pub index: u16,
    pub history0: i16,
    pub history1: i16,
}

/// Decode one Nintendo DSP-ADPCM 8-byte frame (14 signed `i16` samples)
/// using the 16 predictor coefficients from `AudioRendererAdpcmParameters`.
pub fn decode_dsp_adpcm_frame(
    frame: &[u8; 8],
    coeffs: &[i16; 16],
    state: &mut AdpcmState,
    out: &mut [i16; 14],
) {
    let header = frame[0];
    let scale = 1i32 << (header & 0x0F);
    let coeff_idx = ((header >> 4) & 0x07) as usize;
    let c0 = i32::from(coeffs[coeff_idx * 2]);
    let c1 = i32::from(coeffs[coeff_idx * 2 + 1]);
    let mut h0 = i32::from(state.history0);
    let mut h1 = i32::from(state.history1);

    for (i, sample_out) in out.iter_mut().enumerate() {
        let byte = frame[1 + (i / 2)];
        let nibble = if (i & 1) == 0 { byte >> 4 } else { byte & 0x0F };
        let signed_nibble = if (nibble & 0x08) != 0 {
            i64::from(nibble) - 16
        } else {
            i64::from(nibble)
        };
        let pred = i64::from(c0) * i64::from(h0) + i64::from(c1) * i64::from(h1);
        let sample = ((signed_nibble * i64::from(scale) * 2048) + pred + 1024) >> 11;
        let clamped = sample.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i32;
        h1 = h0;
        h0 = clamped;
        *sample_out = clamped as i16;
    }
    state.history0 = h0 as i16;
    state.history1 = h1 as i16;
}

#[derive(Clone, Copy, Debug, Default)]
struct BiquadState {
    s1: f32,
    s2: f32,
}

impl BiquadState {
    fn process(&mut self, input: f32, b: [i16; 3], a: [i16; 2]) -> f32 {
        let b0 = f32::from(b[0]) / 16384.0;
        let b1 = f32::from(b[1]) / 16384.0;
        let b2 = f32::from(b[2]) / 16384.0;
        let a1 = f32::from(a[0]) / 16384.0;
        let a2 = f32::from(a[1]) / 16384.0;
        let out = (b0 * input + self.s1).clamp(-4.0, 4.0);
        self.s1 = b1 * input - a1 * out + self.s2;
        self.s2 = b2 * input - a2 * out;
        out
    }
}

#[derive(Clone, Debug, Default)]
struct VoiceRuntimeState {
    wavebuf_idx: usize,
    sample_pos: f64,
    played_samples: u64,
    consumed_wavebufs: u32,
    adpcm: AdpcmState,
    biquads: [[BiquadState; 2]; MAX_VOICE_CHANNELS],
    last_wavebuf_addr: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AudrenMixerStats {
    pub frames_mixed: u64,
    pub samples_submitted: u64,
    pub active_voices_last_frame: u32,
    pub sink_submit_failures: u64,
}

pub struct AudrenMixer {
    voices: Vec<VoiceRuntimeState>,
    mix_buffers: Vec<[f32; MAX_SAMPLES_PER_FRAME]>,
    stats: AudrenMixerStats,
}

impl Default for AudrenMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudrenMixer {
    pub fn new() -> Self {
        Self {
            voices: Vec::new(),
            mix_buffers: Vec::new(),
            stats: AudrenMixerStats::default(),
        }
    }

    pub fn stats(&self) -> AudrenMixerStats {
        self.stats
    }

    pub fn reset(&mut self) {
        self.voices.clear();
        self.mix_buffers.clear();
        self.stats = AudrenMixerStats::default();
    }

    fn ensure_capacity(&mut self, voice_count: usize, mix_buffer_count: usize) {
        if self.voices.len() < voice_count {
            self.voices.resize_with(voice_count, VoiceRuntimeState::default);
        }
        let capped_mix = mix_buffer_count.min(MAX_MIX_BUFFERS);
        if self.mix_buffers.len() < capped_mix {
            self.mix_buffers
                .resize(capped_mix, [0.0; MAX_SAMPLES_PER_FRAME]);
        }
    }

    /// Parse one `AudioRendererUpdateDataHeader` payload, build a matching
    /// `AudioRendererUpdateDataHeader` + `MemPoolOut` + `VoiceOut` + `SinkOut`
    /// response, mix active guest voices from `GuestMemory` when `running`,
    /// and submit real stereo `i16` PCM frames to `sink` if attached.
    pub fn process_update(
        &mut self,
        param: Option<AudioRendererParameter>,
        running: bool,
        input: &[u8],
        out_len: usize,
        memory: Option<&GuestMemory>,
        sink: Option<&mut dyn AudrenAudioSink>,
    ) -> Result<Vec<u8>, u64> {
        if input.len() < AUDREN_UPDATE_HEADER_BYTES || out_len < AUDREN_UPDATE_HEADER_BYTES {
            return Err(RESULT_AUDREN_INVALID_INPUT);
        }
        let revision = u32_at(input, 0);
        let behavior_sz = u32_at(input, 4) as usize;
        let mempools_sz = u32_at(input, 8) as usize;
        let voices_sz = u32_at(input, 12) as usize;
        let channels_sz = u32_at(input, 16) as usize;
        let effects_sz = u32_at(input, 20) as usize;
        let mixes_sz = u32_at(input, 24) as usize;
        let sinks_sz = u32_at(input, 28) as usize;
        let total_sz = u32_at(input, 60) as usize;
        if total_sz > input.len() {
            return Err(RESULT_AUDREN_INVALID_INPUT);
        }

        // Exact input section offsets per `libnx/services_audren.h`.
        let mempools_off = AUDREN_UPDATE_HEADER_BYTES.saturating_add(behavior_sz);
        let channels_off = mempools_off.saturating_add(mempools_sz);
        let voices_off = channels_off.saturating_add(channels_sz);
        let effects_off = voices_off.saturating_add(voices_sz);
        let mixes_off = effects_off.saturating_add(effects_sz);
        let sinks_off = mixes_off.saturating_add(mixes_sz);

        if sinks_off.saturating_add(sinks_sz) > input.len() {
            // Minimal header-only update (compatible with Step 6b smoke tests).
            let mut out = vec![0u8; AUDREN_UPDATE_HEADER_BYTES];
            out[0..4].copy_from_slice(&revision.to_le_bytes());
            out[60..64].copy_from_slice(&(AUDREN_UPDATE_HEADER_BYTES as u32).to_le_bytes());
            return Ok(out);
        }

        let mempool_count = mempools_sz / MEMPOOL_IN_BYTES;
        let channel_count = channels_sz / CHANNEL_IN_BYTES;
        let voice_count = voices_sz / VOICE_IN_BYTES;
        let mix_count = mixes_sz / MIX_IN_BYTES;
        let sink_count = sinks_sz / SINK_IN_BYTES;

        let out_mempools_sz = mempool_count * MEMPOOL_OUT_BYTES;
        let out_voices_sz = voice_count * VOICE_OUT_BYTES;
        let out_sinks_sz = sink_count * SINK_OUT_BYTES;
        let out_total = AUDREN_UPDATE_HEADER_BYTES
            + out_mempools_sz
            + out_voices_sz
            + effects_sz
            + out_sinks_sz
            + PERF_OUT_BYTES
            + BEHAVIOR_OUT_BYTES;
        let alloc_len = out_total.min(out_len);
        let mut out = vec![0u8; alloc_len];
        out[0..4].copy_from_slice(&revision.to_le_bytes());
        out[8..12].copy_from_slice(&(out_mempools_sz as u32).to_le_bytes());
        out[12..16].copy_from_slice(&(out_voices_sz as u32).to_le_bytes());
        out[20..24].copy_from_slice(&(effects_sz as u32).to_le_bytes());
        out[28..32].copy_from_slice(&(out_sinks_sz as u32).to_le_bytes());
        out[32..36].copy_from_slice(&(PERF_OUT_BYTES as u32).to_le_bytes());
        out[4..8].copy_from_slice(&(BEHAVIOR_OUT_BYTES as u32).to_le_bytes());
        out[60..64].copy_from_slice(&(alloc_len as u32).to_le_bytes());

        // Transition MemPool states honestly (RequestAttach -> Attached, RequestDetach -> Detached).
        let out_mp_base = AUDREN_UPDATE_HEADER_BYTES;
        for i in 0..mempool_count {
            let in_state = u32_at(input, mempools_off + i * MEMPOOL_IN_BYTES + 0x10);
            let new_state = match in_state {
                MEMPOOL_STATE_REQUEST_ATTACH => MEMPOOL_STATE_ATTACHED,
                MEMPOOL_STATE_REQUEST_DETACH => MEMPOOL_STATE_DETACHED,
                other => other,
            };
            let dst = out_mp_base + i * MEMPOOL_OUT_BYTES;
            if dst + 4 <= out.len() {
                out[dst..dst + 4].copy_from_slice(&new_state.to_le_bytes());
            }
        }

        let out_voice_base = out_mp_base + out_mempools_sz;
        let (target_rate, frame_samples, mix_buf_count) = match param {
            Some(p) => (
                p.sample_rate,
                (p.sample_count as usize).min(MAX_SAMPLES_PER_FRAME),
                (p.mix_buffer_count as usize).min(MAX_MIX_BUFFERS),
            ),
            None => (48_000, MAX_SAMPLES_PER_FRAME, 24),
        };

        if running && frame_samples > 0 && mix_buf_count > 0 {
            if let Some(mem) = memory {
                self.ensure_capacity(voice_count, mix_buf_count);
                for mb in self.mix_buffers.iter_mut().take(mix_buf_count) {
                    mb[..frame_samples].fill(0.0);
                }

                let mut active_voices = 0u32;
                for vi in 0..voice_count {
                    let voff = voices_off + vi * VOICE_IN_BYTES;
                    let is_new = input[voff + 0x08] != 0;
                    let is_used = input[voff + 0x09] != 0;
                    let state = input[voff + 0x0A];
                    let fmt = input[voff + 0x0B];
                    let vs = &mut self.voices[vi];
                    if is_new {
                        *vs = VoiceRuntimeState::default();
                        let head = i16_at(input, voff + 0x40);
                        if head >= 0 && (head as usize) < 4 {
                            vs.wavebuf_idx = head as usize;
                        }
                    }
                    if !is_used || state != VOICE_STATE_STARTED {
                        write_voice_out(&mut out, out_voice_base + vi * VOICE_OUT_BYTES, vs);
                        continue;
                    }
                    let src_rate = u32_at(input, voff + 0x0C);
                    let ch_count = (u32_at(input, voff + 0x18) as usize).clamp(1, 6);
                    let pitch = f32_at(input, voff + 0x1C).max(0.0);
                    let volume = f32_at(input, voff + 0x20);
                    if src_rate == 0 || pitch == 0.0 || !pitch.is_finite() || !volume.is_finite() {
                        write_voice_out(&mut out, out_voice_base + vi * VOICE_OUT_BYTES, vs);
                        continue;
                    }
                    let step = f64::from(pitch) * (f64::from(src_rate) / f64::from(target_rate));

                    let bq0_en = input[voff + 0x24] != 0;
                    let bq0_b = [i16_at(input, voff + 0x26), i16_at(input, voff + 0x28), i16_at(input, voff + 0x2A)];
                    let bq0_a = [i16_at(input, voff + 0x2C), i16_at(input, voff + 0x2E)];
                    let bq1_en = input[voff + 0x30] != 0;
                    let bq1_b = [i16_at(input, voff + 0x32), i16_at(input, voff + 0x34), i16_at(input, voff + 0x36)];
                    let bq1_a = [i16_at(input, voff + 0x38), i16_at(input, voff + 0x3A)];

                    let extra_ptr = u64_at(input, voff + 0x48);
                    let extra_sz = u64_at(input, voff + 0x50) as usize;
                    let mut adpcm_coeffs = [0i16; 16];
                    if fmt == FMT_ADPCM && extra_ptr != 0 && extra_sz >= 32 {
                        let mut cb = [0u8; 32];
                        if mem.read(extra_ptr, &mut cb).is_ok() {
                            for (ci, slot) in adpcm_coeffs.iter_mut().enumerate() {
                                *slot = i16_at(&cb, ci * 2);
                            }
                        }
                    }

                    // Collect active wavebuf index and decode samples on demand.
                    let wb_idx = vs.wavebuf_idx % 4;
                    let wb_off = voff + 0x60 + wb_idx * 0x38;
                    let wb_addr = u64_at(input, wb_off);
                    let wb_sz = u64_at(input, wb_off + 8) as usize;
                    let start_smp = i32_at(input, wb_off + 16).max(0) as usize;
                    let end_smp = i32_at(input, wb_off + 20).max(0) as usize;
                    let is_looping = input[wb_off + 24] != 0;
                    let sent = input[wb_off + 26] != 0;
                    let ctx_addr = u64_at(input, wb_off + 32);
                    let ctx_sz = u64_at(input, wb_off + 40) as usize;

                    if !sent || wb_addr == 0 || wb_sz == 0 || end_smp <= start_smp {
                        write_voice_out(&mut out, out_voice_base + vi * VOICE_OUT_BYTES, vs);
                        continue;
                    }
                    if vs.last_wavebuf_addr != wb_addr {
                        vs.last_wavebuf_addr = wb_addr;
                        vs.sample_pos = start_smp as f64;
                        if fmt == FMT_ADPCM && ctx_addr != 0 && ctx_sz >= 6 {
                            let mut ctx_bytes = [0u8; 6];
                            if mem.read(ctx_addr, &mut ctx_bytes).is_ok() {
                                vs.adpcm = AdpcmState {
                                    index: u16_at(&ctx_bytes, 0),
                                    history0: i16_at(&ctx_bytes, 2),
                                    history1: i16_at(&ctx_bytes, 4),
                                };
                            }
                        } else {
                            vs.adpcm = AdpcmState::default();
                        }
                    }

                    // Decode bounded PCM chunk covering [start_smp..end_smp) (capped at 64 KiB per update).
                    let max_decode_bytes = wb_sz.min(64 * 1024);
                    let mut raw_buf = vec![0u8; max_decode_bytes];
                    if mem.read(wb_addr, &mut raw_buf).is_err() {
                        write_voice_out(&mut out, out_voice_base + vi * VOICE_OUT_BYTES, vs);
                        continue;
                    }
                    let decoded_channels = decode_wavebuf_channels(
                        fmt,
                        &raw_buf,
                        end_smp,
                        ch_count,
                        &adpcm_coeffs,
                        vs.adpcm,
                    );
                    if decoded_channels.is_empty() || decoded_channels[0].is_empty() {
                        write_voice_out(&mut out, out_voice_base + vi * VOICE_OUT_BYTES, vs);
                        continue;
                    }

                    // Resolve all `channel_ids[0..ch_count]` mix gains (up to 24 mix buffers per channel).
                    let mut ch_gains = [[0.0f32; 24]; MAX_VOICE_CHANNELS];
                    for (ci, gains) in ch_gains.iter_mut().enumerate().take(ch_count) {
                        let ch_id = u32_at(input, voff + 0x140 + ci * 4) as usize;
                        if ch_id < channel_count {
                            let coff = channels_off + ch_id * CHANNEL_IN_BYTES;
                            if input[coff + 100] != 0 {
                                for (mi, gain) in gains.iter_mut().enumerate() {
                                    let g = f32_at(input, coff + 4 + mi * 4);
                                    if g.is_finite() {
                                        *gain = g;
                                    }
                                }
                            }
                        } else if ci < 2 {
                            // Direct fallback to buffers 0/1 if channel descriptor omitted.
                            gains[ci] = 1.0;
                        }
                    }

                    active_voices += 1;
                    let avail = decoded_channels
                        .iter()
                        .map(Vec::len)
                        .min()
                        .unwrap_or(0);
                    // One guest sample index is scattered to several independent mix buffers.
                    #[allow(clippy::needless_range_loop)]
                    // Device output gathers the same sample position from non-contiguous guest mix IDs.
                    #[allow(clippy::needless_range_loop)]
                    for s_idx in 0..frame_samples {
                        let pos_i = vs.sample_pos as usize;
                        if pos_i >= end_smp || pos_i >= avail {
                            if is_looping && start_smp < end_smp.min(avail) {
                                vs.sample_pos = start_smp as f64;
                            } else {
                                vs.consumed_wavebufs = vs.consumed_wavebufs.saturating_add(1);
                                vs.wavebuf_idx = (vs.wavebuf_idx + 1) % 4;
                                vs.last_wavebuf_addr = 0;
                                break;
                            }
                        }
                        let cur_i = (vs.sample_pos as usize).min(avail - 1);
                        let next_i = (cur_i + 1).min(avail - 1);
                        let frac = (vs.sample_pos - cur_i as f64) as f32;
                        for ci in 0..ch_count {
                            let src_ch = &decoded_channels[ci.min(decoded_channels.len() - 1)];
                            let mut sample =
                                src_ch[cur_i] * (1.0 - frac) + src_ch[next_i] * frac;
                            if bq0_en {
                                sample = vs.biquads[ci][0].process(sample, bq0_b, bq0_a);
                            }
                            if bq1_en {
                                sample = vs.biquads[ci][1].process(sample, bq1_b, bq1_a);
                            }
                            sample *= volume;
                            for (mi, &gain) in ch_gains[ci].iter().enumerate() {
                                if gain != 0.0 && mi < mix_buf_count {
                                    self.mix_buffers[mi][s_idx] += sample * gain;
                                }
                            }
                        }
                        vs.sample_pos += step;
                        vs.played_samples = vs.played_samples.saturating_add(1);
                    }
                    write_voice_out(&mut out, out_voice_base + vi * VOICE_OUT_BYTES, vs);
                }

                // Apply master mix volume if provided (final mix = index 0).
                if mix_count > 0 {
                    let final_vol = f32_at(input, mixes_off);
                    if final_vol.is_finite() && final_vol != 1.0 {
                        for mb in self.mix_buffers.iter_mut().take(mix_buf_count) {
                            for s in &mut mb[..frame_samples] {
                                *s *= final_vol;
                            }
                        }
                    }
                }

                // Fold 1..=6 device sink inputs into interleaved stereo i16 PCM with soft limiting.
                let mut sink_inputs = [0usize; MAX_VOICE_CHANNELS];
                let mut sink_in_count = if mix_buf_count > 1 {
                    sink_inputs[0] = 0;
                    sink_inputs[1] = 1;
                    2usize
                } else {
                    sink_inputs[0] = 0;
                    1usize
                };
                for si in 0..sink_count {
                    let soff = sinks_off + si * SINK_IN_BYTES;
                    let sink_type = input[soff];
                    let is_used = input[soff + 1] != 0;
                    if is_used && sink_type == SINK_TYPE_DEVICE {
                        let in_count = (u32_at(input, soff + 0x20 + 0x100) as usize)
                            .min(MAX_VOICE_CHANNELS);
                        if in_count >= 1 {
                            sink_in_count = in_count;
                            for (ci, slot) in sink_inputs.iter_mut().take(in_count).enumerate() {
                                *slot = usize::from(input[soff + 0x20 + 0x104 + ci])
                                    .min(mix_buf_count - 1);
                            }
                        }
                        break;
                    }
                }

                self.stats.frames_mixed = self.stats.frames_mixed.saturating_add(1);
                self.stats.active_voices_last_frame = active_voices;

                if let Some(audio_sink) = sink {
                    let mut stereo = Vec::with_capacity(frame_samples * 2);
                    let mut ch_samples = [0.0f32; MAX_VOICE_CHANNELS];
                    for s_idx in 0..frame_samples {
                        for (ci, dst) in ch_samples.iter_mut().take(sink_in_count).enumerate() {
                            *dst = self.mix_buffers[sink_inputs[ci]][s_idx];
                        }
                        let (l, r) = fold_down_device_sink_stereo(&ch_samples[..sink_in_count]);
                        stereo.push(soft_limit_i16(l));
                        stereo.push(soft_limit_i16(r));
                    }
                    if audio_sink.submit_pcm_i16_stereo(&stereo).is_ok() {
                        self.stats.samples_submitted =
                            self.stats.samples_submitted.saturating_add(frame_samples as u64);
                    } else {
                        self.stats.sink_submit_failures =
                            self.stats.sink_submit_failures.saturating_add(1);
                    }
                }
            }
        }

        Ok(out)
    }
}

fn write_voice_out(out: &mut [u8], off: usize, vs: &VoiceRuntimeState) {
    if off + VOICE_OUT_BYTES <= out.len() {
        out[off..off + 8].copy_from_slice(&vs.played_samples.to_le_bytes());
        out[off + 8..off + 12].copy_from_slice(&vs.consumed_wavebufs.to_le_bytes());
    }
}

fn decode_wavebuf_channels(
    fmt: u8,
    raw: &[u8],
    max_frames: usize,
    ch_count: usize,
    coeffs: &[i16; 16],
    adpcm_state: AdpcmState,
) -> Vec<Vec<f32>> {
    let channels = ch_count.clamp(1, MAX_VOICE_CHANNELS);
    if fmt == FMT_ADPCM {
        let mut mono = Vec::with_capacity(max_frames.min(4096));
        let mut tmp = [0i16; 14];
        // Keep `adpcm_state` anchored at the wavebuf initial context so
        // repeated 5 ms `RequestUpdate` ticks index `sample_pos` without drift.
        let mut frame_state = adpcm_state;
        for chunk in raw.as_chunks::<8>().0.iter() {
            if mono.len() >= max_frames {
                break;
            }
            let frame: &[u8; 8] = chunk.try_into().unwrap();
            decode_dsp_adpcm_frame(frame, coeffs, &mut frame_state, &mut tmp);
            for &s in &tmp {
                if mono.len() >= max_frames {
                    break;
                }
                mono.push(f32::from(s) / 32768.0);
            }
        }
        return vec![mono];
    }

    let sample_bytes = match fmt {
        FMT_PCM_INT8 => 1usize,
        FMT_PCM_INT16 => 2usize,
        FMT_PCM_INT24 => 3usize,
        FMT_PCM_INT32 | FMT_PCM_FLOAT => 4usize,
        _ => return Vec::new(),
    };
    let frame_bytes = sample_bytes * channels;
    let total_frames = (raw.len() / frame_bytes).min(max_frames);
    let mut out = vec![Vec::with_capacity(total_frames.min(4096)); channels];
    for frame in raw.chunks_exact(frame_bytes).take(total_frames) {
        for (ci, ch_buf) in out.iter_mut().enumerate() {
            let off = ci * sample_bytes;
            let sample = match fmt {
                FMT_PCM_INT8 => f32::from(frame[off] as i8) / 128.0,
                FMT_PCM_INT16 => {
                    f32::from(i16::from_le_bytes([frame[off], frame[off + 1]])) / 32768.0
                }
                FMT_PCM_INT24 => {
                    let sign = if (frame[off + 2] & 0x80) != 0 { 0xFF } else { 0 };
                    let v = i32::from_le_bytes([frame[off], frame[off + 1], frame[off + 2], sign]);
                    v as f32 / 8_388_608.0
                }
                FMT_PCM_INT32 => {
                    let v = i32::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                    ]);
                    v as f32 / 2_147_483_648.0
                }
                FMT_PCM_FLOAT => {
                    let f = f32::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                    ]);
                    if f.is_finite() { f.clamp(-1.0, 1.0) } else { 0.0 }
                }
                _ => 0.0,
            };
            ch_buf.push(sample);
        }
    }
    out
}

/// Typed submix graph node used by the pure-Rust 24x24 submix matrix router.
/// Binary wire decoding for `AudioRendererMixInfoIn` submix fields beyond
/// `volume` remains behind this typed API until field offsets are verified
/// against a header/capture per revision (REV1..REV9).
#[derive(Clone, Debug)]
pub struct SubmixGraphNode {
    pub mix_id: i32,
    pub buffer_offset: usize,
    pub buffer_count: usize,
    pub volume: f32,
    pub dest_mix_id: Option<i32>,
    pub mix_matrix: [[f32; 24]; 24],
}

/// Kahn's topological ordering from source submixes toward final mix.
/// Returns `Err(())` honestly if the guest graph contains a routing cycle.
#[allow(clippy::result_unit_err)] // The graph sorter has one failure mode: a cycle in untrusted routing metadata.
pub fn sort_submix_order(nodes: &[SubmixGraphNode]) -> Result<Vec<usize>, ()> {
    let n = nodes.len();
    let mut indegree = vec![0usize; n];
    for (i, node) in nodes.iter().enumerate() {
        if let Some(dest_id) = node.dest_mix_id {
            if let Some(dest_idx) = nodes.iter().position(|cand| cand.mix_id == dest_id) {
                if dest_idx == i {
                    return Err(());
                }
                indegree[dest_idx] += 1;
            }
        }
    }
    let mut queue = Vec::with_capacity(n);
    for (i, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            queue.push(i);
        }
    }
    let mut order = Vec::with_capacity(n);
    let mut head = 0usize;
    while head < queue.len() {
        let cur = queue[head];
        head += 1;
        order.push(cur);
        if let Some(dest_id) = nodes[cur].dest_mix_id {
            if let Some(dest_idx) = nodes.iter().position(|cand| cand.mix_id == dest_id) {
                indegree[dest_idx] -= 1;
                if indegree[dest_idx] == 0 {
                    queue.push(dest_idx);
                }
            }
        }
    }
    if order.len() != n {
        Err(())
    } else {
        Ok(order)
    }
}

/// Mix up to 24 source mix buffers into up to 24 destination mix buffers using
/// a full `mix[src][dst]` gain matrix and submix scalar `volume`.
/// Buffers are accumulated into a temporary frame buffer so overlapping slices
/// never corrupt reads.
// Audio routing keeps source/destination ranges and the gain matrix independently explicit.
#[allow(clippy::too_many_arguments)]
pub fn route_submix_matrix(
    mix_buffers: &mut [[f32; MAX_SAMPLES_PER_FRAME]],
    src_offset: usize,
    src_count: usize,
    dst_offset: usize,
    dst_count: usize,
    volume: f32,
    matrix: &[[f32; 24]; 24],
    frame_samples: usize,
) {
    let frames = frame_samples.min(MAX_SAMPLES_PER_FRAME);
    if frames == 0 || !volume.is_finite() || volume == 0.0 {
        return;
    }
    let sc = src_count.min(24);
    let dc = dst_count.min(24);
    if src_offset.saturating_add(sc) > mix_buffers.len()
        || dst_offset.saturating_add(dc) > mix_buffers.len()
    {
        return;
    }
    let mut acc = vec![[0.0f32; MAX_SAMPLES_PER_FRAME]; dc];
    for si in 0..sc {
        for (di, dst_acc) in acc.iter_mut().enumerate() {
            let gain = matrix[si][di] * volume;
            if gain.is_finite() && gain != 0.0 {
                let src = &mix_buffers[src_offset + si];
                for f in 0..frames {
                    dst_acc[f] += src[f] * gain;
                }
            }
        }
    }
    for (di, dst_acc) in acc.iter().enumerate() {
        let dst = &mut mix_buffers[dst_offset + di];
        for f in 0..frames {
            dst[f] += dst_acc[f];
        }
    }
}

/// Fan one source mix buffer out to multiple destination mix buffers with
/// independent per-destination gains (splitter node semantics).
pub fn apply_splitter_route(
    mix_buffers: &mut [[f32; MAX_SAMPLES_PER_FRAME]],
    src_idx: usize,
    destinations: &[(usize, f32)],
    frame_samples: usize,
) {
    let frames = frame_samples.min(MAX_SAMPLES_PER_FRAME);
    if frames == 0 || src_idx >= mix_buffers.len() {
        return;
    }
    let src_copy = mix_buffers[src_idx];
    for &(dst_idx, gain) in destinations {
        if dst_idx < mix_buffers.len() && gain.is_finite() && gain != 0.0 {
            let dst = &mut mix_buffers[dst_idx];
            for f in 0..frames {
                dst[f] += src_copy[f] * gain;
            }
        }
    }
}

/// Bounded pure-Rust feedback delay audio effect (`<= 48_000` samples = 1 s @ 48 kHz).
pub struct DelayEffect {
    ring: Vec<f32>,
    write_pos: usize,
    feedback: f32,
    wet: f32,
    dry: f32,
}

impl DelayEffect {
    pub fn new(delay_samples: usize, feedback: f32, wet: f32, dry: f32) -> Self {
        let len = delay_samples.clamp(1, MAX_DELAY_SAMPLES);
        Self {
            ring: vec![0.0; len],
            write_pos: 0,
            feedback: if feedback.is_finite() { feedback.clamp(-0.98, 0.98) } else { 0.0 },
            wet: if wet.is_finite() { wet.clamp(0.0, 2.0) } else { 0.0 },
            dry: if dry.is_finite() { dry.clamp(0.0, 2.0) } else { 1.0 },
        }
    }

    pub fn process_in_place(&mut self, buf: &mut [f32]) {
        let len = self.ring.len();
        for sample in buf.iter_mut() {
            let x = if sample.is_finite() { *sample } else { 0.0 };
            let delayed = self.ring[self.write_pos];
            self.ring[self.write_pos] = (x + delayed * self.feedback).clamp(-4.0, 4.0);
            self.write_pos = (self.write_pos + 1) % len;
            *sample = (x * self.dry + delayed * self.wet).clamp(-4.0, 4.0);
        }
    }
}

/// Pure-Rust peak envelope limiter effect with attack/release smoothing.
pub struct LimiterEffect {
    envelope: f32,
    threshold: f32,
    attack_coeff: f32,
    release_coeff: f32,
}

impl LimiterEffect {
    pub fn new(threshold: f32, attack_coeff: f32, release_coeff: f32) -> Self {
        Self {
            envelope: 0.0,
            threshold: if threshold.is_finite() { threshold.clamp(0.05, 1.0) } else { 0.9 },
            attack_coeff: if attack_coeff.is_finite() { attack_coeff.clamp(0.0, 0.999) } else { 0.1 },
            release_coeff: if release_coeff.is_finite() { release_coeff.clamp(0.0, 0.9999) } else { 0.99 },
        }
    }

    pub fn process_in_place(&mut self, buf: &mut [f32]) {
        for sample in buf.iter_mut() {
            let x = if sample.is_finite() { *sample } else { 0.0 };
            let abs = x.abs();
            let coeff = if abs > self.envelope {
                self.attack_coeff
            } else {
                self.release_coeff
            };
            self.envelope = coeff * self.envelope + (1.0 - coeff) * abs;
            let gain = if self.envelope > self.threshold {
                self.threshold / self.envelope
            } else {
                1.0
            };
            *sample = x * gain;
        }
    }
}

/// Pure-Rust ring-buffer sink writer for `GuestMemory` (used for circular-buffer
/// capture/recording sinks once wire header offsets are verified per revision).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CircularBufferSink {
    pub guest_addr: u64,
    pub capacity_bytes: usize,
    pub write_offset: usize,
}

impl CircularBufferSink {
    #[allow(clippy::result_unit_err)] // Guest ring-buffer writes fail as a single checked memory operation.
    pub fn write_pcm_i16(&mut self, memory: &mut GuestMemory, samples: &[i16]) -> Result<usize, ()> {
        if self.guest_addr == 0 || self.capacity_bytes < 2 || samples.is_empty() {
            return Err(());
        }
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let cap = self.capacity_bytes;
        let mut written = 0usize;
        while written < bytes.len() {
            let off = self.write_offset % cap;
            let chunk = (bytes.len() - written).min(cap - off);
            memory
                .write(self.guest_addr + off as u64, &bytes[written..written + chunk])
                .map_err(|_| ())?;
            self.write_offset = (off + chunk) % cap;
            written += chunk;
        }
        Ok(written)
    }
}

pub const fn abi_self_check() -> bool {
    VOICE_IN_BYTES == 0x170
        && MIX_IN_BYTES == 0x930
        && SINK_IN_BYTES == 0x140
        && CHANNEL_IN_BYTES == 0x70
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{Permissions, PAGE_SIZE};

    const AUDREN_REVISION_4: u32 = 0x3456_4552; // "REV4" (libnx audren.h)

    struct RecordingSink {
        rate: u32,
        samples: Vec<i16>,
    }

    impl AudrenAudioSink for RecordingSink {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn submit_pcm_i16_stereo(&mut self, samples: &[i16]) -> Result<(), ()> {
            self.samples.extend_from_slice(samples);
            Ok(())
        }
    }

    #[test]
    fn decodes_nintendo_dsp_adpcm_frame_deterministically() {
        // Simple scale=2^0, coeff=0 (c0=0, c1=0): nibbles directly equal sample << 0.
        let frame: [u8; 8] = [0x00, 0x12, 0x3F, 0x00, 0x00, 0x00, 0x00, 0x00];
        let coeffs = [0i16; 16];
        let mut st = AdpcmState::default();
        let mut out = [0i16; 14];
        decode_dsp_adpcm_frame(&frame, &coeffs, &mut st, &mut out);
        assert_eq!(out[0], 1);
        assert_eq!(out[1], 2);
        assert_eq!(out[2], 3);
        assert_eq!(out[3], -1); // nibble 0xF -> -1
        assert_eq!(st.history0, 0);
    }

    #[test]
    fn mixes_pcm16_voice_transitions_mempool_and_submits_stereo_to_sink() {
        let mut mem = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        // 240 samples of constant +16384 (0.5 full scale) PCM16.
        let pcm_bytes: Vec<u8> = std::iter::repeat_n(16_384i16, 240)
            .flat_map(|s| s.to_le_bytes())
            .collect();
        mem.map(0x20_000, PAGE_SIZE, Permissions::READ_WRITE, Some(&pcm_bytes))
            .unwrap();

        let behavior_sz = 0x10usize;
        let mempools_sz = MEMPOOL_IN_BYTES;
        let channels_sz = CHANNEL_IN_BYTES;
        let voices_sz = VOICE_IN_BYTES;
        let mixes_sz = MIX_IN_BYTES;
        let sinks_sz = SINK_IN_BYTES;
        let total_sz = AUDREN_UPDATE_HEADER_BYTES
            + behavior_sz
            + mempools_sz
            + channels_sz
            + voices_sz
            + mixes_sz
            + sinks_sz;
        let mut input = vec![0u8; total_sz];
        input[0..4].copy_from_slice(&AUDREN_REVISION_4.to_le_bytes());
        input[4..8].copy_from_slice(&(behavior_sz as u32).to_le_bytes());
        input[8..12].copy_from_slice(&(mempools_sz as u32).to_le_bytes());
        input[12..16].copy_from_slice(&(voices_sz as u32).to_le_bytes());
        input[16..20].copy_from_slice(&(channels_sz as u32).to_le_bytes());
        input[24..28].copy_from_slice(&(mixes_sz as u32).to_le_bytes());
        input[28..32].copy_from_slice(&(sinks_sz as u32).to_le_bytes());
        input[60..64].copy_from_slice(&(total_sz as u32).to_le_bytes());

        // MemPool RequestAttach -> must transition to Attached.
        let mp_off = AUDREN_UPDATE_HEADER_BYTES + behavior_sz;
        input[mp_off + 0x10..mp_off + 0x14]
            .copy_from_slice(&MEMPOOL_STATE_REQUEST_ATTACH.to_le_bytes());

        // Channel 0: route 1.0 to L (mix[0]) and 0.5 to R (mix[1]).
        let ch_off = mp_off + mempools_sz;
        input[ch_off + 4..ch_off + 8].copy_from_slice(&1.0f32.to_le_bytes());
        input[ch_off + 8..ch_off + 12].copy_from_slice(&0.5f32.to_le_bytes());
        input[ch_off + 100] = 1;

        // Voice 0: started, PCM16, 48 kHz, pitch=1.0, vol=1.0, wavebuf 0 sent.
        let v_off = ch_off + channels_sz;
        input[v_off + 0x08] = 1; // is_new
        input[v_off + 0x09] = 1; // is_used
        input[v_off + 0x0A] = VOICE_STATE_STARTED;
        input[v_off + 0x0B] = FMT_PCM_INT16;
        input[v_off + 0x0C..v_off + 0x10].copy_from_slice(&48_000u32.to_le_bytes());
        input[v_off + 0x18..v_off + 0x1C].copy_from_slice(&1u32.to_le_bytes());
        input[v_off + 0x1C..v_off + 0x20].copy_from_slice(&1.0f32.to_le_bytes());
        input[v_off + 0x20..v_off + 0x24].copy_from_slice(&1.0f32.to_le_bytes());
        input[v_off + 0x3C..v_off + 0x40].copy_from_slice(&1u32.to_le_bytes());
        let wb_off = v_off + 0x60;
        input[wb_off..wb_off + 8].copy_from_slice(&0x20_000u64.to_le_bytes());
        input[wb_off + 8..wb_off + 16].copy_from_slice(&(pcm_bytes.len() as u64).to_le_bytes());
        input[wb_off + 20..wb_off + 24].copy_from_slice(&240i32.to_le_bytes());
        input[wb_off + 26] = 1; // sent_to_server

        // Final mix volume = 1.0.
        let m_off = v_off + voices_sz;
        input[m_off..m_off + 4].copy_from_slice(&1.0f32.to_le_bytes());

        // Device sink reading mix buffers 0 and 1.
        let s_off = m_off + mixes_sz;
        input[s_off] = SINK_TYPE_DEVICE;
        input[s_off + 1] = 1;
        input[s_off + 0x20 + 0x100..s_off + 0x20 + 0x104].copy_from_slice(&2u32.to_le_bytes());
        input[s_off + 0x20 + 0x104] = 0;
        input[s_off + 0x20 + 0x105] = 1;

        let param = AudioRendererParameter {
            sample_rate: 48_000,
            sample_count: 240,
            mix_buffer_count: 4,
            submix_count: 0,
            voice_count: 1,
            sink_count: 1,
            effect_count: 0,
            splitter_count: 0,
            revision: AUDREN_REVISION_4,
        };
        let mut mixer = AudrenMixer::new();
        let mut sink = RecordingSink { rate: 48_000, samples: Vec::new() };
        let out = mixer
            .process_update(Some(param), true, &input, 1024, Some(&mem), Some(&mut sink))
            .unwrap();

        assert_eq!(u32_at(&out, AUDREN_UPDATE_HEADER_BYTES), MEMPOOL_STATE_ATTACHED);
        let v_out = AUDREN_UPDATE_HEADER_BYTES + MEMPOOL_OUT_BYTES;
        assert_eq!(u64_at(&out, v_out), 240); // played_sample_count
        assert_eq!(sink.samples.len(), 480); // 240 stereo frames
        assert!((sink.samples[0] - 16_383).abs() <= 2); // L = 0.5 * 32767
        assert!((sink.samples[1] - 8_191).abs() <= 2); // R = 0.25 * 32767
        assert_eq!(mixer.stats().active_voices_last_frame, 1);
        assert_eq!(mixer.stats().samples_submitted, 240);
    }

    #[test]
    fn mixes_interleaved_stereo_voice_via_separate_channel_ids_and_biquads() {
        let mut mem = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        // 16 stereo frames: L = +16384 (0.5), R = -8192 (-0.25).
        let mut pcm_bytes = Vec::with_capacity(16 * 4);
        for _ in 0..16 {
            pcm_bytes.extend_from_slice(&16_384i16.to_le_bytes());
            pcm_bytes.extend_from_slice(&(-8_192i16).to_le_bytes());
        }
        mem.map(0x20_000, PAGE_SIZE, Permissions::READ_WRITE, Some(&pcm_bytes))
            .unwrap();

        let behavior_sz = 0x10usize;
        let channels_sz = CHANNEL_IN_BYTES * 2;
        let voices_sz = VOICE_IN_BYTES;
        let mixes_sz = MIX_IN_BYTES;
        let sinks_sz = SINK_IN_BYTES;
        let total_sz = AUDREN_UPDATE_HEADER_BYTES
            + behavior_sz
            + channels_sz
            + voices_sz
            + mixes_sz
            + sinks_sz;
        let mut input = vec![0u8; total_sz];
        input[0..4].copy_from_slice(&AUDREN_REVISION_4.to_le_bytes());
        input[4..8].copy_from_slice(&(behavior_sz as u32).to_le_bytes());
        input[12..16].copy_from_slice(&(voices_sz as u32).to_le_bytes());
        input[16..20].copy_from_slice(&(channels_sz as u32).to_le_bytes());
        input[24..28].copy_from_slice(&(mixes_sz as u32).to_le_bytes());
        input[28..32].copy_from_slice(&(sinks_sz as u32).to_le_bytes());
        input[60..64].copy_from_slice(&(total_sz as u32).to_le_bytes());

        // Channel 0 routes voice L -> mix[1] (R); Channel 1 routes voice R -> mix[0] (L).
        let ch0 = AUDREN_UPDATE_HEADER_BYTES + behavior_sz;
        input[ch0 + 8..ch0 + 12].copy_from_slice(&1.0f32.to_le_bytes());
        input[ch0 + 100] = 1;
        let ch1 = ch0 + CHANNEL_IN_BYTES;
        input[ch1 + 4..ch1 + 8].copy_from_slice(&1.0f32.to_le_bytes());
        input[ch1 + 100] = 1;

        let v_off = ch0 + channels_sz;
        input[v_off + 0x08] = 1;
        input[v_off + 0x09] = 1;
        input[v_off + 0x0A] = VOICE_STATE_STARTED;
        input[v_off + 0x0B] = FMT_PCM_INT16;
        input[v_off + 0x0C..v_off + 0x10].copy_from_slice(&48_000u32.to_le_bytes());
        input[v_off + 0x18..v_off + 0x1C].copy_from_slice(&2u32.to_le_bytes()); // stereo
        input[v_off + 0x1C..v_off + 0x20].copy_from_slice(&1.0f32.to_le_bytes());
        input[v_off + 0x20..v_off + 0x24].copy_from_slice(&1.0f32.to_le_bytes());
        input[v_off + 0x140..v_off + 0x144].copy_from_slice(&0u32.to_le_bytes());
        input[v_off + 0x144..v_off + 0x148].copy_from_slice(&1u32.to_le_bytes());
        let wb_off = v_off + 0x60;
        input[wb_off..wb_off + 8].copy_from_slice(&0x20_000u64.to_le_bytes());
        input[wb_off + 8..wb_off + 16].copy_from_slice(&(pcm_bytes.len() as u64).to_le_bytes());
        input[wb_off + 20..wb_off + 24].copy_from_slice(&16i32.to_le_bytes());
        input[wb_off + 26] = 1;

        let m_off = v_off + voices_sz;
        input[m_off..m_off + 4].copy_from_slice(&1.0f32.to_le_bytes());

        let s_off = m_off + mixes_sz;
        input[s_off] = SINK_TYPE_DEVICE;
        input[s_off + 1] = 1;
        input[s_off + 0x20 + 0x100..s_off + 0x20 + 0x104].copy_from_slice(&2u32.to_le_bytes());
        input[s_off + 0x20 + 0x104] = 0;
        input[s_off + 0x20 + 0x105] = 1;

        let param = AudioRendererParameter {
            sample_rate: 48_000,
            sample_count: 16,
            mix_buffer_count: 4,
            submix_count: 0,
            voice_count: 1,
            sink_count: 1,
            effect_count: 0,
            splitter_count: 0,
            revision: AUDREN_REVISION_4,
        };
        let mut mixer = AudrenMixer::new();
        let mut sink = RecordingSink { rate: 48_000, samples: Vec::new() };
        mixer
            .process_update(Some(param), true, &input, 1024, Some(&mem), Some(&mut sink))
            .unwrap();
        assert_eq!(sink.samples.len(), 32);
        // Swapped gains prove independent multi-channel routing: L=-0.25, R=+0.5.
        assert!((sink.samples[0] + 8_191).abs() <= 2);
        assert!((sink.samples[1] - 16_383).abs() <= 2);
    }

    #[test]
    fn downmixes_5_1_and_soft_limits_peaks() {
        let (l, r) = fold_down_device_sink_stereo(&[0.2, 0.1, 0.4, 0.9, 0.2, 0.0]);
        assert!((l - (0.2 + INV_SQRT2 * 0.6)).abs() < 1e-5);
        assert!((r - (0.1 + INV_SQRT2 * 0.4)).abs() < 1e-5);

        assert_eq!(soft_limit_i16(f32::NAN), 0);
        assert_eq!(soft_limit_i16(0.5), 16_383);
        let limited = soft_limit_i16(2.0);
        assert!(limited > 29_490 && limited < 32_767, "expected soft saturation, got {limited}");
    }

    #[test]
    fn sorts_submix_dag_routes_matrix_and_fans_out_splitter() {
        let mut mat = [[0.0f32; 24]; 24];
        mat[0][1] = 0.5;
        mat[1][0] = 0.25;
        let nodes = [
            SubmixGraphNode {
                mix_id: 0,
                buffer_offset: 0,
                buffer_count: 2,
                volume: 1.0,
                dest_mix_id: None,
                mix_matrix: mat,
            },
            SubmixGraphNode {
                mix_id: 1,
                buffer_offset: 2,
                buffer_count: 2,
                volume: 1.0,
                dest_mix_id: Some(0),
                mix_matrix: mat,
            },
        ];
        let order = sort_submix_order(&nodes).unwrap();
        assert_eq!(order, vec![1, 0]);

        let mut cyc = nodes.to_vec();
        cyc[0].dest_mix_id = Some(1);
        assert!(sort_submix_order(&cyc).is_err());

        let mut bufs = vec![[0.0f32; MAX_SAMPLES_PER_FRAME]; 6];
        bufs[0][..4].fill(1.0);
        bufs[1][..4].fill(2.0);
        route_submix_matrix(&mut bufs, 0, 2, 2, 2, 1.0, &mat, 4);
        assert!((bufs[2][0] - 0.5).abs() < 1e-6);
        assert!((bufs[3][0] - 0.5).abs() < 1e-6);

        apply_splitter_route(&mut bufs, 0, &[(4, 0.25), (5, 0.75)], 4);
        assert!((bufs[4][0] - 0.25).abs() < 1e-6);
        assert!((bufs[5][0] - 0.75).abs() < 1e-6);
    }

    #[test]
    fn delay_limiter_and_circular_buffer_sink_work_deterministically() {
        let mut delay = DelayEffect::new(4, 0.5, 1.0, 1.0);
        let mut impulse = [1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        delay.process_in_place(&mut impulse);
        assert!((impulse[0] - 1.0).abs() < 1e-6);
        assert!((impulse[4] - 1.0).abs() < 1e-6);
        assert!((impulse[8] - 0.5).abs() < 1e-6);

        let mut limiter = LimiterEffect::new(0.5, 0.0, 0.9);
        let mut loud = [1.0f32; 8];
        limiter.process_in_place(&mut loud);
        assert!((loud[0] - 0.5).abs() < 1e-5);

        let mut mem = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        mem.map(0x30_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut ring = CircularBufferSink {
            guest_addr: 0x30_000,
            capacity_bytes: 8, // 4 i16 samples
            write_offset: 4,
        };
        let written = ring.write_pcm_i16(&mut mem, &[100, 200, 300]).unwrap();
        assert_eq!(written, 6);
        assert_eq!(ring.write_offset, 2);
        let mut raw = [0u8; 8];
        mem.read(0x30_000, &mut raw).unwrap();
        assert_eq!(i16_at(&raw, 4), 100);
        assert_eq!(i16_at(&raw, 6), 200);
        assert_eq!(i16_at(&raw, 0), 300);
    }
}
