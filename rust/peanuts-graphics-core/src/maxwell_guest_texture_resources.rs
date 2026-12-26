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
use crate::maxwell_vulkan_graphics_pipeline::GuestSampledTextureBinding;

pub const MAX_GUEST_TEXTURE_DESCRIPTOR_PAIRS: usize = 64;
pub const MAXWELL_TIC_DESCRIPTOR_BYTES: usize = 32;
pub const MAXWELL_TSC_DESCRIPTOR_BYTES: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestTextureDescriptorIndex {
    /// SPIR-V descriptor binding (set = 1, binding = shader_slot).
    pub shader_slot: u16,
    /// TIC pool index. Kept independent from the sampler index.
    pub texture_index: u16,
    /// TSC pool index. Kept independent from the texture index.
    pub sampler_index: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuestTextureDescriptorSnapshot {
    pub index: GuestTextureDescriptorIndex,
    pub session_identity: (u64, u64),
    pub tic_gpu_va: u64,
    pub tsc_gpu_va: u64,
    pub tic_identity: GuestGpuBufferIdentity,
    pub tsc_identity: GuestGpuBufferIdentity,
    pub tic_revision: u64,
    pub tsc_revision: u64,
    pub tic_words: [u32; 8],
    pub tsc_words: [u32; 8],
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
    TextureUpload(crate::maxwell_texture_upload::TextureUploadError),
    AllocationFailure,
    InvalidSessionIdentity,
}

fn descriptor_words(bytes: &[u8; 32]) -> [u32; 8] {
    let mut words = [0u32; 8];
    for (word, chunk) in words.iter_mut().zip(bytes.as_chunks::<4>().0.iter()) {
        *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    words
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
    let session_identity = reader.session_identity();
    if session_identity.0 == 0 || session_identity.1 == 0 {
        return Err(GuestTextureResourceError::InvalidSessionIdentity);
    }
    if !state.texture_header_pool.address_valid() {
        return Err(GuestTextureResourceError::MissingTexturePool);
    }
    if !state.texture_sampler_pool.address_valid() {
        return Err(GuestTextureResourceError::MissingSamplerPool);
    }

    // Validate the complete request set before touching guest memory so a
    // later duplicate cannot be masked by an earlier malformed descriptor.
    let mut seen = std::collections::BTreeSet::new();
    for index in indices {
        if !seen.insert((index.shader_slot, index.texture_index, index.sampler_index)) {
            return Err(GuestTextureResourceError::DuplicateDescriptorIndex);
        }
    }
    let mut snapshots = Vec::new();
    snapshots.try_reserve_exact(indices.len())
        .map_err(|_| GuestTextureResourceError::AllocationFailure)?;

    for index in indices {
        let tic_va = state.texture_header_pool
            .descriptor_gpu_va(u32::from(index.texture_index), MAXWELL_TIC_DESCRIPTOR_BYTES as u32)
            .ok_or(GuestTextureResourceError::TextureIndexOutOfRange(index.texture_index))?;
        let tsc_va = state.texture_sampler_pool
            .descriptor_gpu_va(u32::from(index.sampler_index), MAXWELL_TSC_DESCRIPTOR_BYTES as u32)
            .ok_or(GuestTextureResourceError::SamplerIndexOutOfRange(index.sampler_index))?;

        let (tic_bytes, tic_identity, tic_revision) = read_exact_descriptor(reader, tic_va)?;
        let (tsc_bytes, tsc_identity, tsc_revision) = read_exact_descriptor(reader, tsc_va)?;
        let tic_words = descriptor_words(&tic_bytes);
        let tsc_words = descriptor_words(&tsc_bytes);
        let tic = MaxwellTicDescriptor::parse_words(&tic_words)
            .map_err(GuestTextureResourceError::DescriptorParse)?;
        let tsc = MaxwellTscDescriptor::parse_words(&tsc_words)
            .map_err(GuestTextureResourceError::DescriptorParse)?;
        snapshots.push(GuestTextureDescriptorSnapshot {
            index: *index,
            session_identity,
            tic_gpu_va: tic_va,
            tsc_gpu_va: tsc_va,
            tic_identity,
            tsc_identity,
            tic_revision,
            tsc_revision,
            tic_words,
            tsc_words,
            tic,
            tsc,
        });
    }
    Ok(snapshots)
}

#[derive(Clone, Debug, PartialEq)]
pub struct GuestTextureLevel0Upload {
    pub descriptor_index: GuestTextureDescriptorIndex,
    pub session_identity: (u64, u64),
    pub source_identity: GuestGpuBufferIdentity,
    pub source_revision: u64,
    pub format: crate::maxwell_texture_upload::ImageLevelFormatInfo,
    pub linear_bytes: Vec<u8>,
}

/// Reads the exact TIC image span from guest memory, checks mapping identity
/// and revision across the copy, and prepares linear level-zero bytes for
/// VkImage upload. Vulkan image ownership remains with the caller.
pub fn read_guest_texture_level0<R: GuestGpuMemoryReader>(
    descriptor: &GuestTextureDescriptorSnapshot,
    reader: &R,
    caps: &crate::maxwell_texture_upload::TextureDeviceCapabilities,
) -> Result<GuestTextureLevel0Upload, GuestTextureResourceError<R::Error>> {
    use crate::maxwell_texture_upload::{
        prepare_tic_2d_level0_upload, required_tic_2d_level0_source_bytes,
    };
    let session_identity = reader.session_identity();
    if session_identity != descriptor.session_identity
        || session_identity.0 == 0
        || session_identity.1 == 0
    {
        return Err(GuestTextureResourceError::InvalidSessionIdentity);
    }
    let required = required_tic_2d_level0_source_bytes(&descriptor.tic, caps)
        .map_err(GuestTextureResourceError::TextureUpload)?;
    let (identity, expected_revision) = reader
        .identity_and_revision(descriptor.tic.gpu_address, required)
        .map_err(GuestTextureResourceError::GuestMemory)?;
    let mut source = Vec::new();
    source.try_reserve_exact(required)
        .map_err(|_| GuestTextureResourceError::AllocationFailure)?;
    source.resize(required, 0);
    let observed_revision = reader
        .read_with_identity_and_revision(descriptor.tic.gpu_address, identity, &mut source)
        .map_err(GuestTextureResourceError::GuestMemory)?;
    if observed_revision != expected_revision {
        return Err(GuestTextureResourceError::GuestMemoryChanged);
    }
    let mut linear_bytes = Vec::new();
    let format = prepare_tic_2d_level0_upload(&descriptor.tic, &source, caps, &mut linear_bytes)
        .map_err(GuestTextureResourceError::TextureUpload)?;
    Ok(GuestTextureLevel0Upload {
        descriptor_index: descriptor.index,
        session_identity,
        source_identity: identity,
        source_revision: observed_revision,
        format,
        linear_bytes,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct GuestTextureMipChainUpload {
    pub descriptor_index: GuestTextureDescriptorIndex,
    pub session_identity: (u64, u64),
    pub source_identity: GuestGpuBufferIdentity,
    pub source_revision: u64,
    /// Exact guest bytes consumed by the multi-mip 2D uploader (not deswizzled).
    pub guest_bytes: Vec<u8>,
}

/// Read and revision-check all mip levels required by the TIC descriptor.
/// The size is calculated from the decoded format/layout before guest memory
/// is touched; the cache performs the bounded deswizzle and Vulkan upload.
pub fn read_guest_texture_mipchain<R: GuestGpuMemoryReader>(
    descriptor: &GuestTextureDescriptorSnapshot,
    reader: &R,
    caps: &crate::maxwell_texture_upload::TextureDeviceCapabilities,
) -> Result<GuestTextureMipChainUpload, GuestTextureResourceError<R::Error>> {
    use crate::maxwell_texture_upload::required_tic_2d_mipchain_source_bytes;

    if reader.session_identity() != descriptor.session_identity {
        return Err(GuestTextureResourceError::InvalidSessionIdentity);
    }
    // Ensure the descriptor bytes themselves have not changed since capture.
    let (tic_identity, tic_revision) = reader
        .identity_and_revision(descriptor.tic_gpu_va, MAXWELL_TIC_DESCRIPTOR_BYTES)
        .map_err(GuestTextureResourceError::GuestMemory)?;
    let (tsc_identity, tsc_revision) = reader
        .identity_and_revision(descriptor.tsc_gpu_va, MAXWELL_TSC_DESCRIPTOR_BYTES)
        .map_err(GuestTextureResourceError::GuestMemory)?;
    if tic_identity != descriptor.tic_identity
        || tic_revision != descriptor.tic_revision
        || tsc_identity != descriptor.tsc_identity
        || tsc_revision != descriptor.tsc_revision
    {
        return Err(GuestTextureResourceError::GuestMemoryChanged);
    }

    let byte_len = required_tic_2d_mipchain_source_bytes(&descriptor.tic, caps)
        .map_err(GuestTextureResourceError::TextureUpload)?;
    let (identity, expected_revision) = reader
        .identity_and_revision(descriptor.tic.gpu_address, byte_len)
        .map_err(GuestTextureResourceError::GuestMemory)?;
    let mut guest_bytes = Vec::new();
    guest_bytes.try_reserve_exact(byte_len)
        .map_err(|_| GuestTextureResourceError::AllocationFailure)?;
    guest_bytes.resize(byte_len, 0);
    let observed_revision = reader
        .read_with_identity_and_revision(descriptor.tic.gpu_address, identity, &mut guest_bytes)
        .map_err(GuestTextureResourceError::GuestMemory)?;
    if observed_revision != expected_revision {
        return Err(GuestTextureResourceError::GuestMemoryChanged);
    }
    Ok(GuestTextureMipChainUpload {
        descriptor_index: descriptor.index,
        session_identity: descriptor.session_identity,
        source_identity: identity,
        source_revision: observed_revision,
        guest_bytes,
    })
}

/// Creates the live sampled-image binding for the reflected shader slot.
/// The cache owns image/view/sampler objects until cleared after the matching
/// frame fence has retired.
pub fn cache_guest_texture_binding(
    descriptor: &GuestTextureDescriptorSnapshot,
    upload: &GuestTextureMipChainUpload,
    cache: &mut crate::maxwell_texture_upload::VulkanTextureCache,
) -> Result<GuestSampledTextureBinding, crate::maxwell_texture_upload::TextureUploadError> {
    if descriptor.index != upload.descriptor_index
        || descriptor.session_identity != upload.session_identity
    {
        return Err(crate::maxwell_texture_upload::TextureUploadError::InvalidBlockDimensions);
    }
    let (image_lease, _format, _mip_levels) = cache.get_or_upload_image_2d(
        descriptor.session_identity,
        upload.source_identity,
        descriptor.tic_words,
        upload.source_revision,
        &upload.guest_bytes,
    )?;
    let image_view = image_lease.image_view();
    let sampler = cache.get_or_create_sampler(descriptor.tsc_words)?;
    Ok(GuestSampledTextureBinding {
        slot: descriptor.index.shader_slot,
        image_view,
        sampler,
        image_layout: ash::vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        image_lease,
    })
}

/// Resolves and uploads all requested descriptor pairs in deterministic order.
/// Any invalid guest range/descriptor or Vulkan cache failure aborts before the
/// returned binding vector is published to the graphics executor.
pub fn resolve_guest_sampled_texture_bindings<R: GuestGpuMemoryReader>(
    descriptors: &[GuestTextureDescriptorSnapshot],
    reader: &R,
    caps: &crate::maxwell_texture_upload::TextureDeviceCapabilities,
    cache: &mut crate::maxwell_texture_upload::VulkanTextureCache,
) -> Result<Vec<GuestSampledTextureBinding>, GuestTextureResourceError<R::Error>> {
    if descriptors.len() > MAX_GUEST_TEXTURE_DESCRIPTOR_PAIRS {
        return Err(GuestTextureResourceError::TooManyDescriptors);
    }
    let mut result = Vec::new();
    result.try_reserve_exact(descriptors.len())
        .map_err(|_| GuestTextureResourceError::AllocationFailure)?;
    for descriptor in descriptors {
        let upload = read_guest_texture_mipchain(descriptor, reader, caps)?;
        let binding = cache_guest_texture_binding(descriptor, &upload, cache)
            .map_err(GuestTextureResourceError::TextureUpload)?;
        result.push(binding);
    }
    Ok(result)
}

/// Static budget and descriptor-size contract for this resolver.
pub const fn abi_self_check() -> bool {
    MAX_GUEST_TEXTURE_DESCRIPTOR_PAIRS == 64
        && MAXWELL_TIC_DESCRIPTOR_BYTES == 32
        && MAXWELL_TSC_DESCRIPTOR_BYTES == 32
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_texture_desc::encode::{tic_block_linear_2d, tsc_linear_repeat};
    use crate::maxwell_texture_desc::{TicComponentFormat, TicDataType};
    use crate::maxwell_texture_state::MaxwellDescriptorPoolState;
    use crate::maxwell_vulkan_draw_description::GuestGpuMemoryReader;

    struct FakeReader {
        session: (u64, u64),
        base: u64,
        bytes: Vec<u8>,
        identity: GuestGpuBufferIdentity,
        revision: u64,
    }

    impl GuestGpuMemoryReader for FakeReader {
        type Error = ();

        fn session_identity(&self) -> (u64, u64) { self.session }

        fn identity_and_revision(
            &self, gpu_va: u64, byte_len: usize,
        ) -> Result<(GuestGpuBufferIdentity, u64), Self::Error> {
            let start = usize::try_from(gpu_va.checked_sub(self.base).ok_or(())?).map_err(|_| ())?;
            let end = start.checked_add(byte_len).ok_or(())?;
            if end > self.bytes.len() { return Err(()); }
            Ok((GuestGpuBufferIdentity {
                allocation_offset: self.identity.allocation_offset + start as u64,
                ..self.identity
            }, self.revision))
        }

        fn read_with_identity_and_revision(
            &self, gpu_va: u64, expected: GuestGpuBufferIdentity, output: &mut [u8],
        ) -> Result<u64, Self::Error> {
            let start = usize::try_from(gpu_va.checked_sub(self.base).ok_or(())?).map_err(|_| ())?;
            let end = start.checked_add(output.len()).ok_or(())?;
            let identity = GuestGpuBufferIdentity {
                allocation_offset: self.identity.allocation_offset + start as u64,
                ..self.identity
            };
            if identity != expected || end > self.bytes.len() { return Err(()); }
            output.copy_from_slice(&self.bytes[start..end]);
            Ok(self.revision)
        }
    }

    fn append_words(target: &mut [u8], words: &[u32; 8]) {
        for (chunk, word) in target.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
    }

    fn pool(address: u64, max_index: u32) -> MaxwellDescriptorPoolState {
        MaxwellDescriptorPoolState {
            address,
            upper_valid: 1,
            lower_valid: 1,
            maximum_index: crate::maxwell_render_state::RawMethodValue { raw: max_index, valid: 1 },
        }
    }

    #[test]
    fn reads_separate_tic_tsc_indices_and_revision_checked_guest_image_bytes() {
        let mut bytes = vec![0u8; 0x3000];
        let tic = tic_block_linear_2d(
            TicComponentFormat::R8, TicDataType::Unorm, 0x3000, 8, 8, 0, 0, false,
        );
        let tsc = tsc_linear_repeat([0.0, 0.0, 0.0, 1.0]);
        append_words(&mut bytes[0x000..0x020], &tic);
        append_words(&mut bytes[0x1060..0x1080], &tsc);
        for (i, byte) in bytes[0x2000..0x2200].iter_mut().enumerate() {
            *byte = (i as u8).wrapping_mul(17);
        }
        let reader = FakeReader {
            session: (11, 1),
            base: 0x1000,
            bytes,
            identity: GuestGpuBufferIdentity {
                memory_handle: 7, allocation_generation: 3, allocation_offset: 0,
            },
            revision: 19,
        };
        let state = MaxwellTextureSubchannelState {
            texture_header_pool: pool(0x1000, 0),
            texture_sampler_pool: pool(0x2000, 3),
            ..MaxwellTextureSubchannelState::default()
        };
        let pair = read_guest_texture_descriptor_pairs(
            &state,
            &[GuestTextureDescriptorIndex { shader_slot: 5, texture_index: 0, sampler_index: 3 }],
            &reader,
        ).unwrap();
        assert_eq!(pair.len(), 1);
        assert_eq!(pair[0].tic_gpu_va, 0x1000);
        assert_eq!(pair[0].tsc_gpu_va, 0x2060);
        assert_eq!(pair[0].index.sampler_index, 3);
        let caps = crate::maxwell_texture_upload::TextureDeviceCapabilities {
            texture_compression_astc_ldr: true,
            texture_compression_bc: true,
            texture_compression_etc2: true,
            sampler_anisotropy: false,
            max_sampler_anisotropy: 1,
            max_image_dimension_2d: 4096,
        };
        let upload = read_guest_texture_level0(&pair[0], &reader, &caps).unwrap();
        assert_eq!(upload.source_revision, 19);
        assert_eq!(upload.source_identity.memory_handle, 7);
        assert_eq!(upload.linear_bytes.len(), 64);
    }

    #[test]
    fn rejects_out_of_range_or_duplicate_descriptor_indices() {
        let state = MaxwellTextureSubchannelState {
            texture_header_pool: pool(0x1000, 0),
            texture_sampler_pool: pool(0x2000, 0),
            ..MaxwellTextureSubchannelState::default()
        };
        let reader = FakeReader {
            session: (11, 2),
            base: 0x1000, bytes: vec![0; 0x2000],
            identity: GuestGpuBufferIdentity {
                memory_handle: 1, allocation_generation: 1, allocation_offset: 0,
            },
            revision: 1,
        };
        assert!(matches!(
            read_guest_texture_descriptor_pairs(
                &state, &[GuestTextureDescriptorIndex { shader_slot: 4, texture_index: 1, sampler_index: 0 }], &reader,
            ),
            Err(GuestTextureResourceError::TextureIndexOutOfRange(1))
        ));
        let duplicate = GuestTextureDescriptorIndex { shader_slot: 4, texture_index: 0, sampler_index: 0 };
        assert!(matches!(
            read_guest_texture_descriptor_pairs(&state, &[duplicate, duplicate], &reader),
            Err(GuestTextureResourceError::DuplicateDescriptorIndex)
        ));
    }
}

