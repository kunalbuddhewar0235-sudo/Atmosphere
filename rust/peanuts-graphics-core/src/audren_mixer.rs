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
    biquads: [BiquadState; 2],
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
                    let decoded = decode_wavebuf_mono(fmt, &raw_buf, end_smp, &adpcm_coeffs, vs.adpcm);
                    if decoded.is_empty() {
                        write_voice_out(&mut out, out_voice_base + vi * VOICE_OUT_BYTES, vs);
                        continue;
                    }

                    // Resolve first channel mix gains (up to 24 mix buffers).
                    let ch0_id = u32_at(input, voff + 0x140) as usize;
                    let mut ch_gains = [0.0f32; 24];
                    if ch0_id < channel_count {
                        let coff = channels_off + ch0_id * CHANNEL_IN_BYTES;
                        if input[coff + 100] != 0 {
                            for (mi, gain) in ch_gains.iter_mut().enumerate() {
                                *gain = f32_at(input, coff + 4 + mi * 4);
                            }
                        }
                    } else {
                        // Direct fallback to buffers 0/1 if channel descriptor omitted.
                        ch_gains[0] = 1.0;
                        if ch_count > 1 {
                            ch_gains[1] = 1.0;
                        }
                    }

                    active_voices += 1;
                    let avail = decoded.len();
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
                        let mut sample = decoded[cur_i] * (1.0 - frac) + decoded[next_i] * frac;
                        if bq0_en {
                            sample = vs.biquads[0].process(sample, bq0_b, bq0_a);
                        }
                        if bq1_en {
                            sample = vs.biquads[1].process(sample, bq1_b, bq1_a);
                        }
                        sample *= volume;
                        for (mi, &gain) in ch_gains.iter().enumerate() {
                            if gain != 0.0 && mi < mix_buf_count {
                                self.mix_buffers[mi][s_idx] += sample * gain;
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

                // Fold device sink inputs into interleaved stereo i16 PCM and submit to sink.
                let mut left_idx = 0usize;
                let mut right_idx = if mix_buf_count > 1 { 1 } else { 0 };
                for si in 0..sink_count {
                    let soff = sinks_off + si * SINK_IN_BYTES;
                    let sink_type = input[soff];
                    let is_used = input[soff + 1] != 0;
                    if is_used && sink_type == SINK_TYPE_DEVICE {
                        let in_count = u32_at(input, soff + 0x20 + 0x100) as usize;
                        if in_count >= 1 {
                            left_idx = usize::from(input[soff + 0x20 + 0x104]).min(mix_buf_count - 1);
                            right_idx = if in_count >= 2 {
                                usize::from(input[soff + 0x20 + 0x105]).min(mix_buf_count - 1)
                            } else {
                                left_idx
                            };
                        }
                        break;
                    }
                }

                self.stats.frames_mixed = self.stats.frames_mixed.saturating_add(1);
                self.stats.active_voices_last_frame = active_voices;

                if let Some(audio_sink) = sink {
                    let mut stereo = Vec::with_capacity(frame_samples * 2);
                    for s_idx in 0..frame_samples {
                        let l = (self.mix_buffers[left_idx][s_idx].clamp(-1.0, 1.0) * 32767.0) as i16;
                        let r = (self.mix_buffers[right_idx][s_idx].clamp(-1.0, 1.0) * 32767.0) as i16;
                        stereo.push(l);
                        stereo.push(r);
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

fn decode_wavebuf_mono(
    fmt: u8,
    raw: &[u8],
    max_samples: usize,
    coeffs: &[i16; 16],
    adpcm_state: AdpcmState,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(max_samples.min(4096));
    match fmt {
        FMT_PCM_INT8 => {
            for &b in raw.iter().take(max_samples) {
                out.push(f32::from(b as i8) / 128.0);
            }
        }
        FMT_PCM_INT16 => {
            for chunk in raw.chunks_exact(2).take(max_samples) {
                out.push(f32::from(i16::from_le_bytes([chunk[0], chunk[1]])) / 32768.0);
            }
        }
        FMT_PCM_INT24 => {
            for chunk in raw.chunks_exact(3).take(max_samples) {
                let v = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], if (chunk[2] & 0x80) != 0 { 0xFF } else { 0 }]);
                out.push(v as f32 / 8_388_608.0);
            }
        }
        FMT_PCM_INT32 => {
            for chunk in raw.chunks_exact(4).take(max_samples) {
                out.push(i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f32 / 2_147_483_648.0);
            }
        }
        FMT_PCM_FLOAT => {
            for chunk in raw.chunks_exact(4).take(max_samples) {
                let f = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                out.push(if f.is_finite() { f.clamp(-1.0, 1.0) } else { 0.0 });
            }
        }
        FMT_ADPCM => {
            let mut tmp = [0i16; 14];
            // Keep `adpcm_state` anchored at the wavebuf initial context so
            // repeated 5 ms `RequestUpdate` ticks index `sample_pos` without drift.
            let mut frame_state = adpcm_state;
            for chunk in raw.chunks_exact(8) {
                if out.len() >= max_samples {
                    break;
                }
                let frame: &[u8; 8] = chunk.try_into().unwrap();
                decode_dsp_adpcm_frame(frame, coeffs, &mut frame_state, &mut tmp);
                for &s in &tmp {
                    if out.len() >= max_samples {
                        break;
                    }
                    out.push(f32::from(s) / 32768.0);
                }
            }
        }
        _ => {}
    }
    out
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
}
