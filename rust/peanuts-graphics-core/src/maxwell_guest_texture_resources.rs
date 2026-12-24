//! Guest-memory resolution for Maxwell TIC/TSC descriptor pairs.
//!
//! The command stream captures pool base/limit state per draw. The shader
//! translation layer supplies separate TIC and TSC indices; this module never
//! assumes the indices are equal. Descriptor bytes are copied only after exact
//! guest mapping identity/revision validation.

use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use crate::maxwell_texture_desc::{MaxwellTicDescriptor, MaxwellTscDescriptor, TextureDescError};
use crate::maxwell_texture_state::MaxwellTextureSubchannelState;
use crate::maxwell_vulkan_draw_description::GuestGpuMemoryReader;

pub const MAX_GUEST_TEXTURE_DESCRIPTOR_PAIRS: usize = 64;
pub const MAXWELL_TIC_DESCRIPTOR_BYTES: usize = 32;
pub const MAXWELL_TSC_DESCRIPTOR_BYTES: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestTextureDescriptorIndex {
    pub texture_index: u16,
    pub sampler_index: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuestTextureDescriptorSnapshot {
    pub index: GuestTextureDescriptorIndex,
    pub tic_gpu_va: u64,
    pub tsc_gpu_va: u64,
    pub tic_identity: GuestGpuBufferIdentity,
    pub tsc_identity: GuestGpuBufferIdentity,
    pub tic_revision: u64,
    pub tsc_revision: u64,
    pub tic: MaxwellTicDescriptor,
    pub tsc: MaxwellTscDescriptor,
}

#[derive(Debug, PartialEq)]
pub enum GuestTextureResourceError<E> {
    TooManyDescriptors,
    DuplicateDescriptorIndex,
    MissingTexturePool,
    MissingSamplerPool,
    TextureIndexOutOfRange(u16),
    SamplerIndexOutOfRange(u16),
    GuestMemory(E),
    GuestMemoryChanged,
    DescriptorParse(TextureDescError),
    AllocationFailure,
}

fn read_exact_descriptor<R: GuestGpuMemoryReader>(
    reader: &R,
    gpu_va: u64,
) -> Result<([u8; 32], GuestGpuBufferIdentity, u64), GuestTextureResourceError<R::Error>> {
    let (identity, expected_revision) = reader
        .identity_and_revision(gpu_va, 32)
        .map_err(GuestTextureResourceError::GuestMemory)?;
    let mut bytes = [0u8; 32];
    let observed_revision = reader
        .read_with_identity_and_revision(gpu_va, identity, &mut bytes)
        .map_err(GuestTextureResourceError::GuestMemory)?;
    if observed_revision != expected_revision {
        return Err(GuestTextureResourceError::GuestMemoryChanged);
    }
    Ok((bytes, identity, observed_revision))
}

/// Resolve exactly the descriptor pairs requested by the shader/resource
/// mapper. TIC and TSC indices are intentionally independent.
pub fn read_guest_texture_descriptor_pairs<R: GuestGpuMemoryReader>(
    state: &MaxwellTextureSubchannelState,
    indices: &[GuestTextureDescriptorIndex],
    reader: &R,
) -> Result<Vec<GuestTextureDescriptorSnapshot>, GuestTextureResourceError<R::Error>> {
    if indices.len() > MAX_GUEST_TEXTURE_DESCRIPTOR_PAIRS {
        return Err(GuestTextureResourceError::TooManyDescriptors);
    }
    if indices.is_empty() {
        return Ok(Vec::new());
    }
    if !state.texture_header_pool.address_valid() {
        return Err(GuestTextureResourceError::MissingTexturePool);
    }
    if !state.texture_sampler_pool.address_valid() {
        return Err(GuestTextureResourceError::MissingSamplerPool);
    }

    let mut seen = std::collections::BTreeSet::new();
    let mut snapshots = Vec::new();
    snapshots.try_reserve_exact(indices.len())
        .map_err(|_| GuestTextureResourceError::AllocationFailure)?;

    for index in indices {
        if !seen.insert((index.texture_index, index.sampler_index)) {
            return Err(GuestTextureResourceError::DuplicateDescriptorIndex);
        }
        let tic_va = state.texture_header_pool
            .descriptor_gpu_va(u32::from(index.texture_index), MAXWELL_TIC_DESCRIPTOR_BYTES as u32)
            .ok_or(GuestTextureResourceError::TextureIndexOutOfRange(index.texture_index))?;
        let tsc_va = state.texture_sampler_pool
            .descriptor_gpu_va(u32::from(index.sampler_index), MAXWELL_TSC_DESCRIPTOR_BYTES as u32)
            .ok_or(GuestTextureResourceError::SamplerIndexOutOfRange(index.sampler_index))?;

        let (tic_bytes, tic_identity, tic_revision) = read_exact_descriptor(reader, tic_va)?;
        let (tsc_bytes, tsc_identity, tsc_revision) = read_exact_descriptor(reader, tsc_va)?;
        let tic = MaxwellTicDescriptor::parse_bytes(&tic_bytes)
            .map_err(GuestTextureResourceError::DescriptorParse)?;
        let tsc = MaxwellTscDescriptor::parse_bytes(&tsc_bytes)
            .map_err(GuestTextureResourceError::DescriptorParse)?;
        snapshots.push(GuestTextureDescriptorSnapshot {
            index: *index,
            tic_gpu_va: tic_va,
            tsc_gpu_va: tsc_va,
            tic_identity,
            tsc_identity,
            tic_revision,
            tsc_revision,
            tic,
            tsc,
        });
    }
    Ok(snapshots)
}

/// Static budget and descriptor-size contract for this resolver.
pub const fn abi_self_check() -> bool {
    MAX_GUEST_TEXTURE_DESCRIPTOR_PAIRS == 64
        && MAXWELL_TIC_DESCRIPTOR_BYTES == 32
        && MAXWELL_TSC_DESCRIPTOR_BYTES == 32
}
