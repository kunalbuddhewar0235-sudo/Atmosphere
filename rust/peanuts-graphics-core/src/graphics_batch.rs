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
pub const BATCH_OVERLAPPING_ARGUMENTS: i32 = -9;

fn ranges_overlap(lhs_start: usize, lhs_size: usize, rhs_start: usize, rhs_size: usize) -> bool {
    let (Some(lhs_end), Some(rhs_end)) = (
        lhs_start.checked_add(lhs_size),
        rhs_start.checked_add(rhs_size),
    ) else {
        return true;
    };
    lhs_start < rhs_end && rhs_start < lhs_end
}

fn input_output_overlap(
    data: *const u8,
    data_bytes: usize,
    output: *mut GraphicsBatchValidation,
) -> bool {
    ranges_overlap(
        data as usize,
        data_bytes,
        output as usize,
        mem::size_of::<GraphicsBatchValidation>(),
    )
}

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

/// Validates one contiguous frame batch. The caller owns the memory for the
/// duration of the call; the function never retains the pointer.
///
/// # Safety
/// `data` must be readable for `data_bytes` bytes and `output` writable for one
/// `GraphicsBatchValidation`. The regions must not overlap.
pub unsafe fn peanuts_graphics_validate_command_batch(
    data: *const u8,
    data_bytes: usize,
    output: *mut GraphicsBatchValidation,
) -> i32 {
    if output.is_null() {
        return BATCH_NULL_ARGUMENT;
    }
    if data.is_null() {
        unsafe { ptr::write_unaligned(output, GraphicsBatchValidation::default()) };
        return BATCH_NULL_ARGUMENT;
    }
    if input_output_overlap(data, data_bytes, output) {
        return BATCH_OVERLAPPING_ARGUMENTS;
    }
    unsafe { ptr::write_unaligned(output, GraphicsBatchValidation::default()) };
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


pub const SUBMISSION_BAD_HEADER: i32 = -20;
pub const SUBMISSION_BAD_SEQUENCE: i32 = -21;
pub const SUBMISSION_BAD_OPCODE: i32 = -22;
pub const SUBMISSION_BAD_PAYLOAD: i32 = -23;
pub const SUBMISSION_BAD_DRAW: i32 = -24;
pub const SUBMISSION_BAD_BINDING: i32 = -25;
pub const SUBMISSION_BAD_ATTRIBUTE: i32 = -26;
pub const SUBMISSION_BAD_RANGE: i32 = -27;

const VALIDATED_DRAW_OPCODE: u32 = 1;
const DRAW_PAYLOAD_VERSION: u32 = 1;
const MAX_DRAW_BINDINGS: usize = 16;
const MAX_DRAW_ATTRIBUTES: usize = 32;

fn read_payload<T: Copy>(bytes: &[u8], offset: usize) -> Result<T, i32> {
    let end = offset.checked_add(mem::size_of::<T>()).ok_or(SUBMISSION_BAD_PAYLOAD)?;
    if end > bytes.len() {
        return Err(SUBMISSION_BAD_PAYLOAD);
    }
    // The wire format is packed byte storage. C++ and Android targets are
    // little-endian; unaligned loads avoid depending on Vec<u8> alignment.
    Ok(unsafe { ptr::read_unaligned(bytes.as_ptr().add(offset).cast::<T>()) })
}

fn validate_draw_payload(bytes: &[u8], offset: usize, payload_bytes: usize) -> Result<(), i32> {
    if payload_bytes < mem::size_of::<GraphicsDrawPayloadHeader>() {
        return Err(SUBMISSION_BAD_PAYLOAD);
    }
    let draw: GraphicsDrawPayloadHeader = read_payload(bytes, offset)?;
    if draw.payload_version != DRAW_PAYLOAD_VERSION
        || draw.subchannel >= 8
        || draw.topology > 5
        || draw.draw_flags & !1 != 0
        || draw.element_count == 0
        || draw.binding_count == 0
        || draw.binding_count as usize > MAX_DRAW_BINDINGS
        || draw.attribute_count == 0
        || draw.attribute_count as usize > MAX_DRAW_ATTRIBUTES
    {
        return Err(SUBMISSION_BAD_DRAW);
    }

    let binding_bytes = (draw.binding_count as usize)
        .checked_mul(mem::size_of::<GraphicsVertexBindingPayload>())
        .ok_or(SUBMISSION_BAD_PAYLOAD)?;
    let attribute_bytes = (draw.attribute_count as usize)
        .checked_mul(mem::size_of::<GraphicsVertexAttributePayload>())
        .ok_or(SUBMISSION_BAD_PAYLOAD)?;
    let expected_payload_bytes = mem::size_of::<GraphicsDrawPayloadHeader>()
        .checked_add(binding_bytes)
        .and_then(|value| value.checked_add(attribute_bytes))
        .ok_or(SUBMISSION_BAD_PAYLOAD)?;
    if expected_payload_bytes != payload_bytes {
        return Err(SUBMISSION_BAD_PAYLOAD);
    }

    let bindings_offset = offset + mem::size_of::<GraphicsDrawPayloadHeader>();
    let attributes_offset = bindings_offset + binding_bytes;
    let mut seen_bindings = [false; 16];
    let mut binding_stride = [0u32; 16];
    let mut binding_required = [0u64; 16];
    let mut binding_attribute_end = [0u64; 16];

    for index in 0..draw.binding_count as usize {
        let item_offset = bindings_offset + index * mem::size_of::<GraphicsVertexBindingPayload>();
        let binding: GraphicsVertexBindingPayload = read_payload(bytes, item_offset)?;
        if binding.buffer_id >= 16
            || binding.stride_bytes == 0
            || binding.flags & !1 != 0
            || binding.required_bytes == 0
            || binding.guest_gpu_address.checked_add(binding.required_bytes).is_none()
            || (binding.flags & 1 != 0 && binding.divisor == 0)
        {
            return Err(SUBMISSION_BAD_BINDING);
        }
        let slot = binding.buffer_id as usize;
        if seen_bindings[slot] {
            return Err(SUBMISSION_BAD_BINDING);
        }
        seen_bindings[slot] = true;
        binding_stride[slot] = binding.stride_bytes;
        binding_required[slot] = binding.required_bytes;
    }

    let mut seen_attributes = [false; 32];
    for index in 0..draw.attribute_count as usize {
        let item_offset = attributes_offset + index * mem::size_of::<GraphicsVertexAttributePayload>();
        let attribute: GraphicsVertexAttributePayload = read_payload(bytes, item_offset)?;
        if attribute.attribute_index >= 32
            || attribute.buffer_id >= 16
            || attribute.backend_format == 0
            || attribute.backend_format > 50
            || attribute.raw_numeric_type == 0
            || attribute.raw_numeric_type > 7
            || attribute.byte_width == 0
            || attribute.byte_width > 16
            || attribute.flags & !1 != 0
        {
            return Err(SUBMISSION_BAD_ATTRIBUTE);
        }
        let attribute_slot = attribute.attribute_index as usize;
        if seen_attributes[attribute_slot] {
            return Err(SUBMISSION_BAD_ATTRIBUTE);
        }
        seen_attributes[attribute_slot] = true;

        let binding_slot = attribute.buffer_id as usize;
        if !seen_bindings[binding_slot] {
            return Err(SUBMISSION_BAD_ATTRIBUTE);
        }
        let attribute_end = u64::from(attribute.offset_bytes)
            .checked_add(u64::from(attribute.byte_width))
            .ok_or(SUBMISSION_BAD_RANGE)?;
        if attribute_end > u64::from(binding_stride[binding_slot])
            || attribute_end > binding_required[binding_slot]
        {
            return Err(SUBMISSION_BAD_RANGE);
        }
        binding_attribute_end[binding_slot] =
            binding_attribute_end[binding_slot].max(attribute_end);
    }

    let indexed = draw.draw_flags & 1 != 0;
    if indexed {
        if !matches!(draw.index_element_bytes, 1 | 2 | 4)
            || draw.index_gpu_address == 0
        {
            return Err(SUBMISSION_BAD_DRAW);
        }
        let index_end = u64::from(draw.first_vertex_or_index)
            .checked_add(u64::from(draw.element_count))
            .and_then(|count| count.checked_mul(u64::from(draw.index_element_bytes)))
            .ok_or(SUBMISSION_BAD_RANGE)?;
        if index_end == 0
            || index_end != draw.index_required_bytes
            || draw.index_gpu_address.checked_add(draw.index_required_bytes).is_none()
        {
            return Err(SUBMISSION_BAD_RANGE);
        }
    } else if draw.index_element_bytes != 0
        || draw.index_gpu_address != 0
        || draw.index_required_bytes != 0
    {
        return Err(SUBMISSION_BAD_DRAW);
    }

    // The C++ descriptor builder supplies the maximum validated referenced
    // vertex byte extent per binding. For non-indexed draws we can independently
    // recompute a lower bound; indexed bounds additionally depend on decoded
    // index contents and are checked by the upstream guest-memory validator.
    if !indexed {
        let last_vertex = u64::from(draw.first_vertex_or_index)
            .checked_add(u64::from(draw.element_count))
            .and_then(|count| count.checked_sub(1))
            .ok_or(SUBMISSION_BAD_RANGE)?;
        for slot in 0..16 {
            if !seen_bindings[slot] {
                continue;
            }
            let required = last_vertex
                .checked_mul(u64::from(binding_stride[slot]))
                .and_then(|base| base.checked_add(binding_attribute_end[slot]))
                .ok_or(SUBMISSION_BAD_RANGE)?;
            if required == 0 || binding_required[slot] < required {
                return Err(SUBMISSION_BAD_RANGE);
            }
        }
    } else {
        for slot in 0..16 {
            if seen_bindings[slot]
                && binding_required[slot] < binding_attribute_end[slot]
            {
                return Err(SUBMISSION_BAD_RANGE);
            }
        }
    }

    Ok(())
}

/// Validates the semantic v1 Maxwell draw packet used by the live guest-draw
/// recorder. It rejects gaps, aliases, unknown opcodes and malformed resource
/// descriptors before the caller acquires buffers or records Vulkan commands.
pub fn validate_graphics_submission_batch(bytes: &[u8]) -> Result<GraphicsBatchValidation, i32> {
    let validation = validate_graphics_batch(bytes)?;
    let header: GraphicsBatchHeader = read_payload(bytes, 0)?;
    if header.header_bytes as usize != GRAPHICS_BATCH_HEADER_BYTES
        || header.total_bytes as usize != bytes.len()
    {
        return Err(SUBMISSION_BAD_HEADER);
    }
    if header.packet_count == 0 || header.frame_sequence == 0 {
        return Err(SUBMISSION_BAD_SEQUENCE);
    }

    let table_end = GRAPHICS_BATCH_HEADER_BYTES
        .checked_add((header.packet_count as usize).checked_mul(GRAPHICS_BATCH_PACKET_BYTES)
            .ok_or(SUBMISSION_BAD_HEADER)?)
        .ok_or(SUBMISSION_BAD_HEADER)?;
    let mut expected_payload_offset = table_end;

    for index in 0..header.packet_count as usize {
        let packet_offset = GRAPHICS_BATCH_HEADER_BYTES
            .checked_add(index.checked_mul(GRAPHICS_BATCH_PACKET_BYTES).ok_or(SUBMISSION_BAD_HEADER)?)
            .ok_or(SUBMISSION_BAD_HEADER)?;
        let packet: GraphicsCommandPacket = read_payload(bytes, packet_offset)?;
        if packet.opcode != VALIDATED_DRAW_OPCODE || packet.flags != 0 {
            return Err(SUBMISSION_BAD_OPCODE);
        }
        let payload_offset = packet.payload_offset as usize;
        let payload_bytes = packet.payload_bytes as usize;
        if payload_offset != expected_payload_offset || payload_bytes == 0 {
            return Err(SUBMISSION_BAD_PAYLOAD);
        }
        let payload_end = payload_offset.checked_add(payload_bytes).ok_or(SUBMISSION_BAD_PAYLOAD)?;
        if payload_end > bytes.len() {
            return Err(SUBMISSION_BAD_PAYLOAD);
        }
        validate_draw_payload(bytes, payload_offset, payload_bytes)?;
        expected_payload_offset = payload_end;
    }

    if expected_payload_offset != bytes.len() {
        return Err(SUBMISSION_BAD_PAYLOAD);
    }
    Ok(validation)
}

/// Semantic draw-packet ABI entry point. Output is zeroed on every failure so
/// callers never accidentally consume a stale successful validation report.
///
/// # Safety
/// Input and output must be valid for their declared ranges and must not overlap.
pub unsafe fn peanuts_graphics_validate_submission_batch(
    data: *const u8,
    data_bytes: usize,
    output: *mut GraphicsBatchValidation,
) -> i32 {
    if output.is_null() {
        return BATCH_NULL_ARGUMENT;
    }
    if data.is_null() {
        unsafe { ptr::write_unaligned(output, GraphicsBatchValidation::default()) };
        return BATCH_NULL_ARGUMENT;
    }
    if input_output_overlap(data, data_bytes, output) {
        return BATCH_OVERLAPPING_ARGUMENTS;
    }
    unsafe { ptr::write_unaligned(output, GraphicsBatchValidation::default()) };
    if data_bytes < GRAPHICS_BATCH_HEADER_BYTES {
        return BATCH_SHORT_HEADER;
    }
    if data_bytes > GRAPHICS_BATCH_MAX_BYTES {
        return BATCH_BAD_SIZE;
    }
    let bytes = unsafe { slice::from_raw_parts(data, data_bytes) };
    match validate_graphics_submission_batch(bytes) {
        Ok(validation) => {
            unsafe { ptr::write_unaligned(output, validation) };
            BATCH_OK
        }
        Err(status) => status,
    }
}

pub fn abi_self_check() -> bool {
    mem::size_of::<GraphicsBatchHeader>() == GRAPHICS_BATCH_HEADER_BYTES
        && mem::size_of::<GraphicsCommandPacket>() == GRAPHICS_BATCH_PACKET_BYTES
        && mem::size_of::<GraphicsBatchValidation>() == 24
        && mem::size_of::<GraphicsDrawPayloadHeader>() == 64
        && mem::size_of::<GraphicsVertexBindingPayload>() == 32
        && mem::size_of::<GraphicsVertexAttributePayload>() == 32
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
    #[test]
    fn input_output_ranges_reject_overlap_and_accept_adjacent_regions() {
        assert!(super::ranges_overlap(100, 24, 120, 8));
        assert!(super::ranges_overlap(120, 8, 100, 24));
        assert!(!super::ranges_overlap(100, 20, 120, 8));
        assert!(!super::ranges_overlap(120, 8, 100, 20));
        assert!(super::ranges_overlap(usize::MAX - 2, 8, 0, 1));
    }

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

    fn valid_submission_batch(indexed: bool) -> Vec<u8> {
        let payload_bytes = mem::size_of::<GraphicsDrawPayloadHeader>()
            + mem::size_of::<GraphicsVertexBindingPayload>()
            + mem::size_of::<GraphicsVertexAttributePayload>();
        let table_end = GRAPHICS_BATCH_HEADER_BYTES + GRAPHICS_BATCH_PACKET_BYTES;
        let total_bytes = table_end + payload_bytes;
        let mut bytes = vec![0u8; total_bytes];

        let header = GraphicsBatchHeader {
            abi_version: GRAPHICS_BATCH_ABI_VERSION,
            header_bytes: GRAPHICS_BATCH_HEADER_BYTES as u32,
            total_bytes: total_bytes as u32,
            packet_count: 1,
            frame_sequence: 7,
        };
        let packet = GraphicsCommandPacket {
            opcode: VALIDATED_DRAW_OPCODE,
            flags: 0,
            payload_offset: table_end as u32,
            payload_bytes: payload_bytes as u32,
        };
        let draw = GraphicsDrawPayloadHeader {
            payload_version: DRAW_PAYLOAD_VERSION,
            subchannel: 0,
            topology: 3,
            raw_maxwell_topology: 3,
            draw_flags: if indexed { 1 } else { 0 },
            first_vertex_or_index: if indexed { 1 } else { 0 },
            element_count: 3,
            index_element_bytes: if indexed { 2 } else { 0 },
            binding_count: 1,
            attribute_count: 1,
            index_gpu_address: if indexed { 0x2000 } else { 0 },
            index_required_bytes: if indexed { 8 } else { 0 },
            compatibility_key: 0x1234,
        };
        let binding = GraphicsVertexBindingPayload {
            buffer_id: 0,
            stride_bytes: 12,
            flags: 0,
            divisor: 0,
            guest_gpu_address: 0x1000,
            required_bytes: if indexed { 36 } else { 36 },
        };
        let attribute = GraphicsVertexAttributePayload {
            attribute_index: 0,
            buffer_id: 0,
            offset_bytes: 0,
            backend_format: 4,
            raw_component_format: 1,
            raw_numeric_type: 1,
            byte_width: 12,
            flags: 0,
        };
        let mut cursor = 0;
        for raw in [
            unsafe { slice::from_raw_parts((&header as *const GraphicsBatchHeader).cast::<u8>(), mem::size_of_val(&header)) },
            unsafe { slice::from_raw_parts((&packet as *const GraphicsCommandPacket).cast::<u8>(), mem::size_of_val(&packet)) },
            unsafe { slice::from_raw_parts((&draw as *const GraphicsDrawPayloadHeader).cast::<u8>(), mem::size_of_val(&draw)) },
            unsafe { slice::from_raw_parts((&binding as *const GraphicsVertexBindingPayload).cast::<u8>(), mem::size_of_val(&binding)) },
            unsafe { slice::from_raw_parts((&attribute as *const GraphicsVertexAttributePayload).cast::<u8>(), mem::size_of_val(&attribute)) },
        ] {
            bytes[cursor..cursor + raw.len()].copy_from_slice(raw);
            cursor += raw.len();
        }
        bytes
    }

    fn write_packet(bytes: &mut [u8], packet: GraphicsCommandPacket) {
        bytes[GRAPHICS_BATCH_HEADER_BYTES..GRAPHICS_BATCH_HEADER_BYTES + GRAPHICS_BATCH_PACKET_BYTES]
            .copy_from_slice(unsafe {
                slice::from_raw_parts((&packet as *const GraphicsCommandPacket).cast::<u8>(),
                    mem::size_of::<GraphicsCommandPacket>())
            });
    }

    #[test]
    fn semantic_validator_accepts_valid_indexed_and_non_indexed_draws() {
        for indexed in [false, true] {
            let bytes = valid_submission_batch(indexed);
            let result = validate_graphics_submission_batch(&bytes).unwrap();
            assert_eq!(result.valid, 1);
            assert_eq!(result.packet_count, 1);
            assert_eq!(result.frame_sequence, 7);
        }
    }

    #[test]
    fn semantic_validator_rejects_unknown_opcode_gaps_and_trailing_bytes() {
        let mut bytes = valid_submission_batch(false);
        let mut packet: GraphicsCommandPacket = read_payload(&bytes, GRAPHICS_BATCH_HEADER_BYTES).unwrap();
        packet.opcode = 2;
        write_packet(&mut bytes, packet);
        assert_eq!(validate_graphics_submission_batch(&bytes), Err(SUBMISSION_BAD_OPCODE));

        bytes = valid_submission_batch(false);
        packet = read_payload(&bytes, GRAPHICS_BATCH_HEADER_BYTES).unwrap();
        // This shifted range is also out of bounds, so the envelope validator
        // must reject it before semantic gap validation.
        packet.payload_offset += 1;
        write_packet(&mut bytes, packet);
        assert_eq!(validate_graphics_batch(&bytes), Err(BATCH_BAD_PAYLOAD_RANGE));

        // Keep the range inside the byte buffer while preserving a one-byte
        // leading gap; this specifically exercises the semantic payload check.
        packet.payload_bytes -= 1;
        write_packet(&mut bytes, packet);
        assert_eq!(validate_graphics_submission_batch(&bytes), Err(SUBMISSION_BAD_PAYLOAD));

        bytes = valid_submission_batch(false);
        bytes.push(0);
        let total = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&total.to_ne_bytes());
        assert_eq!(validate_graphics_submission_batch(&bytes), Err(SUBMISSION_BAD_PAYLOAD));
    }

    #[test]
    fn semantic_validator_rejects_duplicate_bindings_and_attributes() {
        let mut bytes = valid_submission_batch(false);
        let draw_offset = GRAPHICS_BATCH_HEADER_BYTES + GRAPHICS_BATCH_PACKET_BYTES;
        let binding_offset = draw_offset + mem::size_of::<GraphicsDrawPayloadHeader>();
        let attribute_offset = binding_offset + mem::size_of::<GraphicsVertexBindingPayload>();
        let mut draw: GraphicsDrawPayloadHeader = read_payload(&bytes, draw_offset).unwrap();
        let binding: GraphicsVertexBindingPayload = read_payload(&bytes, binding_offset).unwrap();
        let attribute: GraphicsVertexAttributePayload = read_payload(&bytes, attribute_offset).unwrap();

        // Two separately serialized bindings with the same guest buffer ID.
        draw.binding_count = 2;
        let new_payload_bytes = mem::size_of::<GraphicsDrawPayloadHeader>()
            + 2 * mem::size_of::<GraphicsVertexBindingPayload>()
            + mem::size_of::<GraphicsVertexAttributePayload>();
        let mut duplicate_bindings = vec![0u8; GRAPHICS_BATCH_HEADER_BYTES
            + GRAPHICS_BATCH_PACKET_BYTES + new_payload_bytes];
        duplicate_bindings[..GRAPHICS_BATCH_HEADER_BYTES + GRAPHICS_BATCH_PACKET_BYTES]
            .copy_from_slice(&bytes[..GRAPHICS_BATCH_HEADER_BYTES + GRAPHICS_BATCH_PACKET_BYTES]);
        duplicate_bindings[draw_offset..draw_offset + mem::size_of_val(&draw)].copy_from_slice(unsafe {
            slice::from_raw_parts((&draw as *const GraphicsDrawPayloadHeader).cast::<u8>(), mem::size_of_val(&draw))
        });
        let second_binding_offset = binding_offset + mem::size_of::<GraphicsVertexBindingPayload>();
        for offset in [binding_offset, second_binding_offset] {
            duplicate_bindings[offset..offset + mem::size_of_val(&binding)].copy_from_slice(unsafe {
                slice::from_raw_parts((&binding as *const GraphicsVertexBindingPayload).cast::<u8>(), mem::size_of_val(&binding))
            });
        }
        let relocated_attribute_offset = second_binding_offset + mem::size_of::<GraphicsVertexBindingPayload>();
        duplicate_bindings[relocated_attribute_offset..relocated_attribute_offset + mem::size_of_val(&attribute)]
            .copy_from_slice(unsafe {
                slice::from_raw_parts((&attribute as *const GraphicsVertexAttributePayload).cast::<u8>(), mem::size_of_val(&attribute))
            });
        let mut packet: GraphicsCommandPacket = read_payload(&duplicate_bindings, GRAPHICS_BATCH_HEADER_BYTES).unwrap();
        packet.payload_bytes = new_payload_bytes as u32;
        write_packet(&mut duplicate_bindings, packet);
        let total = duplicate_bindings.len() as u32;
        duplicate_bindings[8..12].copy_from_slice(&total.to_ne_bytes());
        assert_eq!(validate_graphics_submission_batch(&duplicate_bindings), Err(SUBMISSION_BAD_BINDING));

        // Attribute IDs must also be unique even when both point at a valid binding.
        bytes = valid_submission_batch(false);
        draw = read_payload(&bytes, draw_offset).unwrap();
        draw.attribute_count = 2;
        let new_payload_bytes = mem::size_of::<GraphicsDrawPayloadHeader>()
            + mem::size_of::<GraphicsVertexBindingPayload>()
            + 2 * mem::size_of::<GraphicsVertexAttributePayload>();
        let mut duplicate_attributes = vec![0u8; GRAPHICS_BATCH_HEADER_BYTES
            + GRAPHICS_BATCH_PACKET_BYTES + new_payload_bytes];
        duplicate_attributes[..GRAPHICS_BATCH_HEADER_BYTES + GRAPHICS_BATCH_PACKET_BYTES]
            .copy_from_slice(&bytes[..GRAPHICS_BATCH_HEADER_BYTES + GRAPHICS_BATCH_PACKET_BYTES]);
        duplicate_attributes[draw_offset..draw_offset + mem::size_of_val(&draw)].copy_from_slice(unsafe {
            slice::from_raw_parts((&draw as *const GraphicsDrawPayloadHeader).cast::<u8>(), mem::size_of_val(&draw))
        });
        duplicate_attributes[binding_offset..binding_offset + mem::size_of_val(&binding)].copy_from_slice(unsafe {
            slice::from_raw_parts((&binding as *const GraphicsVertexBindingPayload).cast::<u8>(), mem::size_of_val(&binding))
        });
        let first_attribute_offset = binding_offset + mem::size_of::<GraphicsVertexBindingPayload>();
        for offset in [first_attribute_offset, first_attribute_offset + mem::size_of::<GraphicsVertexAttributePayload>()] {
            duplicate_attributes[offset..offset + mem::size_of_val(&attribute)].copy_from_slice(unsafe {
                slice::from_raw_parts((&attribute as *const GraphicsVertexAttributePayload).cast::<u8>(), mem::size_of_val(&attribute))
            });
        }
        packet = read_payload(&duplicate_attributes, GRAPHICS_BATCH_HEADER_BYTES).unwrap();
        packet.payload_bytes = new_payload_bytes as u32;
        write_packet(&mut duplicate_attributes, packet);
        let total = duplicate_attributes.len() as u32;
        duplicate_attributes[8..12].copy_from_slice(&total.to_ne_bytes());
        assert_eq!(validate_graphics_submission_batch(&duplicate_attributes), Err(SUBMISSION_BAD_ATTRIBUTE));

        bytes = valid_submission_batch(false);
        let attr_offset = draw_offset + mem::size_of::<GraphicsDrawPayloadHeader>()
            + mem::size_of::<GraphicsVertexBindingPayload>();
        let mut invalid_attribute: GraphicsVertexAttributePayload = read_payload(&bytes, attr_offset).unwrap();
        invalid_attribute.buffer_id = 15;
        bytes[attr_offset..attr_offset + mem::size_of_val(&invalid_attribute)].copy_from_slice(unsafe {
            slice::from_raw_parts((&invalid_attribute as *const GraphicsVertexAttributePayload).cast::<u8>(), mem::size_of_val(&invalid_attribute))
        });
        assert_eq!(validate_graphics_submission_batch(&bytes), Err(SUBMISSION_BAD_ATTRIBUTE));
    }
    #[test]
    fn semantic_validator_rejects_inconsistent_index_and_vertex_ranges() {
        let mut bytes = valid_submission_batch(true);
        let draw_offset = GRAPHICS_BATCH_HEADER_BYTES + GRAPHICS_BATCH_PACKET_BYTES;
        let mut draw: GraphicsDrawPayloadHeader = read_payload(&bytes, draw_offset).unwrap();
        draw.index_required_bytes = 6;
        bytes[draw_offset..draw_offset + mem::size_of_val(&draw)].copy_from_slice(unsafe {
            slice::from_raw_parts((&draw as *const GraphicsDrawPayloadHeader).cast::<u8>(), mem::size_of_val(&draw))
        });
        assert_eq!(validate_graphics_submission_batch(&bytes), Err(SUBMISSION_BAD_RANGE));

        bytes = valid_submission_batch(false);
        let binding_offset = draw_offset + mem::size_of::<GraphicsDrawPayloadHeader>();
        let mut binding: GraphicsVertexBindingPayload = read_payload(&bytes, binding_offset).unwrap();
        binding.required_bytes = 24;
        bytes[binding_offset..binding_offset + mem::size_of_val(&binding)].copy_from_slice(unsafe {
            slice::from_raw_parts((&binding as *const GraphicsVertexBindingPayload).cast::<u8>(), mem::size_of_val(&binding))
        });
        assert_eq!(validate_graphics_submission_batch(&bytes), Err(SUBMISSION_BAD_RANGE));
    }

    #[test]
    fn c_abi_initializes_output_report_on_failure() {
        let mut output = GraphicsBatchValidation {
            valid: 99,
            abi_version: 99,
            packet_count: 99,
            total_bytes: 99,
            frame_sequence: 99,
        };
        let status = unsafe {
            peanuts_graphics_validate_command_batch(
                core::ptr::null(),
                GRAPHICS_BATCH_HEADER_BYTES,
                &mut output,
            )
        };
        assert_eq!(status, BATCH_NULL_ARGUMENT);
        assert_eq!(output, GraphicsBatchValidation::default());
        assert!(abi_self_check());
    }

}
