//! Versioned, bounded C++/Rust graphics command-batch ABI.
//!
//! The batch is a flat byte buffer: a fixed header, a contiguous packet table,
//! then opaque payload bytes. This validator deliberately does not interpret
//! guest shader or Vulkan objects and performs no allocation.

use core::{mem, ptr, slice};

pub const GRAPHICS_BATCH_ABI_VERSION: u32 = 1;
pub const GRAPHICS_BATCH_HEADER_BYTES: usize = 24;
pub const GRAPHICS_BATCH_PACKET_BYTES: usize = 16;
pub const GRAPHICS_BATCH_MAX_BYTES: usize = 16 * 1024 * 1024;
pub const GRAPHICS_BATCH_MAX_PACKETS: u32 = 65_536;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GraphicsBatchHeader {
    pub abi_version: u32,
    pub header_bytes: u32,
    pub total_bytes: u32,
    pub packet_count: u32,
    pub frame_sequence: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GraphicsCommandPacket {
    pub opcode: u32,
    pub flags: u32,
    pub payload_offset: u32,
    pub payload_bytes: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GraphicsBatchValidation {
    pub valid: u32,
    pub abi_version: u32,
    pub packet_count: u32,
    pub total_bytes: u32,
    pub frame_sequence: u64,
}

/// Version-1 descriptor for one draw whose Maxwell state was validated in C++.
/// Guest addresses are metadata only; this is not a Vulkan handle structure.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GraphicsDrawPayloadHeader {
    pub payload_version: u32,
    pub subchannel: u32,
    pub topology: u32,
    pub raw_maxwell_topology: u32,
    pub draw_flags: u32,
    pub first_vertex_or_index: u32,
    pub element_count: u32,
    pub index_element_bytes: u32,
    pub binding_count: u32,
    pub attribute_count: u32,
    pub index_gpu_address: u64,
    pub index_required_bytes: u64,
    pub compatibility_key: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GraphicsVertexBindingPayload {
    pub buffer_id: u32,
    pub stride_bytes: u32,
    pub flags: u32,
    pub divisor: u32,
    pub guest_gpu_address: u64,
    pub required_bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GraphicsVertexAttributePayload {
    pub attribute_index: u32,
    pub buffer_id: u32,
    pub offset_bytes: u32,
    pub backend_format: u32,
    pub raw_component_format: u32,
    pub raw_numeric_type: u32,
    pub byte_width: u32,
    pub flags: u32,
}

pub const BATCH_OK: i32 = 0;
pub const BATCH_NULL_ARGUMENT: i32 = -1;
pub const BATCH_SHORT_HEADER: i32 = -2;
pub const BATCH_BAD_VERSION: i32 = -3;
pub const BATCH_BAD_SIZE: i32 = -4;
pub const BATCH_BAD_PACKET_COUNT: i32 = -5;
pub const BATCH_TRUNCATED_TABLE: i32 = -6;
pub const BATCH_BAD_PACKET: i32 = -7;
pub const BATCH_BAD_PAYLOAD_RANGE: i32 = -8;

/// Validates a complete batch without interpreting payload contents.
pub fn validate_graphics_batch(bytes: &[u8]) -> Result<GraphicsBatchValidation, i32> {
    if bytes.len() < GRAPHICS_BATCH_HEADER_BYTES {
        return Err(BATCH_SHORT_HEADER);
    }
    let header = unsafe {
        ptr::read_unaligned(bytes.as_ptr().cast::<GraphicsBatchHeader>())
    };
    if header.abi_version != GRAPHICS_BATCH_ABI_VERSION {
        return Err(BATCH_BAD_VERSION);
    }
    let header_bytes = usize::try_from(header.header_bytes).map_err(|_| BATCH_BAD_SIZE)?;
    let total_bytes = usize::try_from(header.total_bytes).map_err(|_| BATCH_BAD_SIZE)?;
    let packet_count = header.packet_count;
    if header_bytes < GRAPHICS_BATCH_HEADER_BYTES
        || total_bytes < header_bytes
        || total_bytes > bytes.len()
        || total_bytes > GRAPHICS_BATCH_MAX_BYTES
    {
        return Err(BATCH_BAD_SIZE);
    }
    if packet_count > GRAPHICS_BATCH_MAX_PACKETS {
        return Err(BATCH_BAD_PACKET_COUNT);
    }
    let table_bytes = usize::try_from(packet_count)
        .ok()
        .and_then(|count| count.checked_mul(GRAPHICS_BATCH_PACKET_BYTES))
        .ok_or(BATCH_BAD_PACKET_COUNT)?;
    let table_end = header_bytes.checked_add(table_bytes).ok_or(BATCH_BAD_SIZE)?;
    if table_end > total_bytes {
        return Err(BATCH_TRUNCATED_TABLE);
    }

    for index in 0..packet_count as usize {
        let record_offset = header_bytes
            .checked_add(index.checked_mul(GRAPHICS_BATCH_PACKET_BYTES).ok_or(BATCH_BAD_SIZE)?)
            .ok_or(BATCH_BAD_SIZE)?;
        let record = unsafe {
            ptr::read_unaligned(bytes.as_ptr().add(record_offset).cast::<GraphicsCommandPacket>())
        };
        if record.opcode == 0 || record.flags != 0 {
            return Err(BATCH_BAD_PACKET);
        }
        let payload_bytes = usize::try_from(record.payload_bytes).map_err(|_| BATCH_BAD_PAYLOAD_RANGE)?;
        let payload_offset = usize::try_from(record.payload_offset).map_err(|_| BATCH_BAD_PAYLOAD_RANGE)?;
        if payload_bytes == 0 {
            if payload_offset != 0 && payload_offset > total_bytes {
                return Err(BATCH_BAD_PAYLOAD_RANGE);
            }
            continue;
        }
        let payload_end = payload_offset.checked_add(payload_bytes).ok_or(BATCH_BAD_PAYLOAD_RANGE)?;
        if payload_offset < table_end || payload_end > total_bytes {
            return Err(BATCH_BAD_PAYLOAD_RANGE);
        }
    }

    Ok(GraphicsBatchValidation {
        valid: 1,
        abi_version: header.abi_version,
        packet_count,
        total_bytes: header.total_bytes,
        frame_sequence: header.frame_sequence,
    })
}

/// C ABI: validates one contiguous frame batch. The caller owns the memory for
/// the duration of the call; the function never retains the pointer.
#[no_mangle]
pub unsafe extern "C" fn peanuts_graphics_validate_command_batch(
    data: *const u8,
    data_bytes: usize,
    output: *mut GraphicsBatchValidation,
) -> i32 {
    if data.is_null() || output.is_null() {
        return BATCH_NULL_ARGUMENT;
    }
    if data_bytes < GRAPHICS_BATCH_HEADER_BYTES {
        return BATCH_SHORT_HEADER;
    }
    if data_bytes > GRAPHICS_BATCH_MAX_BYTES {
        return BATCH_BAD_SIZE;
    }
    let bytes = unsafe { slice::from_raw_parts(data, data_bytes) };
    match validate_graphics_batch(bytes) {
        Ok(validation) => {
            unsafe { ptr::write_unaligned(output, validation) };
            BATCH_OK
        }
        Err(status) => status,
    }
}

const _: () = {
    assert!(mem::size_of::<GraphicsBatchHeader>() == GRAPHICS_BATCH_HEADER_BYTES);
    assert!(mem::size_of::<GraphicsCommandPacket>() == GRAPHICS_BATCH_PACKET_BYTES);
    assert!(mem::size_of::<GraphicsBatchValidation>() == 24);
    assert!(mem::size_of::<GraphicsDrawPayloadHeader>() == 64);
    assert!(mem::size_of::<GraphicsVertexBindingPayload>() == 32);
    assert!(mem::size_of::<GraphicsVertexAttributePayload>() == 32);
};

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(packet_count: u32, total_bytes: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; total_bytes as usize];
        let header = GraphicsBatchHeader {
            abi_version: GRAPHICS_BATCH_ABI_VERSION,
            header_bytes: GRAPHICS_BATCH_HEADER_BYTES as u32,
            total_bytes,
            packet_count,
            frame_sequence: 42,
        };
        bytes[..GRAPHICS_BATCH_HEADER_BYTES]
            .copy_from_slice(unsafe {
                slice::from_raw_parts(
                    (&header as *const GraphicsBatchHeader).cast::<u8>(),
                    GRAPHICS_BATCH_HEADER_BYTES,
                )
            });
        bytes
    }

    #[test]
    fn version_one_draw_payload_layouts_match_the_cpp_abi() {
        assert_eq!(mem::size_of::<GraphicsDrawPayloadHeader>(), 64);
        assert_eq!(mem::size_of::<GraphicsVertexBindingPayload>(), 32);
        assert_eq!(mem::size_of::<GraphicsVertexAttributePayload>(), 32);
    }

    #[test]
    fn accepts_empty_batch_and_preserves_sequence() {
        let bytes = batch(0, GRAPHICS_BATCH_HEADER_BYTES as u32);
        let result = validate_graphics_batch(&bytes).unwrap();
        assert_eq!(result.valid, 1);
        assert_eq!(result.frame_sequence, 42);
    }

    #[test]
    fn accepts_packet_with_bounded_payload() {
        let mut bytes = batch(1, 48);
        let packet = GraphicsCommandPacket {
            opcode: 1,
            flags: 0,
            payload_offset: 40,
            payload_bytes: 8,
        };
        bytes[24..40].copy_from_slice(unsafe {
            slice::from_raw_parts((&packet as *const GraphicsCommandPacket).cast::<u8>(), 16)
        });
        assert_eq!(validate_graphics_batch(&bytes).unwrap().packet_count, 1);
    }

    #[test]
    fn rejects_bad_version_size_count_and_truncated_table() {
        let mut bytes = batch(0, 24);
        bytes[0..4].copy_from_slice(&99u32.to_ne_bytes());
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_BAD_VERSION));
        bytes = vec![0u8; GRAPHICS_BATCH_HEADER_BYTES - 1];
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_SHORT_HEADER));
        bytes = batch(0, GRAPHICS_BATCH_HEADER_BYTES as u32);
        bytes[8..12].copy_from_slice(&((GRAPHICS_BATCH_HEADER_BYTES as u32) - 1).to_ne_bytes());
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_BAD_SIZE));
        bytes = batch(GRAPHICS_BATCH_MAX_PACKETS + 1, 24);
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_BAD_PACKET_COUNT));
        bytes = batch(1, 24);
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_TRUNCATED_TABLE));
    }

    #[test]
    fn rejects_invalid_packet_and_out_of_bounds_or_overlapping_payload() {
        let mut bytes = batch(1, 40);
        let mut packet = GraphicsCommandPacket { opcode: 0, ..GraphicsCommandPacket::default() };
        bytes[24..40].copy_from_slice(unsafe {
            slice::from_raw_parts((&packet as *const GraphicsCommandPacket).cast::<u8>(), 16)
        });
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_BAD_PACKET));
        packet.opcode = 1;
        packet.payload_offset = 24;
        packet.payload_bytes = 1;
        bytes[24..40].copy_from_slice(unsafe {
            slice::from_raw_parts((&packet as *const GraphicsCommandPacket).cast::<u8>(), 16)
        });
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_BAD_PAYLOAD_RANGE));
        packet.payload_offset = u32::MAX;
        bytes[24..40].copy_from_slice(unsafe {
            slice::from_raw_parts((&packet as *const GraphicsCommandPacket).cast::<u8>(), 16)
        });
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_BAD_PAYLOAD_RANGE));
    }

    #[test]
    fn rejects_unknown_flags_and_payload_past_batch_end() {
        let mut bytes = batch(1, 40);
        let packet = GraphicsCommandPacket {
            opcode: 1, flags: 1, payload_offset: 40, payload_bytes: 0,
        };
        bytes[24..40].copy_from_slice(unsafe {
            slice::from_raw_parts((&packet as *const GraphicsCommandPacket).cast::<u8>(), 16)
        });
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_BAD_PACKET));
    }
}
