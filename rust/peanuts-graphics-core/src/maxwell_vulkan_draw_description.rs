//! Rust-owned guest Maxwell draw-input and GPU-resource description builder.
//!
//! The builder consumes the immutable draw-time register snapshots emitted by
//! the process-owned command processor. It resolves exact guest GPU-VA
//! allocations and content revisions, reads bounded guest index data to derive
//! vertex fetch ranges, and emits backend-neutral input descriptions. It does
//! not create Vulkan objects or interpret unresolved render-target semantics.

use crate::guest_gpu_memory_map::{GuestGpuBufferIdentity, GuestGpuMemoryWriteRequest};
use crate::maxwell_b_state_core::{IndexElementSize, VertexStreamState};
use crate::maxwell_command_processor::MaxwellDrawEvent;
use crate::maxwell_render_state::MaxwellRenderStateSnapshot;
use crate::maxwell_shader_state::MaxwellShaderSubchannelState;
use crate::maxwell_texture_state::MaxwellTextureSubchannelState;
use crate::maxwell_render_state::MaxwellRenderTargetState;
use crate::maxwell_vertex_format::{
    component_byte_width, map_vertex_format, BackendTopology, BackendVertexFormat,
};

pub const MAXIMUM_INDEX_READ_BYTES: usize = 4 * 1024 * 1024;
pub const MAXIMUM_VERTEX_ATTRIBUTES: usize = 32;
pub const MAXIMUM_VERTEX_BINDINGS: usize = 16;

pub trait GuestGpuMemoryReader {
    type Error;

    /// Manager/process pair that scopes guest GPU allocations to one title session.
    fn session_identity(&self) -> (u64, u64);

    fn identity_and_revision(
        &self,
        gpu_va: u64,
        byte_len: usize,
    ) -> Result<(GuestGpuBufferIdentity, u64), Self::Error>;

    /// Copies one exact guest range after checking the expected mapping
    /// generation. Returns the revision observed while copying.
    fn read_with_identity_and_revision(
        &self,
        gpu_va: u64,
        expected: GuestGpuBufferIdentity,
        output: &mut [u8],
    ) -> Result<u64, Self::Error>;
}

/// Writable counterpart used only for Vulkan render-target readback. The
/// implementation must validate mapping identity/generation and bump the
/// owning guest-memory revision after a successful write.
pub trait GuestGpuMemoryWriter: GuestGpuMemoryReader {
    fn write_with_expected_identity_and_revision(
        &mut self,
        gpu_va: u64,
        expected: GuestGpuBufferIdentity,
        expected_revision: u64,
        input: &[u8],
    ) -> Result<u64, Self::Error>;

    /// Commit a set of guest target writes. Implementations with process-level
    /// locking should override this and prevalidate the complete set before
    /// writing any member; the default preserves compatibility for readers
    /// that can only provide per-range writes.
    fn write_batch_with_expected_identity_and_revision(
        &mut self,
        writes: &[GuestGpuMemoryWriteRequest<'_>],
    ) -> Result<(), Self::Error> {
        for write in writes {
            self.write_with_expected_identity_and_revision(
                write.gpu_virtual_address,
                write.identity,
                write.expected_revision,
                write.bytes,
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellVulkanDrawDescriptionError<E> {
    InvalidSubchannel,
    EmptyDraw,
    UnsupportedTopology,
    MissingIndexState,
    InvalidIndexElementSize,
    IndexArithmeticOverflow,
    IndexRangeExceedsLimit,
    IndexReadLimitExceeded,
    IndexMemoryIdentityMismatch,
    GuestMemoryChanged,
    InvalidVertexAttribute(u8),
    UnsupportedVertexFormat(u8),
    InvalidVertexStream(u8),
    InstancedVertexStreamUnsupported(u8),
    VertexFetchOutOfBounds(u8),
    NoActiveVertexAttributes,
    GuestMemory(E),
    AllocationFailure,
    ProcessState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellVulkanVertexBinding {
    pub buffer_id: u8,
    pub stride_bytes: u32,
    pub gpu_address: u64,
    pub instanced: bool,
    pub divisor: u32,
    pub required_bytes: u64,
    pub identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellVulkanVertexAttribute {
    pub attribute_index: u8,
    pub buffer_id: u8,
    pub offset_bytes: u16,
    pub raw_component_format: u8,
    pub raw_numeric_type: u8,
    pub byte_width: u8,
    pub backend_format: BackendVertexFormat,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellVulkanIndexBinding {
    pub gpu_address: u64,
    pub required_bytes: u64,
    pub element_bytes: u8,
    pub identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
    pub minimum_referenced_vertex: u32,
    pub maximum_referenced_vertex: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MaxwellVulkanDrawDescription {
    pub subchannel: u8,
    pub raw_topology: u8,
    pub topology: BackendTopology,
    pub first_vertex_or_index: u32,
    pub element_count: u32,
    pub indexed: bool,
    pub instance_subsequent: bool,
    pub render_state: MaxwellRenderStateSnapshot,
    pub render_target_state: MaxwellRenderTargetState,
    pub shader_state: MaxwellShaderSubchannelState,
    pub texture_state: MaxwellTextureSubchannelState,
    pub bindings: Vec<MaxwellVulkanVertexBinding>,
    pub attributes: Vec<MaxwellVulkanVertexAttribute>,
    pub index: Option<MaxwellVulkanIndexBinding>,
    pub compatibility_key: u64,
}

fn index_element_bytes(size: IndexElementSize) -> u8 {
    match size {
        IndexElementSize::UInt8 => 1,
        IndexElementSize::UInt16 => 2,
        IndexElementSize::UInt32 => 4,
    }
}

fn decode_index(bytes: &[u8], element_bytes: u8) -> Option<u32> {
    match element_bytes {
        1 => Some(u32::from(*bytes.first()?)),
        2 => Some(u32::from(u16::from_le_bytes(bytes.get(..2)?.try_into().ok()?))),
        4 => Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?)),
        _ => None,
    }
}

fn same_allocation(a: GuestGpuBufferIdentity, b: GuestGpuBufferIdentity) -> bool {
    a.memory_handle == b.memory_handle
        && a.allocation_generation == b.allocation_generation
}

fn hash_byte(hash: &mut u64, value: u8) {
    *hash ^= u64::from(value);
    *hash = hash.wrapping_mul(1_099_511_628_211);
}

fn hash_word(hash: &mut u64, value: u32) {
    for shift in [0, 8, 16, 24] {
        hash_byte(hash, (value >> shift) as u8);
    }
}

fn compatibility_key(
    raw_topology: u8,
    topology: BackendTopology,
    indexed: bool,
    index_element_bytes: u8,
    bindings: &[MaxwellVulkanVertexBinding],
    attributes: &[MaxwellVulkanVertexAttribute],
) -> u64 {
    let mut hash = 1_469_598_103_934_665_603u64;
    hash_byte(&mut hash, raw_topology);
    hash_word(&mut hash, topology as u32);
    hash_byte(&mut hash, u8::from(indexed));
    hash_byte(&mut hash, index_element_bytes);
    hash_word(&mut hash, bindings.len() as u32);
    for binding in bindings {
        hash_byte(&mut hash, binding.buffer_id);
        hash_word(&mut hash, binding.stride_bytes);
        hash_byte(&mut hash, u8::from(binding.instanced));
        hash_word(&mut hash, binding.divisor);
    }
    hash_word(&mut hash, attributes.len() as u32);
    for attribute in attributes {
        hash_byte(&mut hash, attribute.attribute_index);
        hash_byte(&mut hash, attribute.buffer_id);
        hash_word(&mut hash, u32::from(attribute.offset_bytes));
        hash_byte(&mut hash, attribute.backend_format as u8);
    }
    hash
}

fn build_index_binding<R: GuestGpuMemoryReader>(
    event: &MaxwellDrawEvent,
    reader: &R,
) -> Result<(MaxwellVulkanIndexBinding, u32, u32), MaxwellVulkanDrawDescriptionError<R::Error>> {
    if !event.index.addressValid || !event.index.limitValid || !event.index.sizeValid
        || event.index.limitAddress <= event.index.address
    {
        return Err(MaxwellVulkanDrawDescriptionError::MissingIndexState);
    }
    let element_bytes = index_element_bytes(event.index.elementSize);
    let first_plus_count = u64::from(event.first).checked_add(u64::from(event.count))
        .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;
    let required_bytes = first_plus_count.checked_mul(u64::from(element_bytes))
        .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;
    let buffer_bytes = event.index.limitAddress - event.index.address;
    if required_bytes == 0 || required_bytes > buffer_bytes {
        return Err(MaxwellVulkanDrawDescriptionError::IndexRangeExceedsLimit);
    }
    let read_bytes_u64 = u64::from(event.count).checked_mul(u64::from(element_bytes))
        .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;
    let read_bytes = usize::try_from(read_bytes_u64)
        .map_err(|_| MaxwellVulkanDrawDescriptionError::IndexReadLimitExceeded)?;
    if read_bytes == 0 || read_bytes > MAXIMUM_INDEX_READ_BYTES {
        return Err(MaxwellVulkanDrawDescriptionError::IndexReadLimitExceeded);
    }
    let first_byte_offset = u64::from(event.first).checked_mul(u64::from(element_bytes))
        .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;
    let read_address = event.index.address.checked_add(first_byte_offset)
        .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;

    // Resolve the full bound prefix for the Vulkan index binding, plus the
    // exact byte range read for min/max calculation. They must refer to the
    // same guest allocation generation and expected relative offset.
    let binding_len = usize::try_from(required_bytes)
        .map_err(|_| MaxwellVulkanDrawDescriptionError::IndexRangeExceedsLimit)?;
    let (binding_identity, binding_revision) = reader
        .identity_and_revision(event.index.address, binding_len)
        .map_err(MaxwellVulkanDrawDescriptionError::GuestMemory)?;
    let (read_identity, read_revision) = reader
        .identity_and_revision(read_address, read_bytes)
        .map_err(MaxwellVulkanDrawDescriptionError::GuestMemory)?;
    let expected_read_offset = binding_identity.allocation_offset
        .checked_add(first_byte_offset)
        .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;
    if !same_allocation(binding_identity, read_identity)
        || read_identity.allocation_offset != expected_read_offset
    {
        return Err(MaxwellVulkanDrawDescriptionError::IndexMemoryIdentityMismatch);
    }

    let mut index_data = Vec::new();
    index_data.try_reserve_exact(read_bytes)
        .map_err(|_| MaxwellVulkanDrawDescriptionError::AllocationFailure)?;
    index_data.resize(read_bytes, 0);
    let copied_revision = reader
        .read_with_identity_and_revision(read_address, read_identity, &mut index_data)
        .map_err(MaxwellVulkanDrawDescriptionError::GuestMemory)?;
    if copied_revision != read_revision {
        return Err(MaxwellVulkanDrawDescriptionError::GuestMemoryChanged);
    }
    let (binding_identity_after, binding_revision_after) = reader
        .identity_and_revision(event.index.address, binding_len)
        .map_err(MaxwellVulkanDrawDescriptionError::GuestMemory)?;
    if binding_identity_after != binding_identity || binding_revision_after != binding_revision {
        return Err(MaxwellVulkanDrawDescriptionError::GuestMemoryChanged);
    }

    let mut minimum = u32::MAX;
    let mut maximum = 0u32;
    for chunk in index_data.chunks_exact(usize::from(element_bytes)) {
        let value = decode_index(chunk, element_bytes)
            .ok_or(MaxwellVulkanDrawDescriptionError::InvalidIndexElementSize)?;
        minimum = minimum.min(value);
        maximum = maximum.max(value);
    }
    if minimum == u32::MAX {
        return Err(MaxwellVulkanDrawDescriptionError::EmptyDraw);
    }
    Ok((
        MaxwellVulkanIndexBinding {
            gpu_address: event.index.address,
            required_bytes,
            element_bytes,
            identity: binding_identity,
            content_revision: binding_revision,
            minimum_referenced_vertex: minimum,
            maximum_referenced_vertex: maximum,
        },
        minimum,
        maximum,
    ))
}

/// Build the validated vertex/index input description for one immutable
/// Maxwell draw event. A successful result means every referenced guest range
/// was resolved against one exact allocation generation/revision; it does not
/// mean a compatible graphics shader/pipeline or render target exists.
pub fn build_maxwell_vulkan_draw_description<R: GuestGpuMemoryReader>(
    event: &MaxwellDrawEvent,
    reader: &R,
) -> Result<MaxwellVulkanDrawDescription, MaxwellVulkanDrawDescriptionError<R::Error>> {
    if event.subchannel >= 8 {
        return Err(MaxwellVulkanDrawDescriptionError::InvalidSubchannel);
    }
    if event.count == 0 {
        return Err(MaxwellVulkanDrawDescriptionError::EmptyDraw);
    }
    if event.topology == BackendTopology::Unsupported {
        return Err(MaxwellVulkanDrawDescriptionError::UnsupportedTopology);
    }

    let index = if event.indexed() {
        Some(build_index_binding(event, reader)?.0)
    } else {
        None
    };
    let (first_vertex, vertex_count) = match index {
        Some(value) => (
            value.minimum_referenced_vertex,
            value.maximum_referenced_vertex
                .checked_sub(value.minimum_referenced_vertex)
                .and_then(|span| span.checked_add(1))
                .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?,
        ),
        None => (event.first, event.count),
    };
    let last_vertex = first_vertex.checked_add(vertex_count.saturating_sub(1))
        .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;

    // Per-buffer requirements are accumulated before any GPU mapping is
    // accepted, ensuring two attributes sharing a stream use one full extent.
    let mut required_by_stream: [u64; MAXIMUM_VERTEX_BINDINGS] = [0; MAXIMUM_VERTEX_BINDINGS];
    let mut active_by_stream: [bool; MAXIMUM_VERTEX_BINDINGS] = [false; MAXIMUM_VERTEX_BINDINGS];
    let mut attributes = Vec::new();
    attributes.try_reserve(MAXIMUM_VERTEX_ATTRIBUTES)
        .map_err(|_| MaxwellVulkanDrawDescriptionError::AllocationFailure)?;

    let mut active_attributes = 0usize;
    for (attribute_index, attribute) in event.vertex_attributes.iter().enumerate() {
        if !attribute.valid || !attribute.active {
            continue;
        }
        active_attributes += 1;
        if usize::from(attribute.bufferId) >= MAXIMUM_VERTEX_BINDINGS {
            return Err(MaxwellVulkanDrawDescriptionError::InvalidVertexAttribute(attribute_index as u8));
        }
        let stream = event.vertex_streams[usize::from(attribute.bufferId)];
        if !stream.formatValid || !stream.enabled || !stream.addressValid
            || !stream.limitValid || stream.limitAddress < stream.address
            || stream.stride == 0 || attribute.numericType == 0
            || attribute.numericType > 7
        {
            return Err(MaxwellVulkanDrawDescriptionError::InvalidVertexStream(attribute.bufferId));
        }
        if !stream.perInstanceValid
            || (stream.perInstance && (!stream.divisorValid || stream.divisor == 0))
        {
            return Err(MaxwellVulkanDrawDescriptionError::InvalidVertexStream(attribute.bufferId));
        }
        if stream.perInstance {
            return Err(MaxwellVulkanDrawDescriptionError::InstancedVertexStreamUnsupported(attribute.bufferId));
        }

        let width = component_byte_width(attribute.componentFormat);
        if width == 0 {
            return Err(MaxwellVulkanDrawDescriptionError::InvalidVertexAttribute(attribute_index as u8));
        }
        let backend_format = map_vertex_format(
            attribute.componentFormat,
            attribute.numericType,
            attribute.swapRedBlue,
        );
        if backend_format == BackendVertexFormat::Unsupported {
            return Err(MaxwellVulkanDrawDescriptionError::UnsupportedVertexFormat(attribute_index as u8));
        }
        let attribute_end = u64::from(attribute.offset).checked_add(u64::from(width))
            .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;
        if attribute_end > u64::from(stream.stride) {
            return Err(MaxwellVulkanDrawDescriptionError::InvalidVertexAttribute(attribute_index as u8));
        }
        let last_byte_end = u64::from(last_vertex).checked_mul(u64::from(stream.stride))
            .and_then(|base| base.checked_add(attribute_end))
            .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;
        if last_byte_end == 0 || last_byte_end - 1 > stream.limitAddress.saturating_sub(stream.address) {
            return Err(MaxwellVulkanDrawDescriptionError::VertexFetchOutOfBounds(attribute.bufferId));
        }
        let gpu_end = stream.address.checked_add(last_byte_end - 1)
            .ok_or(MaxwellVulkanDrawDescriptionError::IndexArithmeticOverflow)?;
        if gpu_end > stream.limitAddress {
            return Err(MaxwellVulkanDrawDescriptionError::VertexFetchOutOfBounds(attribute.bufferId));
        }

        let index = usize::from(attribute.bufferId);
        if active_by_stream[index] {
            let previous = event.vertex_streams[index];
            if previous.address != stream.address || previous.stride != stream.stride {
                return Err(MaxwellVulkanDrawDescriptionError::InvalidVertexStream(attribute.bufferId));
            }
        }
        active_by_stream[index] = true;
        required_by_stream[index] = required_by_stream[index].max(last_byte_end);
        attributes.push(MaxwellVulkanVertexAttribute {
            attribute_index: attribute_index as u8,
            buffer_id: attribute.bufferId,
            offset_bytes: attribute.offset,
            raw_component_format: attribute.componentFormat,
            raw_numeric_type: attribute.numericType,
            byte_width: width,
            backend_format,
        });
    }

    if active_attributes == 0 {
        return Err(MaxwellVulkanDrawDescriptionError::NoActiveVertexAttributes);
    }

    let mut bindings = Vec::new();
    bindings.try_reserve(MAXIMUM_VERTEX_BINDINGS)
        .map_err(|_| MaxwellVulkanDrawDescriptionError::AllocationFailure)?;
    for buffer_id in 0..MAXIMUM_VERTEX_BINDINGS {
        if !active_by_stream[buffer_id] {
            continue;
        }
        let stream: VertexStreamState = event.vertex_streams[buffer_id];
        let required_bytes = usize::try_from(required_by_stream[buffer_id])
            .map_err(|_| MaxwellVulkanDrawDescriptionError::VertexFetchOutOfBounds(buffer_id as u8))?;
        let (identity, content_revision) = reader
            .identity_and_revision(stream.address, required_bytes)
            .map_err(MaxwellVulkanDrawDescriptionError::GuestMemory)?;
        bindings.push(MaxwellVulkanVertexBinding {
            buffer_id: buffer_id as u8,
            stride_bytes: stream.stride,
            gpu_address: stream.address,
            instanced: stream.perInstance,
            divisor: if stream.divisorValid { stream.divisor } else { 1 },
            required_bytes: required_by_stream[buffer_id],
            identity,
            content_revision,
        });
    }

    let index_bytes = index.map(|value| value.element_bytes).unwrap_or(0);
    let raw_primitive = event.raw_topology;
    let compatibility_key = compatibility_key(
        raw_primitive,
        event.topology,
        event.indexed(),
        index_bytes,
        &bindings,
        &attributes,
    );

    Ok(MaxwellVulkanDrawDescription {
        subchannel: event.subchannel,
        raw_topology: raw_primitive,
        topology: event.topology,
        first_vertex_or_index: event.first,
        element_count: event.count,
        indexed: event.indexed(),
        instance_subsequent: event.instance_subsequent != 0,
        render_state: event.render_state,
        render_target_state: event.render_target_state,
        shader_state: event.shader_state,
        texture_state: event.texture_state,
        bindings,
        attributes,
        index,
        compatibility_key,
    })
}

pub const fn abi_self_check() -> bool {
    MAXIMUM_INDEX_READ_BYTES == 4 * 1024 * 1024
        && MAXIMUM_VERTEX_ATTRIBUTES == 32
        && MAXIMUM_VERTEX_BINDINGS == 16
        && core::mem::size_of::<MaxwellVulkanVertexBinding>() == 64
        && core::mem::size_of::<MaxwellVulkanVertexAttribute>() == 8
        && core::mem::size_of::<MaxwellVulkanIndexBinding>() == 64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_b_state_core::{IndexBufferState, IndexElementSize, VertexAttributeState, VertexStreamState};
    use crate::maxwell_command_processor::{MaxwellDrawEvent, MaxwellDrawKind};

    #[derive(Clone)]
    struct FakeAllocation {
        base: u64,
        bytes: Vec<u8>,
        identity: GuestGpuBufferIdentity,
        revision: u64,
    }
    struct FakeReader {
        allocations: Vec<FakeAllocation>,
    }
    impl GuestGpuMemoryReader for FakeReader {
        type Error = ();
        fn session_identity(&self) -> (u64, u64) { (1, 1) }
        fn identity_and_revision(&self, gpu_va: u64, byte_len: usize) -> Result<(GuestGpuBufferIdentity,u64),Self::Error> {
            let len = byte_len as u64;
            let a = self.allocations.iter().find(|a| {
                gpu_va >= a.base && gpu_va.checked_add(len).is_some_and(|e| e <= a.base + a.bytes.len() as u64)
            }).ok_or(())?;
            let mut identity=a.identity;
            identity.allocation_offset += gpu_va-a.base;
            Ok((identity,a.revision))
        }
        fn read_with_identity_and_revision(&self,gpu_va:u64,expected:GuestGpuBufferIdentity,out:&mut[u8])->Result<u64,Self::Error>{
            let a=self.allocations.iter().find(|a| {
                expected.memory_handle==a.identity.memory_handle && expected.allocation_generation==a.identity.allocation_generation &&
                gpu_va>=a.base && gpu_va.checked_add(out.len() as u64).is_some_and(|e|e<=a.base+a.bytes.len() as u64) &&
                expected.allocation_offset==a.identity.allocation_offset+(gpu_va-a.base)
            }).ok_or(())?;
            let start=(gpu_va-a.base) as usize;
            out.copy_from_slice(a.bytes.get(start..start+out.len()).ok_or(())?);
            Ok(a.revision)
        }
    }

    fn base_event(indexed: bool) -> MaxwellDrawEvent {
        let mut streams = [VertexStreamState::default();16];
        streams[0] = VertexStreamState {
            address: 0x2000, limitAddress: 0x2fff, stride: 12, enabled: true,
            formatValid: true, addressValid: true, limitValid: true,
            perInstanceValid: true, ..VertexStreamState::default()
        };
        let mut attributes = [VertexAttributeState::default();32];
        attributes[0] = VertexAttributeState {
            bufferId: 0, componentFormat: 0x02, numericType: 7, offset: 0,
            active: true, valid: true, ..VertexAttributeState::default()
        };
        MaxwellDrawEvent {
            subchannel: 0, kind: if indexed { MaxwellDrawKind::Indexed } else { MaxwellDrawKind::Arrays },
            raw_topology: 4,
            first: if indexed { 1 } else { 2 }, count: 3,
            topology: BackendTopology::TriangleList, instance_subsequent: 0,
            index: IndexBufferState {
                address: 0x1000, limitAddress: 0x1100, elementSize: IndexElementSize::UInt16,
                addressValid: indexed, limitValid: indexed, sizeValid: indexed,
                ..IndexBufferState::default()
            },
            vertex_streams: streams, vertex_attributes: attributes,
            render_state: MaxwellRenderStateSnapshot::default(),
            render_target_state: MaxwellRenderTargetState::default(),
            shader_state: MaxwellShaderSubchannelState::default(),
            texture_state: MaxwellTextureSubchannelState::default(),
            pipeline_state: crate::maxwell_pipeline_state::MaxwellSubchannelPipelineState::default(),
        }
    }

    fn reader() -> FakeReader {
        let mut indices=vec![0u8;256];
        indices[2..4].copy_from_slice(&1u16.to_le_bytes());
        indices[4..6].copy_from_slice(&5u16.to_le_bytes());
        indices[6..8].copy_from_slice(&3u16.to_le_bytes());
        FakeReader {
            allocations: vec![
                FakeAllocation {base:0x1000,bytes:indices,identity:GuestGpuBufferIdentity{memory_handle:1,allocation_generation:1,allocation_offset:0},revision:11},
                FakeAllocation {base:0x2000,bytes:vec![0;4096],identity:GuestGpuBufferIdentity{memory_handle:2,allocation_generation:4,allocation_offset:0},revision:19},
            ]
        }
    }

    #[test]
    fn builds_checked_nonindexed_vertex_input_ranges() {
        let desc=build_maxwell_vulkan_draw_description(&base_event(false),&reader()).unwrap();
        assert!(!desc.indexed);
        assert_eq!(desc.bindings.len(),1);
        assert_eq!(desc.bindings[0].required_bytes,60);
        assert_eq!(desc.bindings[0].identity.memory_handle,2);
        assert_eq!(desc.attributes[0].backend_format,BackendVertexFormat::R32G32B32_SFLOAT);
        assert!(desc.compatibility_key!=0);
    }

    #[test]
    fn indexed_draw_reads_guest_indices_and_uses_maximum_vertex_extent() {
        let desc=build_maxwell_vulkan_draw_description(&base_event(true),&reader()).unwrap();
        assert!(desc.indexed);
        let index=desc.index.unwrap();
        assert_eq!((index.minimum_referenced_vertex,index.maximum_referenced_vertex),(1,5));
        assert_eq!(index.required_bytes,8);
        assert_eq!(desc.bindings[0].required_bytes,72);
        assert_eq!(desc.index.unwrap().content_revision,11);
    }

    #[test]
    fn rejects_unmapped_index_data_and_unsupported_vertex_inputs() {
        let mut bad_reader=reader();
        bad_reader.allocations.retain(|a|a.identity.memory_handle!=1);
        assert!(matches!(
            build_maxwell_vulkan_draw_description(&base_event(true),&bad_reader),
            Err(MaxwellVulkanDrawDescriptionError::GuestMemory(()))
        ));
        let mut missing_divisor = base_event(false);
        missing_divisor.vertex_streams[0].perInstance = true;
        assert!(matches!(
            build_maxwell_vulkan_draw_description(&missing_divisor, &reader()),
            Err(MaxwellVulkanDrawDescriptionError::InvalidVertexStream(0))
        ));
        let mut event = base_event(false);
        event.vertex_streams[0].perInstance = true;
        event.vertex_streams[0].divisorValid = true;
        event.vertex_streams[0].divisor = 1;
        assert!(matches!(
            build_maxwell_vulkan_draw_description(&event, &reader()),
            Err(MaxwellVulkanDrawDescriptionError::InstancedVertexStreamUnsupported(0))
        ));
    }
}
