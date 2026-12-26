//! Horizon `nvnflinger` (`IHOSBinderDriver` / `IGraphicBufferProducer` / `Parcel`).
//!
//! Wire formats, command IDs, error codes, and struct sizes are verified directly
//! against public ISC-licensed `switchbrew/libnx`:
//! - `nx/source/display/parcel.c` & `parcel.h` (`ParcelHeader`, `PARCEL_MAX_PAYLOAD = 0x400`)
//! - `nx/source/display/binder.c` (`cmd 0/3 = TransactParcel`, `1 = AdjustRefcount`, `2 = GetNativeHandle`)
//! - `nx/source/display/buffer_producer.c` & `buffer_producer.h` (`IGraphicBufferProducer` 1..=14)
//! - `nx/include/switch/display/types.h` (`NATIVE_WINDOW_*`, `PIXEL_FORMAT_RGBA_8888`)
//! - `nx/include/switch/nvidia/fence.h` & `ioctl.h` (`NvFence = 8`, `NvMultiFence = 36`)
//! - `nx/source/services/vi.c` (`OpenLayer` native window parcel with `payload[2] = binder_id`)
//!
//! Strict honesty: `QueueBuffer` never fabricates instant frame presentation.
//! Slots move to `Queued` until `on_frame_presented()` releases the oldest
//! presented slot on real Vulkan present completion.

use crate::horizon_vi::{DEFAULT_HANDHELD_HEIGHT, DEFAULT_HANDHELD_WIDTH};

pub const PARCEL_HEADER_SIZE: usize = 16;
pub const PARCEL_MAX_PAYLOAD: usize = 0x400;
pub const IGBP_BINDER_ID: i32 = 1;
pub const IGBP_INTERFACE_DESCRIPTOR: &str = "android.gui.IGraphicBufferProducer";

// Verified libnx `binder.c` IHOSBinderDriver command IDs.
pub const BINDER_CMD_TRANSACT_PARCEL: u32 = 0;
pub const BINDER_CMD_ADJUST_REFCOUNT: u32 = 1;
pub const BINDER_CMD_GET_NATIVE_HANDLE: u32 = 2;
pub const BINDER_CMD_TRANSACT_PARCEL_AUTO: u32 = 3;

// Verified libnx `buffer_producer.c` transaction codes.
pub const IGBP_TX_REQUEST_BUFFER: u32 = 1;
pub const IGBP_TX_SET_BUFFER_COUNT: u32 = 2;
pub const IGBP_TX_DEQUEUE_BUFFER: u32 = 3;
pub const IGBP_TX_DETACH_BUFFER: u32 = 4;
pub const IGBP_TX_QUEUE_BUFFER: u32 = 7;
pub const IGBP_TX_CANCEL_BUFFER: u32 = 8;
pub const IGBP_TX_QUERY: u32 = 9;
pub const IGBP_TX_CONNECT: u32 = 10;
pub const IGBP_TX_DISCONNECT: u32 = 11;
pub const IGBP_TX_SET_PREALLOCATED_BUFFER: u32 = 14;

// Verified Android/Switch binder status codes (`libnx/display/binder.c`).
pub const BINDER_OK: i32 = 0;
pub const BINDER_WOULD_BLOCK: i32 = -11;
pub const BINDER_NO_INIT: i32 = -19;
pub const BINDER_BAD_VALUE: i32 = -22;
pub const BINDER_INVALID_OPERATION: i32 = -38;
pub const BINDER_NOT_ENOUGH_DATA: i32 = -61;
pub const BINDER_UNKNOWN_TRANSACTION: i32 = -74;
pub const BINDER_BAD_INDEX: i32 = -75;

pub const NATIVE_WINDOW_WIDTH: i32 = 0;
pub const NATIVE_WINDOW_HEIGHT: i32 = 1;
pub const NATIVE_WINDOW_FORMAT: i32 = 2;
pub const PIXEL_FORMAT_RGBA_8888: u32 = 1;
pub const GBFR_MAGIC: u32 = 0x4742_4652; // "GBFR"
pub const MAX_GBFR_INTS: usize = 0x80;
pub const NV_MULTI_FENCE_BYTES: usize = 4 + 4 * 8; // 36 bytes
pub const BQ_BUFFER_INPUT_BYTES: usize = 8 + 4 + 16 + 4 + 4 + 4 + 4 + 4 + NV_MULTI_FENCE_BYTES; // 84
pub const BQ_BUFFER_OUTPUT_BYTES: usize = 16; // width, height, transformHint, numPendingBuffers
pub const MAX_BUFFER_SLOTS: usize = 16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphicBufferMeta {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
    pub usage: u32,
    pub pid: u32,
    pub ints: Vec<u32>,
}

impl GraphicBufferMeta {
    fn encode_gbfr(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(40 + self.ints.len() * 4);
        out.extend_from_slice(&GBFR_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&self.stride.to_le_bytes());
        out.extend_from_slice(&self.format.to_le_bytes());
        out.extend_from_slice(&self.usage.to_le_bytes());
        out.extend_from_slice(&self.pid.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // refcount
        out.extend_from_slice(&0u32.to_le_bytes()); // numFds
        out.extend_from_slice(&(self.ints.len() as u32).to_le_bytes());
        for &v in &self.ints {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    fn decode_gbfr(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 40 {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        if u32_at(0) != GBFR_MAGIC {
            return None;
        }
        let num_fds = u32_at(32);
        let num_ints = u32_at(36) as usize;
        if num_fds != 0 || num_ints > MAX_GBFR_INTS || bytes.len() < 40 + num_ints * 4 {
            return None;
        }
        let mut ints = Vec::with_capacity(num_ints);
        for i in 0..num_ints {
            ints.push(u32_at(40 + i * 4));
        }
        Some(Self {
            width: u32_at(4),
            height: u32_at(8),
            stride: u32_at(12),
            format: u32_at(16),
            usage: u32_at(20),
            pid: u32_at(24),
            ints,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BufferSlotState {
    Free,
    Dequeued,
    Queued,
}

#[derive(Clone, Debug)]
pub struct QueuedFrameInfo {
    pub slot: usize,
    pub timestamp: i64,
    pub swap_interval: u32,
    pub num_fences: u32,
    pub fences: [(u32, u32); 4],
}

#[derive(Clone, Debug)]
struct BufferSlot {
    state: BufferSlotState,
    buffer: Option<GraphicBufferMeta>,
    frame_seq: u64,
}

impl Default for BufferSlot {
    fn default() -> Self {
        Self {
            state: BufferSlotState::Free,
            buffer: None,
            frame_seq: 0,
        }
    }
}

/// Bounded parcel reader operating on payload slice (`ParcelHeader` stripped).
struct ParcelReader<'a> {
    payload: &'a [u8],
    pos: usize,
}

impl<'a> ParcelReader<'a> {
    fn from_packet(packet: &'a [u8]) -> Option<Self> {
        if packet.len() < PARCEL_HEADER_SIZE || packet.len() > PARCEL_MAX_PAYLOAD {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes(packet[o..o + 4].try_into().unwrap());
        let payload_size = u32_at(0) as usize;
        let payload_off = u32_at(4) as usize;
        let objects_size = u32_at(8) as usize;
        let objects_off = u32_at(12) as usize;
        if payload_off < PARCEL_HEADER_SIZE
            || payload_off.checked_add(payload_size)? > packet.len()
            || objects_off.checked_add(objects_size)? > packet.len()
        {
            return None;
        }
        Some(Self {
            payload: &packet[payload_off..payload_off + payload_size],
            pos: 0,
        })
    }

    fn read_data(&mut self, len: usize) -> Option<&'a [u8]> {
        if (len & 0x8000_0000) != 0 {
            return None;
        }
        let aligned = (len + 3) & !3;
        let end = self.pos.checked_add(aligned)?;
        if end > self.payload.len() {
            return None;
        }
        let slice = &self.payload[self.pos..self.pos + len];
        self.pos = end;
        Some(slice)
    }

    fn read_i32(&mut self) -> Option<i32> {
        let b = self.read_data(4)?;
        Some(i32::from_le_bytes(b.try_into().unwrap()))
    }

    fn read_u32(&mut self) -> Option<u32> {
        let b = self.read_data(4)?;
        Some(u32::from_le_bytes(b.try_into().unwrap()))
    }

    fn read_interface_token(&mut self, expected: &str) -> bool {
        if self.read_i32() != Some(0x100) {
            return false;
        }
        let Some(char_len) = self.read_i32().and_then(|v| usize::try_from(v).ok()) else {
            return false;
        };
        if char_len != expected.len() {
            return false;
        }
        let Some(raw) = self.read_data((char_len + 1) * 2) else {
            return false;
        };
        for (i, ch) in expected.bytes().enumerate() {
            let code = u16::from_le_bytes([raw[i * 2], raw[i * 2 + 1]]);
            if code != u16::from(ch) {
                return false;
            }
        }
        u16::from_le_bytes([raw[char_len * 2], raw[char_len * 2 + 1]]) == 0
    }

    fn read_flattened_object(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.read_i32()?).ok()?;
        let fd_count = self.read_i32()?;
        if fd_count != 0 {
            return None;
        }
        self.read_data(len)
    }
}

/// Bounded parcel writer producing a complete `ParcelHeader + payload` packet.
struct ParcelWriter {
    payload: Vec<u8>,
}

impl ParcelWriter {
    fn new() -> Self {
        Self {
            payload: Vec::with_capacity(64),
        }
    }

    fn write_data(&mut self, data: &[u8]) -> bool {
        let aligned = (data.len() + 3) & !3;
        if self.payload.len() + aligned + PARCEL_HEADER_SIZE > PARCEL_MAX_PAYLOAD {
            return false;
        }
        self.payload.extend_from_slice(data);
        self.payload.resize(self.payload.len() + (aligned - data.len()), 0);
        true
    }

    fn write_i32(&mut self, val: i32) -> bool {
        self.write_data(&val.to_le_bytes())
    }

    fn write_u32(&mut self, val: u32) -> bool {
        self.write_data(&val.to_le_bytes())
    }

    fn write_flattened_object(&mut self, data: &[u8]) -> bool {
        self.write_i32(data.len() as i32) && self.write_i32(0) && self.write_data(data)
    }

    fn finish(self) -> Vec<u8> {
        let payload_len = self.payload.len() as u32;
        let payload_off = PARCEL_HEADER_SIZE as u32;
        let objects_off = payload_off + payload_len;
        let mut out = Vec::with_capacity(objects_off as usize);
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&payload_off.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // objects_size
        out.extend_from_slice(&objects_off.to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }
}

/// Build the serialized native-window parcel returned by `vi:u::OpenLayer (2020)`.
/// `libnx/vi.c:401` parses `payload[2]` as `igbp_binder_obj_id`.
pub fn build_native_window_parcel(binder_id: i32) -> Vec<u8> {
    let mut w = ParcelWriter::new();
    w.write_u32(2); // Switch parcel magic/version word
    w.write_u32(0); // reserved / fd count
    w.write_i32(binder_id); // payload[2] == igbp_binder_obj_id
    w.write_u32(0); // trailing cookie/padding word
    w.finish()
}

pub struct NvnFlingerState {
    pub width: u32,
    pub height: u32,
    pub weak_refs: i32,
    pub strong_refs: i32,
    pub connected_api: Option<i32>,
    pub producer_controlled_by_app: bool,
    pub buffer_release_event: Option<(u32, u32)>,
    slots: Vec<BufferSlot>,
    next_frame_seq: u64,
    pub last_queued_frame: Option<QueuedFrameInfo>,
    pub total_frames_queued: u64,
    pub total_frames_presented: u64,
}

impl Default for NvnFlingerState {
    fn default() -> Self {
        Self::new()
    }
}

impl NvnFlingerState {
    pub fn new() -> Self {
        Self {
            width: DEFAULT_HANDHELD_WIDTH as u32,
            height: DEFAULT_HANDHELD_HEIGHT as u32,
            weak_refs: 0,
            strong_refs: 0,
            connected_api: None,
            producer_controlled_by_app: false,
            buffer_release_event: None,
            slots: vec![BufferSlot::default(); MAX_BUFFER_SLOTS],
            next_frame_seq: 1,
            last_queued_frame: None,
            total_frames_queued: 0,
            total_frames_presented: 0,
        }
    }

    pub fn adjust_refcount(&mut self, session_id: i32, addval: i32, ref_type: i32) -> Result<(), i32> {
        if session_id != IGBP_BINDER_ID {
            return Err(BINDER_BAD_VALUE);
        }
        match ref_type {
            0 => self.weak_refs = self.weak_refs.saturating_add(addval),
            1 => self.strong_refs = self.strong_refs.saturating_add(addval),
            _ => return Err(BINDER_BAD_VALUE),
        }
        Ok(())
    }

    pub fn pending_buffer_count(&self) -> u32 {
        self.slots
            .iter()
            .filter(|s| s.state == BufferSlotState::Queued)
            .count() as u32
    }

    /// Called strictly when the real Vulkan swapchain finishes presenting a
    /// frame: releases the oldest `Queued` BufferQueue slot back to `Free` and
    /// returns `true` so `horizon_ipc` can signal the buffer-release event.
    pub fn on_frame_presented(&mut self) -> bool {
        let oldest = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.state == BufferSlotState::Queued)
            .min_by_key(|(_, s)| s.frame_seq)
            .map(|(idx, _)| idx);
        if let Some(idx) = oldest {
            self.slots[idx].state = BufferSlotState::Free;
            self.total_frames_presented = self.total_frames_presented.saturating_add(1);
            true
        } else {
            false
        }
    }

    fn write_buffer_output(&self, w: &mut ParcelWriter) -> bool {
        w.write_u32(self.width)
            && w.write_u32(self.height)
            && w.write_u32(0) // transformHint
            && w.write_u32(self.pending_buffer_count())
    }

    /// Handle one `IHOSBinderDriver::TransactParcel` payload for `IGBP_BINDER_ID`.
    pub fn transact_parcel(
        &mut self,
        session_id: i32,
        code: u32,
        in_packet: &[u8],
    ) -> Result<Vec<u8>, i32> {
        if session_id != IGBP_BINDER_ID {
            return Err(BINDER_BAD_VALUE);
        }
        let Some(mut reader) = ParcelReader::from_packet(in_packet) else {
            return Err(BINDER_NOT_ENOUGH_DATA);
        };
        if !reader.read_interface_token(IGBP_INTERFACE_DESCRIPTOR) {
            return Err(BINDER_BAD_VALUE);
        }
        let mut reply = ParcelWriter::new();
        match code {
            IGBP_TX_REQUEST_BUFFER => {
                let Some(slot_idx) = reader.read_i32().and_then(|v| usize::try_from(v).ok()) else {
                    reply.write_i32(0);
                    reply.write_i32(BINDER_NOT_ENOUGH_DATA);
                    return Ok(reply.finish());
                };
                match self.slots.get(slot_idx) {
                    Some(slot) if slot.buffer.is_some() => {
                        let encoded = slot.buffer.as_ref().unwrap().encode_gbfr();
                        reply.write_i32(1);
                        reply.write_flattened_object(&encoded);
                        reply.write_i32(BINDER_OK);
                    }
                    Some(_) => {
                        reply.write_i32(0);
                        reply.write_i32(BINDER_OK);
                    }
                    None => {
                        reply.write_i32(0);
                        reply.write_i32(BINDER_BAD_INDEX);
                    }
                }
            }
            IGBP_TX_DEQUEUE_BUFFER => {
                let _async_flag = reader.read_i32();
                let req_w = reader.read_u32().unwrap_or(0);
                let req_h = reader.read_u32().unwrap_or(0);
                let _format = reader.read_i32();
                let _usage = reader.read_u32();
                if self.connected_api.is_none() {
                    reply.write_i32(-1);
                    reply.write_i32(0);
                    reply.write_i32(BINDER_NO_INIT);
                    return Ok(reply.finish());
                }
                let candidate = self.slots.iter().position(|s| {
                    s.state == BufferSlotState::Free
                        && s.buffer.as_ref().is_some_and(|b| {
                            (req_w == 0 || b.width == req_w) && (req_h == 0 || b.height == req_h)
                        })
                });
                match candidate {
                    Some(idx) => {
                        self.slots[idx].state = BufferSlotState::Dequeued;
                        reply.write_i32(idx as i32);
                        // No blocking fence required for a freshly released free slot.
                        reply.write_i32(0);
                        reply.write_i32(BINDER_OK);
                    }
                    None => {
                        reply.write_i32(-1);
                        reply.write_i32(0);
                        reply.write_i32(BINDER_WOULD_BLOCK);
                    }
                }
            }
            IGBP_TX_DETACH_BUFFER => {
                let Some(slot_idx) = reader.read_i32().and_then(|v| usize::try_from(v).ok()) else {
                    reply.write_i32(BINDER_NOT_ENOUGH_DATA);
                    return Ok(reply.finish());
                };
                if let Some(slot) = self.slots.get_mut(slot_idx) {
                    *slot = BufferSlot::default();
                    reply.write_i32(BINDER_OK);
                } else {
                    reply.write_i32(BINDER_BAD_INDEX);
                }
            }
            IGBP_TX_QUEUE_BUFFER => {
                let Some(slot_idx) = reader.read_i32().and_then(|v| usize::try_from(v).ok()) else {
                    self.write_buffer_output(&mut reply);
                    reply.write_i32(BINDER_NOT_ENOUGH_DATA);
                    return Ok(reply.finish());
                };
                let Some(input_bytes) = reader.read_flattened_object() else {
                    self.write_buffer_output(&mut reply);
                    reply.write_i32(BINDER_NOT_ENOUGH_DATA);
                    return Ok(reply.finish());
                };
                if input_bytes.len() < BQ_BUFFER_INPUT_BYTES {
                    self.write_buffer_output(&mut reply);
                    reply.write_i32(BINDER_BAD_VALUE);
                    return Ok(reply.finish());
                }
                let Some(slot) = self.slots.get_mut(slot_idx) else {
                    self.write_buffer_output(&mut reply);
                    reply.write_i32(BINDER_BAD_INDEX);
                    return Ok(reply.finish());
                };
                if slot.state != BufferSlotState::Dequeued {
                    self.write_buffer_output(&mut reply);
                    reply.write_i32(BINDER_BAD_VALUE);
                    return Ok(reply.finish());
                }
                let timestamp = i64::from_le_bytes(input_bytes[0..8].try_into().unwrap());
                let swap_interval = u32::from_le_bytes(input_bytes[44..48].try_into().unwrap());
                let num_fences = u32::from_le_bytes(input_bytes[48..52].try_into().unwrap()).min(4);
                let mut fences = [(0u32, 0u32); 4];
                for (i, f) in fences.iter_mut().enumerate().take(num_fences as usize) {
                    let off = 52 + i * 8;
                    f.0 = u32::from_le_bytes(input_bytes[off..off + 4].try_into().unwrap());
                    f.1 = u32::from_le_bytes(input_bytes[off + 4..off + 8].try_into().unwrap());
                }
                let seq = self.next_frame_seq;
                self.next_frame_seq = seq.saturating_add(1);
                slot.state = BufferSlotState::Queued;
                slot.frame_seq = seq;
                self.last_queued_frame = Some(QueuedFrameInfo {
                    slot: slot_idx,
                    timestamp,
                    swap_interval,
                    num_fences,
                    fences,
                });
                self.total_frames_queued = self.total_frames_queued.saturating_add(1);
                self.write_buffer_output(&mut reply);
                reply.write_i32(BINDER_OK);
            }
            IGBP_TX_CANCEL_BUFFER => {
                if let Some(slot_idx) = reader.read_i32().and_then(|v| usize::try_from(v).ok()) {
                    if let Some(slot) = self.slots.get_mut(slot_idx) {
                        if slot.state == BufferSlotState::Dequeued {
                            slot.state = BufferSlotState::Free;
                        }
                    }
                }
                // libnx `bqCancelBuffer` documents empty reply parcel.
            }
            IGBP_TX_QUERY => {
                let what = reader.read_i32().unwrap_or(-1);
                let (val, rc) = match what {
                    NATIVE_WINDOW_WIDTH => (self.width as i32, BINDER_OK),
                    NATIVE_WINDOW_HEIGHT => (self.height as i32, BINDER_OK),
                    NATIVE_WINDOW_FORMAT => (PIXEL_FORMAT_RGBA_8888 as i32, BINDER_OK),
                    _ => (0, BINDER_BAD_VALUE),
                };
                reply.write_i32(val);
                reply.write_i32(rc);
            }
            IGBP_TX_CONNECT => {
                let _listener = reader.read_i32();
                let Some(api) = reader.read_i32() else {
                    self.write_buffer_output(&mut reply);
                    reply.write_i32(BINDER_NOT_ENOUGH_DATA);
                    return Ok(reply.finish());
                };
                let controlled = reader.read_i32().unwrap_or(0) != 0;
                if self.connected_api.is_some() {
                    self.write_buffer_output(&mut reply);
                    reply.write_i32(BINDER_INVALID_OPERATION);
                } else {
                    self.connected_api = Some(api);
                    self.producer_controlled_by_app = controlled;
                    self.write_buffer_output(&mut reply);
                    reply.write_i32(BINDER_OK);
                }
            }
            IGBP_TX_DISCONNECT => {
                let Some(api) = reader.read_i32() else {
                    reply.write_i32(BINDER_NOT_ENOUGH_DATA);
                    return Ok(reply.finish());
                };
                if self.connected_api == Some(api) {
                    self.connected_api = None;
                    for slot in &mut self.slots {
                        if slot.state == BufferSlotState::Dequeued {
                            slot.state = BufferSlotState::Free;
                        }
                    }
                    reply.write_i32(BINDER_OK);
                } else {
                    reply.write_i32(BINDER_BAD_VALUE);
                }
            }
            IGBP_TX_SET_PREALLOCATED_BUFFER => {
                let Some(slot_idx) = reader.read_i32().and_then(|v| usize::try_from(v).ok()) else {
                    return Err(BINDER_NOT_ENOUGH_DATA);
                };
                let has_input = reader.read_i32().unwrap_or(0) != 0;
                let Some(slot) = self.slots.get_mut(slot_idx) else {
                    return Err(BINDER_BAD_INDEX);
                };
                if has_input {
                    let Some(raw) = reader.read_flattened_object() else {
                        return Err(BINDER_NOT_ENOUGH_DATA);
                    };
                    let Some(meta) = GraphicBufferMeta::decode_gbfr(raw) else {
                        return Err(BINDER_BAD_VALUE);
                    };
                    slot.buffer = Some(meta);
                    slot.state = BufferSlotState::Free;
                } else {
                    *slot = BufferSlot::default();
                }
                // libnx `bqSetPreallocatedBuffer` documents empty reply parcel.
            }
            _ => {
                reply.write_i32(BINDER_UNKNOWN_TRANSACTION);
            }
        }
        Ok(reply.finish())
    }
}

pub const fn abi_self_check() -> bool {
    PARCEL_HEADER_SIZE == 16
        && PARCEL_MAX_PAYLOAD == 0x400
        && NV_MULTI_FENCE_BYTES == 36
        && BQ_BUFFER_INPUT_BYTES == 84
        && BQ_BUFFER_OUTPUT_BYTES == 16
        && IGBP_TX_SET_PREALLOCATED_BUFFER == 14
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_req(code_token: &str, f: impl FnOnce(&mut ParcelWriter)) -> Vec<u8> {
        let mut w = ParcelWriter::new();
        w.write_i32(0x100);
        w.write_i32(code_token.len() as i32);
        let mut utf16 = Vec::with_capacity((code_token.len() + 1) * 2);
        for b in code_token.bytes() {
            utf16.extend_from_slice(&u16::from(b).to_le_bytes());
        }
        utf16.extend_from_slice(&0u16.to_le_bytes());
        w.write_data(&utf16);
        f(&mut w);
        w.finish()
    }

    #[test]
    fn roundtrips_native_window_parcel_and_buffer_queue_lifecycle() {
        let nw = build_native_window_parcel(IGBP_BINDER_ID);
        let mut r = ParcelReader::from_packet(&nw).unwrap();
        assert_eq!(r.read_u32(), Some(2));
        assert_eq!(r.read_u32(), Some(0));
        assert_eq!(r.read_i32(), Some(IGBP_BINDER_ID));

        let mut nf = NvnFlingerState::new();
        // Connect
        let connect_req = build_req(IGBP_INTERFACE_DESCRIPTOR, |w| {
            w.write_i32(0); // listener = null
            w.write_i32(2); // NATIVE_WINDOW_API_CPU
            w.write_i32(1); // controlled by app
        });
        let resp = nf.transact_parcel(1, IGBP_TX_CONNECT, &connect_req).unwrap();
        let mut rr = ParcelReader::from_packet(&resp).unwrap();
        assert_eq!(rr.read_u32(), Some(1280));
        assert_eq!(rr.read_u32(), Some(720));
        assert_eq!(rr.read_u32(), Some(0));
        assert_eq!(rr.read_u32(), Some(0));
        assert_eq!(rr.read_i32(), Some(BINDER_OK));

        // Preallocate slot 0
        let gbfr = GraphicBufferMeta {
            width: 1280,
            height: 720,
            stride: 1280,
            format: PIXEL_FORMAT_RGBA_8888,
            usage: 0x300,
            pid: 42,
            ints: vec![0xAA, 0xBB],
        }
        .encode_gbfr();
        let prealloc = build_req(IGBP_INTERFACE_DESCRIPTOR, |w| {
            w.write_i32(0);
            w.write_i32(1);
            w.write_flattened_object(&gbfr);
        });
        nf.transact_parcel(1, IGBP_TX_SET_PREALLOCATED_BUFFER, &prealloc)
            .unwrap();

        // Dequeue slot 0 -> succeed; second dequeue -> WOULD_BLOCK (no fake free slots!)
        let deq = build_req(IGBP_INTERFACE_DESCRIPTOR, |w| {
            w.write_i32(0);
            w.write_u32(1280);
            w.write_u32(720);
            w.write_i32(PIXEL_FORMAT_RGBA_8888 as i32);
            w.write_u32(0x300);
        });
        let r1 = nf.transact_parcel(1, IGBP_TX_DEQUEUE_BUFFER, &deq).unwrap();
        let mut rr1 = ParcelReader::from_packet(&r1).unwrap();
        assert_eq!(rr1.read_i32(), Some(0));
        assert_eq!(rr1.read_i32(), Some(0));
        assert_eq!(rr1.read_i32(), Some(BINDER_OK));

        let r2 = nf.transact_parcel(1, IGBP_TX_DEQUEUE_BUFFER, &deq).unwrap();
        let mut rr2 = ParcelReader::from_packet(&r2).unwrap();
        assert_eq!(rr2.read_i32(), Some(-1));
        assert_eq!(rr2.read_i32(), Some(0));
        assert_eq!(rr2.read_i32(), Some(BINDER_WOULD_BLOCK));

        // Queue slot 0
        let mut bq_in = [0u8; BQ_BUFFER_INPUT_BYTES];
        bq_in[44..48].copy_from_slice(&1u32.to_le_bytes()); // swapInterval = 1
        bq_in[48..52].copy_from_slice(&1u32.to_le_bytes()); // num_fences = 1
        bq_in[52..56].copy_from_slice(&7u32.to_le_bytes()); // syncpoint id = 7
        bq_in[56..60].copy_from_slice(&3u32.to_le_bytes()); // value = 3
        let qreq = build_req(IGBP_INTERFACE_DESCRIPTOR, |w| {
            w.write_i32(0);
            w.write_flattened_object(&bq_in);
        });
        let qr = nf.transact_parcel(1, IGBP_TX_QUEUE_BUFFER, &qreq).unwrap();
        let mut qrr = ParcelReader::from_packet(&qr).unwrap();
        assert_eq!(qrr.read_u32(), Some(1280));
        assert_eq!(qrr.read_u32(), Some(720));
        assert_eq!(qrr.read_u32(), Some(0));
        assert_eq!(qrr.read_u32(), Some(1)); // 1 pending
        assert_eq!(qrr.read_i32(), Some(BINDER_OK));
        assert_eq!(nf.last_queued_frame.as_ref().unwrap().fences[0], (7, 3));

        // Real present releases slot 0 back to Free.
        assert!(nf.on_frame_presented());
        assert_eq!(nf.pending_buffer_count(), 0);
        assert_eq!(nf.total_frames_presented, 1);
    }
}
