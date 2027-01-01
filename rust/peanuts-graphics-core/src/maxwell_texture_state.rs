//! B197 texture-header (TIC) and texture-sampler (TSC) pool resolution.
//!
//! Captured draw-time pool state is validated here before descriptor memory is
//! read. This module decodes the public Maxwell B197 block-linear header and
//! sampler formats. Unsupported layouts, formats and sampler modes fail closed.

use ash::vk;
use crate::maxwell_render_state::{MaxwellRenderStateSnapshot, RawTextureDescriptorPoolState};
use crate::maxwell_vulkan_draw_description::GuestGpuMemoryReader;

pub const B197_TEXTURE_DESCRIPTOR_BYTES: u64 = 32;
pub const MAX_B197_TEXTURE_POOL_INDEX: u32 = (1 << 20) - 1;
pub const MAX_B197_SAMPLER_POOL_INDEX: u32 = (1 << 12) - 1;
pub const MAX_GUEST_GPU_VA: u64 = (1u64 << 40) - 1;
pub const MAX_TEXTURE_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_TEXTURE_MIP_LEVELS: usize = 16;
const TEGRA_GOB_WIDTH_BYTES: u64 = 64;
const TEGRA_GOB_HEIGHT_BYTES: u64 = 8;
const TEGRA_GOB_BYTES: u64 = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TexturePoolKind { Header, Sampler }

/// NVN packs a descriptor handle as TIC index in bits 0..19 and TSC index
/// in bits 20..31. This is the guest shader handle value stored in c[2] or
/// another guest buffer; it is not a host pointer or GPU virtual address.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellTextureHandle {
    pub texture_index: u32,
    pub sampler_index: u32,
}

pub const fn decode_nvn_texture_handle(raw: u32) -> MaxwellTextureHandle {
    MaxwellTextureHandle {
        texture_index: raw & 0x000f_ffff,
        sampler_index: raw >> 20,
    }
}


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TexturePoolError {
    MissingPoolRegister,
    InvalidUpperAddress,
    InvalidPoolIndex,
    PoolIndexOutOfRange,
    AddressOverflow,
    GuestAddressOutOfRange,
    MisalignedPoolBase,
    GuestMemoryChanged,
    InvalidTextureHeaderVersion(u8),
    UnsupportedTextureType(u8),
    UnsupportedTextureFormat(u8),
    UnsupportedNumericType(u8),
    UnsupportedBlockGeometry,
    UnsupportedMultisampleMode(u8),
    InvalidTextureDimensions,
    InvalidTextureAddress,
    InvalidMipView,
    InvalidTextureComponentSwizzle(u8),
    UnsupportedSamplerAddressMode(u8),
    UnsupportedSamplerFilter(u8),
    UnsupportedSamplerMipFilter(u8),
    UnsupportedSamplerReduction(u8),
    InvalidSamplerLodRange,
    InvalidSamplerBorderColor,
    UnsupportedTextureLayout,
    TexturePayloadTooLarge,
    TexturePayloadTooSmall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextureDescriptorPool {
    pub base_address: u64,
    /// B197 C register is an inclusive maximum descriptor index.
    pub maximum_index: u32,
    pub entry_bytes: u64,
}

impl TextureDescriptorPool {
    pub fn from_raw(
        raw: RawTextureDescriptorPoolState,
        kind: TexturePoolKind,
    ) -> Result<Self, TexturePoolError> {
        if raw.address_upper.valid == 0
            || raw.address_lower.valid == 0
            || raw.maximum_index.valid == 0
        {
            return Err(TexturePoolError::MissingPoolRegister);
        }
        if raw.address_upper.raw & !0xff != 0 {
            return Err(TexturePoolError::InvalidUpperAddress);
        }
        let base_address =
            (u64::from(raw.address_upper.raw & 0xff) << 32)
                | u64::from(raw.address_lower.raw);
        if base_address == 0 || base_address > MAX_GUEST_GPU_VA {
            return Err(TexturePoolError::GuestAddressOutOfRange);
        }
        if base_address % B197_TEXTURE_DESCRIPTOR_BYTES != 0 {
            return Err(TexturePoolError::MisalignedPoolBase);
        }
        let maximum_index = raw.maximum_index.raw;
        let maximum_allowed = match kind {
            TexturePoolKind::Header => MAX_B197_TEXTURE_POOL_INDEX,
            TexturePoolKind::Sampler => MAX_B197_SAMPLER_POOL_INDEX,
        };
        if maximum_index > maximum_allowed {
            return Err(TexturePoolError::InvalidPoolIndex);
        }
        Ok(Self {
            base_address,
            maximum_index,
            entry_bytes: B197_TEXTURE_DESCRIPTOR_BYTES,
        })
    }

    pub fn entry_address(self, index: u32) -> Result<u64, TexturePoolError> {
        if index > self.maximum_index {
            return Err(TexturePoolError::PoolIndexOutOfRange);
        }
        let offset = u64::from(index)
            .checked_mul(self.entry_bytes)
            .ok_or(TexturePoolError::AddressOverflow)?;
        let address = self.base_address
            .checked_add(offset)
            .ok_or(TexturePoolError::AddressOverflow)?;
        let end = address.checked_add(self.entry_bytes)
            .ok_or(TexturePoolError::AddressOverflow)?;
        if address > MAX_GUEST_GPU_VA || end > MAX_GUEST_GPU_VA + 1 {
            return Err(TexturePoolError::GuestAddressOutOfRange);
        }
        Ok(address)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellTextureType {
    OneD, TwoD, ThreeD, Cube, OneDArray, TwoDArray, TwoDNoMipmap, CubeArray,
}

impl MaxwellTextureType {
    fn from_raw(raw: u8) -> Result<Self, TexturePoolError> {
        match raw {
            0 => Ok(Self::OneD),
            1 => Ok(Self::TwoD),
            2 => Ok(Self::ThreeD),
            3 => Ok(Self::Cube),
            4 => Ok(Self::OneDArray),
            5 => Ok(Self::TwoDArray),
            7 => Ok(Self::TwoDNoMipmap),
            8 => Ok(Self::CubeArray),
            other => Err(TexturePoolError::UnsupportedTextureType(other)),
        }
    }

    pub const fn vk_view_type(self) -> vk::ImageViewType {
        match self {
            Self::OneD => vk::ImageViewType::TYPE_1D,
            Self::TwoD | Self::TwoDNoMipmap => vk::ImageViewType::TYPE_2D,
            Self::ThreeD => vk::ImageViewType::TYPE_3D,
            Self::Cube => vk::ImageViewType::CUBE,
            Self::OneDArray => vk::ImageViewType::TYPE_1D_ARRAY,
            Self::TwoDArray => vk::ImageViewType::TYPE_2D_ARRAY,
            Self::CubeArray => vk::ImageViewType::CUBE_ARRAY,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextureFormatInfo {
    pub vk_format: vk::Format,
    pub block_width: u8,
    pub block_height: u8,
    pub bytes_per_block: u8,
    pub depth_stencil: bool,
}

impl TextureFormatInfo {
    pub fn level_zero_byte_len(
        self,
        width: u32,
        height: u32,
        depth: u32,
    ) -> Result<u64, TexturePoolError> {
        if width == 0 || height == 0 || depth == 0 {
            return Err(TexturePoolError::InvalidTextureDimensions);
        }
        let blocks_x = div_ceil(u64::from(width), u64::from(self.block_width));
        let blocks_y = div_ceil(u64::from(height), u64::from(self.block_height));
        blocks_x
            .checked_mul(blocks_y)
            .and_then(|blocks| blocks.checked_mul(u64::from(self.bytes_per_block)))
            .and_then(|bytes| bytes.checked_mul(u64::from(depth)))
            .ok_or(TexturePoolError::AddressOverflow)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellTextureHeader {
    pub format_code: u8,
    pub format: TextureFormatInfo,
    pub numeric_type: u8,
    pub component_swizzle: [u8; 4],
    pub data_address: u64,
    pub texture_type: MaxwellTextureType,
    pub width: u32,
    pub height: u32,
    pub depth_or_layers: u32,
    pub max_mip_level: u8,
    pub view_min_mip_level: u8,
    pub view_max_mip_level: u8,
    pub normalized_coordinates: bool,
    pub srgb: bool,
    pub gob_width_log2: u8,
    pub gob_height_log2: u8,
    pub gob_depth_log2: u8,
    pub tile_width_in_gobs_log2: u8,
    pub depth_texture: bool,
    pub level_zero_byte_len: u64,
    pub level_zero_storage_byte_len: u64,
    pub storage_byte_len: u64,
}

impl MaxwellTextureHeader {
    /// B197 TIC selector values are 0=zero, 2=R, 3=G, 4=B,
    /// 5=A, 6=integer one and 7=floating one. Selector 1 is reserved.
    /// Vulkan's image-view component mapping preserves these read semantics.
    pub fn vk_component_mapping(self) -> Result<vk::ComponentMapping, TexturePoolError> {
        let mut mapped = [vk::ComponentSwizzle::IDENTITY; 4];
        for (index, selector) in self.component_swizzle.into_iter().enumerate() {
            mapped[index] = match selector {
                0 => vk::ComponentSwizzle::ZERO,
                2 => vk::ComponentSwizzle::R,
                3 => vk::ComponentSwizzle::G,
                4 => vk::ComponentSwizzle::B,
                5 => vk::ComponentSwizzle::A,
                6 | 7 => vk::ComponentSwizzle::ONE,
                other => return Err(TexturePoolError::InvalidTextureComponentSwizzle(other)),
            };
        }
        Ok(vk::ComponentMapping {
            r: mapped[0],
            g: mapped[1],
            b: mapped[2],
            a: mapped[3],
        })
    }

    /// Return the mip subrange exposed by this TIC view, as a Vulkan base
    /// level and level count. Storage/upload still covers the complete image.
    pub fn view_mip_range(self) -> Result<(u32, u32), TexturePoolError> {
        if self.view_min_mip_level > self.view_max_mip_level
            || self.view_max_mip_level > self.max_mip_level
        {
            return Err(TexturePoolError::InvalidMipView);
        }
        let base = u32::from(self.view_min_mip_level);
        let count = u32::from(self.view_max_mip_level - self.view_min_mip_level) + 1;
        Ok((base, count))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellTextureAddressMode { Repeat, MirroredRepeat, ClampToEdge, ClampToBorder }

impl MaxwellTextureAddressMode {
    fn from_raw(value: u8) -> Result<Self, TexturePoolError> {
        match value {
            0 => Ok(Self::Repeat),
            1 => Ok(Self::MirroredRepeat),
            2 | 4 => Ok(Self::ClampToEdge),
            3 => Ok(Self::ClampToBorder),
            other => Err(TexturePoolError::UnsupportedSamplerAddressMode(other)),
        }
    }

    pub const fn vk(self) -> vk::SamplerAddressMode {
        match self {
            Self::Repeat => vk::SamplerAddressMode::REPEAT,
            Self::MirroredRepeat => vk::SamplerAddressMode::MIRRORED_REPEAT,
            Self::ClampToEdge => vk::SamplerAddressMode::CLAMP_TO_EDGE,
            Self::ClampToBorder => vk::SamplerAddressMode::CLAMP_TO_BORDER,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaxwellTextureSampler {
    pub address_u: MaxwellTextureAddressMode,
    pub address_v: MaxwellTextureAddressMode,
    pub address_w: MaxwellTextureAddressMode,
    pub mag_filter: vk::Filter,
    pub min_filter: vk::Filter,
    pub mipmap_mode: vk::SamplerMipmapMode,
    pub compare_enable: bool,
    pub compare_op: vk::CompareOp,
    pub anisotropy: f32,
    pub lod_bias: f32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub border_color: [f32; 4],
    pub force_unnormalized_coordinates: bool,
    pub min_lod_integer_only: bool,
    pub cube_map_interface_filtering: u8,
    pub trilinear_optimization: u8,
}

impl MaxwellTextureSampler {
    /// Vulkan core only exposes three standard float border colors. A custom
    /// guest color requires VK_EXT_custom_border_color and is rejected here.
    pub fn to_vk_create_info(
        self,
        header_normalized_coordinates: bool,
    ) -> Option<vk::SamplerCreateInfo<'static>> {
        let border = if self.border_color == [0.0, 0.0, 0.0, 0.0] {
            vk::BorderColor::FLOAT_TRANSPARENT_BLACK
        } else if self.border_color == [0.0, 0.0, 0.0, 1.0] {
            vk::BorderColor::FLOAT_OPAQUE_BLACK
        } else if self.border_color == [1.0, 1.0, 1.0, 1.0] {
            vk::BorderColor::FLOAT_OPAQUE_WHITE
        } else {
            return None;
        };
        if self.cube_map_interface_filtering != 0
            || self.trilinear_optimization != 0
        {
            // These Maxwell sampler controls are not represented by a Vulkan
            // core sampler. Do not silently discard their guest semantics.
            return None;
        }
        let unnormalized = self.force_unnormalized_coordinates || !header_normalized_coordinates;
        if unnormalized
            && (self.min_filter != self.mag_filter
                || self.mipmap_mode != vk::SamplerMipmapMode::NEAREST
                || self.min_lod != 0.0
                || self.max_lod != 0.0
                || self.compare_enable
                || self.anisotropy > 1.0
                || !matches!(self.address_u, MaxwellTextureAddressMode::ClampToEdge | MaxwellTextureAddressMode::ClampToBorder)
                || !matches!(self.address_v, MaxwellTextureAddressMode::ClampToEdge | MaxwellTextureAddressMode::ClampToBorder))
        {
            return None;
        }
        let min_lod = if self.min_lod_integer_only { self.min_lod.ceil() } else { self.min_lod };
        Some(
            vk::SamplerCreateInfo::default()
                .mag_filter(self.mag_filter)
                .min_filter(self.min_filter)
                .mipmap_mode(self.mipmap_mode)
                .address_mode_u(self.address_u.vk())
                .address_mode_v(self.address_v.vk())
                .address_mode_w(self.address_w.vk())
                .mip_lod_bias(self.lod_bias)
                .anisotropy_enable(self.anisotropy > 1.0)
                .max_anisotropy(self.anisotropy)
                .compare_enable(self.compare_enable)
                .compare_op(self.compare_op)
                .min_lod(min_lod)
                .max_lod(self.max_lod)
                .border_color(border)
                .unnormalized_coordinates(unnormalized)
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextureDescriptorIdentity {
    pub identity: crate::guest_gpu_memory_map::GuestGpuBufferIdentity,
    pub content_revision: u64,
    pub guest_address: u64,
    pub byte_len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedMaxwellTextureBinding {
    pub texture_index: u32,
    pub sampler_index: u32,
    pub image_header: MaxwellTextureHeader,
    pub sampler: MaxwellTextureSampler,
    pub header_descriptor: TextureDescriptorIdentity,
    pub sampler_descriptor: TextureDescriptorIdentity,
    pub image_data: TextureDescriptorIdentity,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawTextureDescriptor { pub words: [u32; 8] }

fn read_descriptor<R: GuestGpuMemoryReader>(
    reader: &R,
    address: u64,
) -> Result<(RawTextureDescriptor, TextureDescriptorIdentity), TexturePoolError> {
    let byte_len = usize::try_from(B197_TEXTURE_DESCRIPTOR_BYTES)
        .map_err(|_| TexturePoolError::AddressOverflow)?;
    let (identity, revision) = reader.identity_and_revision(address, byte_len)
        .map_err(|_| TexturePoolError::GuestAddressOutOfRange)?;
    let mut bytes = [0u8; 32];
    let copied_revision = reader.read_with_identity_and_revision(address, identity, &mut bytes)
        .map_err(|_| TexturePoolError::GuestAddressOutOfRange)?;
    if copied_revision != revision {
        return Err(TexturePoolError::GuestMemoryChanged);
    }
    let mut words = [0u32; 8];
    for (index, chunk) in bytes.chunks_exact(4).enumerate() {
        let array: [u8; 4] = chunk.try_into()
            .map_err(|_| TexturePoolError::AddressOverflow)?;
        words[index] = u32::from_le_bytes(array);
    }
    Ok((
        RawTextureDescriptor { words },
        TextureDescriptorIdentity {
            identity,
            content_revision: revision,
            guest_address: address,
            byte_len: B197_TEXTURE_DESCRIPTOR_BYTES,
        },
    ))
}

fn div_ceil(value: u64, divisor: u64) -> u64 {
    value / divisor + u64::from(value % divisor != 0)
}

fn numeric_vk_format(base: u8, numeric_type: u8, srgb: bool) -> Option<vk::Format> {
    if srgb {
        return match base {
            0x08 => Some(vk::Format::R8G8B8A8_SRGB),
            _ => None,
        };
    }
    match (base, numeric_type) {
        (0x08 | 0x07, 2) => Some(vk::Format::R8G8B8A8_UNORM),
        (0x08 | 0x07, 1) => Some(vk::Format::R8G8B8A8_SNORM),
        (0x08 | 0x07, 3) => Some(vk::Format::R8G8B8A8_SINT),
        (0x08 | 0x07, 4) => Some(vk::Format::R8G8B8A8_UINT),
        (0x1d, 2) => Some(vk::Format::R8_UNORM),
        (0x1d, 1) => Some(vk::Format::R8_SNORM),
        (0x1d, 3) => Some(vk::Format::R8_SINT),
        (0x1d, 4) => Some(vk::Format::R8_UINT),
        (0x18, 2) => Some(vk::Format::R8G8_UNORM),
        (0x18, 1) => Some(vk::Format::R8G8_SNORM),
        (0x18, 3) => Some(vk::Format::R8G8_SINT),
        (0x18, 4) => Some(vk::Format::R8G8_UINT),
        (0x0c, 2) => Some(vk::Format::R16G16_UNORM),
        (0x0c, 1) => Some(vk::Format::R16G16_SNORM),
        (0x0c, 3) => Some(vk::Format::R16G16_SINT),
        (0x0c, 4) => Some(vk::Format::R16G16_UINT),
        (0x0c, 7) => Some(vk::Format::R16G16_SFLOAT),
        (0x03, 7) => Some(vk::Format::R16G16B16A16_SFLOAT),
        (0x03, 2) => Some(vk::Format::R16G16B16A16_UNORM),
        (0x03, 1) => Some(vk::Format::R16G16B16A16_SNORM),
        (0x01, 7) => Some(vk::Format::R32G32B32A32_SFLOAT),
        (0x02, 7) => Some(vk::Format::R32G32B32_SFLOAT),
        (0x04, 7) => Some(vk::Format::R32G32_SFLOAT),
        (0x0f, 7) => Some(vk::Format::R32_SFLOAT),
        _ => None,
    }
}

fn astc_vk_format(code: u8, srgb: bool) -> Option<(vk::Format, u8, u8)> {
    let (w, h) = match code {
        0x40 => (4, 4), 0x50 => (5, 4), 0x41 => (5, 5), 0x51 => (6, 5),
        0x42 => (6, 6), 0x55 => (8, 5), 0x52 => (8, 6), 0x44 => (8, 8),
        0x56 => (10, 5), 0x57 => (10, 6), 0x53 => (10, 8),
        0x45 => (10, 10), 0x54 => (12, 10), 0x46 => (12, 12),
        _ => return None,
    };
    let format = match (w, h, srgb) {
        (4, 4, false) => vk::Format::ASTC_4X4_UNORM_BLOCK,
        (4, 4, true) => vk::Format::ASTC_4X4_SRGB_BLOCK,
        (5, 4, false) => vk::Format::ASTC_5X4_UNORM_BLOCK,
        (5, 4, true) => vk::Format::ASTC_5X4_SRGB_BLOCK,
        (5, 5, false) => vk::Format::ASTC_5X5_UNORM_BLOCK,
        (5, 5, true) => vk::Format::ASTC_5X5_SRGB_BLOCK,
        (6, 5, false) => vk::Format::ASTC_6X5_UNORM_BLOCK,
        (6, 5, true) => vk::Format::ASTC_6X5_SRGB_BLOCK,
        (6, 6, false) => vk::Format::ASTC_6X6_UNORM_BLOCK,
        (6, 6, true) => vk::Format::ASTC_6X6_SRGB_BLOCK,
        (8, 5, false) => vk::Format::ASTC_8X5_UNORM_BLOCK,
        (8, 5, true) => vk::Format::ASTC_8X5_SRGB_BLOCK,
        (8, 6, false) => vk::Format::ASTC_8X6_UNORM_BLOCK,
        (8, 6, true) => vk::Format::ASTC_8X6_SRGB_BLOCK,
        (8, 8, false) => vk::Format::ASTC_8X8_UNORM_BLOCK,
        (8, 8, true) => vk::Format::ASTC_8X8_SRGB_BLOCK,
        (10, 5, false) => vk::Format::ASTC_10X5_UNORM_BLOCK,
        (10, 5, true) => vk::Format::ASTC_10X5_SRGB_BLOCK,
        (10, 6, false) => vk::Format::ASTC_10X6_UNORM_BLOCK,
        (10, 6, true) => vk::Format::ASTC_10X6_SRGB_BLOCK,
        (10, 8, false) => vk::Format::ASTC_10X8_UNORM_BLOCK,
        (10, 8, true) => vk::Format::ASTC_10X8_SRGB_BLOCK,
        (10, 10, false) => vk::Format::ASTC_10X10_UNORM_BLOCK,
        (10, 10, true) => vk::Format::ASTC_10X10_SRGB_BLOCK,
        (12, 10, false) => vk::Format::ASTC_12X10_UNORM_BLOCK,
        (12, 10, true) => vk::Format::ASTC_12X10_SRGB_BLOCK,
        (12, 12, false) => vk::Format::ASTC_12X12_UNORM_BLOCK,
        (12, 12, true) => vk::Format::ASTC_12X12_SRGB_BLOCK,
        _ => return None,
    };
    Some((format, w, h))
}

fn format_info(code: u8, numeric_type: u8, srgb: bool) -> Result<TextureFormatInfo, TexturePoolError> {
    if let Some((vk_format, block_width, block_height)) = astc_vk_format(code, srgb) {
        return Ok(TextureFormatInfo {
            vk_format, block_width, block_height, bytes_per_block: 16, depth_stencil: false,
        });
    }
    let compressed = match code {
        0x24 => Some((vk::Format::BC1_RGBA_UNORM_BLOCK, 4, 4, 8)),
        0x25 => Some((vk::Format::BC2_UNORM_BLOCK, 4, 4, 16)),
        0x26 => Some((vk::Format::BC3_UNORM_BLOCK, 4, 4, 16)),
        0x27 if numeric_type == 1 => Some((vk::Format::BC4_SNORM_BLOCK, 4, 4, 8)),
        0x27 => Some((vk::Format::BC4_UNORM_BLOCK, 4, 4, 8)),
        0x28 if numeric_type == 1 => Some((vk::Format::BC5_SNORM_BLOCK, 4, 4, 16)),
        0x28 => Some((vk::Format::BC5_UNORM_BLOCK, 4, 4, 16)),
        0x10 => Some((vk::Format::BC6H_SFLOAT_BLOCK, 4, 4, 16)),
        0x11 => Some((vk::Format::BC6H_UFLOAT_BLOCK, 4, 4, 16)),
        0x17 if srgb => Some((vk::Format::BC7_SRGB_BLOCK, 4, 4, 16)),
        0x17 => Some((vk::Format::BC7_UNORM_BLOCK, 4, 4, 16)),
        0x06 if srgb => Some((vk::Format::ETC2_R8G8B8_SRGB_BLOCK, 4, 4, 8)),
        0x06 => Some((vk::Format::ETC2_R8G8B8_UNORM_BLOCK, 4, 4, 8)),
        0x0a if srgb => Some((vk::Format::ETC2_R8G8B8A1_SRGB_BLOCK, 4, 4, 8)),
        0x0a => Some((vk::Format::ETC2_R8G8B8A1_UNORM_BLOCK, 4, 4, 8)),
        0x0b if srgb => Some((vk::Format::ETC2_R8G8B8A8_SRGB_BLOCK, 4, 4, 16)),
        0x0b => Some((vk::Format::ETC2_R8G8B8A8_UNORM_BLOCK, 4, 4, 16)),
        _ => None,
    };
    if let Some((vk_format, block_width, block_height, bytes_per_block)) = compressed {
        return Ok(TextureFormatInfo {
            vk_format, block_width, block_height, bytes_per_block, depth_stencil: false,
        });
    }
    let vk_format = numeric_vk_format(code, numeric_type, srgb)
        .ok_or(if numeric_type > 7 {
            TexturePoolError::UnsupportedNumericType(numeric_type)
        } else {
            TexturePoolError::UnsupportedTextureFormat(code)
        })?;
    let bytes_per_block = match code {
        0x1d => 1, 0x18 => 2, 0x0c => 4, 0x03 | 0x04 => 8,
        0x01 => 16, 0x02 => 12, 0x08 | 0x07 => 4, 0x0f => 4,
        _ => return Err(TexturePoolError::UnsupportedTextureFormat(code)),
    };
    Ok(TextureFormatInfo {
        vk_format, block_width: 1, block_height: 1, bytes_per_block, depth_stencil: false,
    })
}

/// Compute padded GOB storage for a single-layer 2D surface mip chain.
/// This model supports one GOB per horizontal block and no 3D GOB depth.
fn block_linear_storage_sizes(
    width: u32,
    height: u32,
    format: TextureFormatInfo,
    block_height_log2: u8,
    max_mip_level: u8,
) -> Result<(u64, u64), TexturePoolError> {
    if block_height_log2 > 5 || usize::from(max_mip_level) >= MAX_TEXTURE_MIP_LEVELS {
        return Err(TexturePoolError::UnsupportedBlockGeometry);
    }
    let base_block_height = 1u64 << block_height_log2;
    let mut total = 0u64;
    let mut level_zero = 0u64;
    for level in 0..=max_mip_level {
        let mip_width = (width >> level).max(1);
        let mip_height = (height >> level).max(1);
        let blocks_x = div_ceil(u64::from(mip_width), u64::from(format.block_width));
        let blocks_y = div_ceil(u64::from(mip_height), u64::from(format.block_height));
        let row_bytes = blocks_x.checked_mul(u64::from(format.bytes_per_block))
            .ok_or(TexturePoolError::AddressOverflow)?;
        let gobs_wide = div_ceil(row_bytes, TEGRA_GOB_WIDTH_BYTES);
        let mut block_height = base_block_height;
        while block_height > 1
            && blocks_y <= (block_height / 2) * TEGRA_GOB_HEIGHT_BYTES
        {
            block_height /= 2;
        }
        let block_rows = block_height.checked_mul(TEGRA_GOB_HEIGHT_BYTES)
            .ok_or(TexturePoolError::AddressOverflow)?;
        let level_size = gobs_wide
            .checked_mul(div_ceil(blocks_y, block_rows))
            .and_then(|count| count.checked_mul(TEGRA_GOB_BYTES))
            .and_then(|bytes| bytes.checked_mul(block_height))
            .ok_or(TexturePoolError::AddressOverflow)?;
        if level == 0 { level_zero = level_size; }
        total = total.checked_add(level_size).ok_or(TexturePoolError::AddressOverflow)?;
    }
    if total == 0 || total > MAX_TEXTURE_UPLOAD_BYTES {
        return Err(TexturePoolError::TexturePayloadTooLarge);
    }
    Ok((level_zero, total))
}

pub fn decode_texture_header(raw: RawTextureDescriptor) -> Result<MaxwellTextureHeader, TexturePoolError> {
    let words = raw.words;
    let format_code = (words[0] & 0x7f) as u8;
    let numeric_type = ((words[0] >> 7) & 0x7) as u8;
    let component_swizzle = [
        ((words[0] >> 19) & 0x7) as u8,
        ((words[0] >> 22) & 0x7) as u8,
        ((words[0] >> 25) & 0x7) as u8,
        ((words[0] >> 28) & 0x7) as u8,
    ];
    for selector in component_swizzle {
        if selector == 1 {
            return Err(TexturePoolError::InvalidTextureComponentSwizzle(selector));
        }
    }
    let data_address = (u64::from(words[2] & 0xffff) << 32)
        | u64::from(words[1] & 0xffff_fe00);
    if data_address == 0 || data_address > MAX_GUEST_GPU_VA || data_address % 512 != 0 {
        return Err(TexturePoolError::InvalidTextureAddress);
    }
    let header_version = ((words[2] >> 21) & 0x7) as u8;
    if header_version != 3 {
        return Err(TexturePoolError::InvalidTextureHeaderVersion(header_version));
    }

    let gob_width_log2 = (words[3] & 0x7) as u8;
    let gob_height_log2 = ((words[3] >> 3) & 0x7) as u8;
    let gob_depth_log2 = ((words[3] >> 6) & 0x7) as u8;
    let tile_width_in_gobs_log2 = ((words[3] >> 10) & 0x7) as u8;
    if gob_width_log2 > 5 || gob_height_log2 > 5
        || gob_depth_log2 > 5 || tile_width_in_gobs_log2 > 5
    {
        return Err(TexturePoolError::UnsupportedBlockGeometry);
    }
    let depth_texture = ((words[3] >> 27) & 1) != 0;
    let max_mip_level = ((words[3] >> 28) & 0xf) as u8;
    let width = (words[4] & 0xffff) + 1;
    let srgb = ((words[4] >> 22) & 1) != 0;
    let texture_type = MaxwellTextureType::from_raw(((words[4] >> 23) & 0xf) as u8)?;
    let height = (words[5] & 0xffff) + 1;
    let depth_or_layers = ((words[5] >> 16) & 0x3fff) + 1;
    let normalized_coordinates = (words[5] >> 31) != 0;
    let view_min_mip_level = (words[7] & 0xf) as u8;
    let view_max_mip_level = ((words[7] >> 4) & 0xf) as u8;
    let multisample_mode = ((words[7] >> 8) & 0xf) as u8;
    if multisample_mode != 0 {
        return Err(TexturePoolError::UnsupportedMultisampleMode(multisample_mode));
    }
    if view_min_mip_level > view_max_mip_level || view_max_mip_level > max_mip_level {
        return Err(TexturePoolError::InvalidMipView);
    }
    let format = format_info(format_code, numeric_type, srgb)?;
    let level_zero_byte_len = format.level_zero_byte_len(width, height, 1)?;
    let (level_zero_storage_byte_len, storage_byte_len) = block_linear_storage_sizes(
        width, height, format, gob_height_log2, max_mip_level,
    )?;
    if texture_type != MaxwellTextureType::TwoD
        && texture_type != MaxwellTextureType::TwoDNoMipmap
    {
        return Err(TexturePoolError::UnsupportedTextureLayout);
    }
    if depth_or_layers != 1 || gob_width_log2 != 0
        || gob_depth_log2 != 0 || tile_width_in_gobs_log2 != 0
    {
        return Err(TexturePoolError::UnsupportedTextureLayout);
    }
    Ok(MaxwellTextureHeader {
        format_code, format, numeric_type, component_swizzle, data_address,
        texture_type, width, height, depth_or_layers, max_mip_level,
        view_min_mip_level, view_max_mip_level, normalized_coordinates, srgb,
        gob_width_log2, gob_height_log2, gob_depth_log2, tile_width_in_gobs_log2,
        depth_texture, level_zero_byte_len, level_zero_storage_byte_len, storage_byte_len,
    })
}

fn compare_op(raw: u8) -> vk::CompareOp {
    match raw {
        0 => vk::CompareOp::NEVER,
        1 => vk::CompareOp::LESS,
        2 => vk::CompareOp::EQUAL,
        3 => vk::CompareOp::LESS_OR_EQUAL,
        4 => vk::CompareOp::GREATER,
        5 => vk::CompareOp::NOT_EQUAL,
        6 => vk::CompareOp::GREATER_OR_EQUAL,
        _ => vk::CompareOp::ALWAYS,
    }
}

pub fn decode_texture_sampler(raw: RawTextureDescriptor) -> Result<MaxwellTextureSampler, TexturePoolError> {
    let words = raw.words;
    let word0 = words[0];
    let word1 = words[1];
    let word2 = words[2];
    let address_u = MaxwellTextureAddressMode::from_raw((word0 & 0x7) as u8)?;
    let address_v = MaxwellTextureAddressMode::from_raw(((word0 >> 3) & 0x7) as u8)?;
    let address_w = MaxwellTextureAddressMode::from_raw(((word0 >> 6) & 0x7) as u8)?;
    let compare_enable = ((word0 >> 9) & 1) != 0;
    let compare_raw = ((word0 >> 10) & 0x7) as u8;
    let anisotropy = [1.0f32, 2.0, 4.0, 6.0, 8.0, 10.0, 12.0, 16.0]
        [((word0 >> 20) & 0x7) as usize];
    let mag_filter = match word1 & 0x7 {
        1 => vk::Filter::NEAREST,
        2 => vk::Filter::LINEAR,
        value => return Err(TexturePoolError::UnsupportedSamplerFilter(value as u8)),
    };
    let min_filter = match (word1 >> 4) & 0x3 {
        1 => vk::Filter::NEAREST,
        2 | 3 => vk::Filter::LINEAR,
        value => return Err(TexturePoolError::UnsupportedSamplerFilter(value as u8)),
    };
    let mipmap_mode = match (word1 >> 6) & 0x3 {
        1 | 2 => vk::SamplerMipmapMode::NEAREST,
        3 => vk::SamplerMipmapMode::LINEAR,
        value => return Err(TexturePoolError::UnsupportedSamplerMipFilter(value as u8)),
    };
    let reduction = ((word1 >> 10) & 0x3) as u8;
    if reduction != 0 {
        return Err(TexturePoolError::UnsupportedSamplerReduction(reduction));
    }
    let lod_bias_raw = ((word1 >> 12) & 0x1fff) as i32;
    let lod_bias_signed = if (lod_bias_raw & 0x1000) != 0 {
        lod_bias_raw - 0x2000
    } else {
        lod_bias_raw
    };
    let min_lod = (word2 & 0xfff) as f32 / 256.0;
    let max_lod = ((word2 >> 12) & 0xfff) as f32 / 256.0;
    if min_lod > max_lod {
        return Err(TexturePoolError::InvalidSamplerLodRange);
    }
    let border_color = [
        f32::from_bits(words[4]),
        f32::from_bits(words[5]),
        f32::from_bits(words[6]),
        f32::from_bits(words[7]),
    ];
    if border_color.iter().any(|component| component.is_nan()) {
        return Err(TexturePoolError::InvalidSamplerBorderColor);
    }
    Ok(MaxwellTextureSampler {
        address_u, address_v, address_w, mag_filter, min_filter, mipmap_mode,
        compare_enable, compare_op: compare_op(compare_raw), anisotropy,
        lod_bias: lod_bias_signed as f32 / 256.0, min_lod, max_lod, border_color,
        min_lod_integer_only: ((word1 >> 3) & 1) != 0,
        cube_map_interface_filtering: ((word1 >> 8) & 0x3) as u8,
        force_unnormalized_coordinates: ((word1 >> 25) & 1) != 0,
        trilinear_optimization: ((word1 >> 26) & 0x1f) as u8,
    })
}


#[derive(Debug)]
pub struct DeswizzledTexturePayload {
    pub source: TextureDescriptorIdentity,
    pub format: vk::Format,
    pub width: u32,
    pub height: u32,
    pub mip_levels: u8,
    pub mip_offsets: [u64; MAX_TEXTURE_MIP_LEVELS],
    pub mip_byte_lengths: [u64; MAX_TEXTURE_MIP_LEVELS],
    /// Dense row-major texture bytes, mip level zero first.
    pub bytes: Vec<u8>,
}
 
impl DeswizzledTexturePayload {
    /// Prepare one tightly packed Vulkan buffer-to-image copy region per mip.
    /// The offsets address the dense linear buffer produced by the GOB decoder.
    pub fn vk_buffer_image_copy_regions(
        &self,
    ) -> Result<Vec<vk::BufferImageCopy>, TexturePoolError> {
        let mip_count = usize::from(self.mip_levels);
        if mip_count == 0 || mip_count > MAX_TEXTURE_MIP_LEVELS {
            return Err(TexturePoolError::InvalidMipView);
        }
        let mut regions = Vec::new();
        regions.try_reserve_exact(mip_count)
            .map_err(|_| TexturePoolError::TexturePayloadTooLarge)?;
        for level in 0..self.mip_levels {
            let index = usize::from(level);
            let end = self.mip_offsets[index]
                .checked_add(self.mip_byte_lengths[index])
                .ok_or(TexturePoolError::AddressOverflow)?;
            if end > self.bytes.len() as u64 {
                return Err(TexturePoolError::TexturePayloadTooSmall);
            }
            regions.push(
                vk::BufferImageCopy::default()
                    .buffer_offset(self.mip_offsets[index])
                    .buffer_row_length(0)
                    .buffer_image_height(0)
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: u32::from(level),
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                    .image_extent(vk::Extent3D {
                        width: (self.width >> level).max(1),
                        height: (self.height >> level).max(1),
                        depth: 1,
                    }),
            );
        }
        Ok(regions)
    }
}


/// Tegra X1 GOB byte offset for a 16-byte sector-aligned x coordinate.
fn gob_byte_offset_2d(
    x_bytes: u64,
    y: u64,
    gobs_wide: u64,
    block_height_gobs: u64,
) -> Result<u64, TexturePoolError> {
    let block_rows = TEGRA_GOB_HEIGHT_BYTES.checked_mul(block_height_gobs)
        .ok_or(TexturePoolError::AddressOverflow)?;
    let block_index = (y / block_rows)
        .checked_mul(gobs_wide)
        .and_then(|value| value.checked_add(x_bytes / TEGRA_GOB_WIDTH_BYTES))
        .ok_or(TexturePoolError::AddressOverflow)?;
    let block_bytes = TEGRA_GOB_BYTES.checked_mul(block_height_gobs)
        .ok_or(TexturePoolError::AddressOverflow)?;
    let in_block = ((y % block_rows) / TEGRA_GOB_HEIGHT_BYTES)
        .checked_mul(TEGRA_GOB_BYTES)
        .ok_or(TexturePoolError::AddressOverflow)?;
    let gx = x_bytes % TEGRA_GOB_WIDTH_BYTES;
    let gy = y % TEGRA_GOB_HEIGHT_BYTES;
    let in_gob = (gx / 32) * 256
        + (gy / 2) * 64
        + ((gx % 32) / 16) * 32
        + (gy % 2) * 16
        + gx % 16;
    block_index.checked_mul(block_bytes)
        .and_then(|value| value.checked_add(in_block))
        .and_then(|value| value.checked_add(in_gob))
        .ok_or(TexturePoolError::AddressOverflow)
}

/// Deswizzle a single-layer, 2D, block-linear Switch texture mip chain.
/// Alternate horizontal GOB width, 3D GOB depth, array layers and MSAA remain
/// unsupported and must be routed elsewhere rather than interpreted loosely.
pub fn deswizzle_texture_payload(
    header: MaxwellTextureHeader,
    source_identity: TextureDescriptorIdentity,
    source: &[u8],
) -> Result<DeswizzledTexturePayload, TexturePoolError> {
    if header.texture_type != MaxwellTextureType::TwoD
        && header.texture_type != MaxwellTextureType::TwoDNoMipmap
    {
        return Err(TexturePoolError::UnsupportedTextureLayout);
    }
    if header.texture_type == MaxwellTextureType::TwoDNoMipmap && header.max_mip_level != 0 {
        return Err(TexturePoolError::UnsupportedTextureLayout);
    }
    if header.depth_or_layers != 1
        || header.gob_width_log2 != 0
        || header.gob_depth_log2 != 0
        || header.tile_width_in_gobs_log2 != 0
    {
        return Err(TexturePoolError::UnsupportedTextureLayout);
    }
    let required_source_len = usize::try_from(header.storage_byte_len)
        .map_err(|_| TexturePoolError::AddressOverflow)?;
    if source.len() < required_source_len {
        return Err(TexturePoolError::TexturePayloadTooSmall);
    }
    let mut mip_offsets = [0u64; MAX_TEXTURE_MIP_LEVELS];
    let mut mip_byte_lengths = [0u64; MAX_TEXTURE_MIP_LEVELS];
    let mut total_linear_bytes = 0u64;
    for level in 0..=header.max_mip_level {
        let width = (header.width >> level).max(1);
        let height = (header.height >> level).max(1);
        let blocks_x = div_ceil(u64::from(width), u64::from(header.format.block_width));
        let blocks_y = div_ceil(u64::from(height), u64::from(header.format.block_height));
        let row_bytes = blocks_x.checked_mul(u64::from(header.format.bytes_per_block))
            .ok_or(TexturePoolError::AddressOverflow)?;
        let linear_size = row_bytes.checked_mul(blocks_y)
            .ok_or(TexturePoolError::AddressOverflow)?;
        let index = usize::from(level);
        mip_offsets[index] = total_linear_bytes;
        mip_byte_lengths[index] = linear_size;
        total_linear_bytes = total_linear_bytes.checked_add(linear_size)
            .ok_or(TexturePoolError::AddressOverflow)?;
    }
    let output_len = usize::try_from(total_linear_bytes)
        .map_err(|_| TexturePoolError::AddressOverflow)?;
    let mut output = Vec::new();
    output.try_reserve_exact(output_len)
        .map_err(|_| TexturePoolError::TexturePayloadTooLarge)?;
    output.resize(output_len, 0);

    let mut source_offset = 0u64;
    for level in 0..=header.max_mip_level {
        let width = (header.width >> level).max(1);
        let height = (header.height >> level).max(1);
        let blocks_x = div_ceil(u64::from(width), u64::from(header.format.block_width));
        let blocks_y = div_ceil(u64::from(height), u64::from(header.format.block_height));
        let row_bytes = blocks_x.checked_mul(u64::from(header.format.bytes_per_block))
            .ok_or(TexturePoolError::AddressOverflow)?;
        let gobs_wide = div_ceil(row_bytes, TEGRA_GOB_WIDTH_BYTES);
        let mut block_height = 1u64 << header.gob_height_log2;
        while block_height > 1
            && blocks_y <= (block_height / 2) * TEGRA_GOB_HEIGHT_BYTES
        {
            block_height /= 2;
        }
        let block_rows = block_height.checked_mul(TEGRA_GOB_HEIGHT_BYTES)
            .ok_or(TexturePoolError::AddressOverflow)?;
        let level_storage_size = gobs_wide
            .checked_mul(div_ceil(blocks_y, block_rows))
            .and_then(|count| count.checked_mul(TEGRA_GOB_BYTES))
            .and_then(|bytes| bytes.checked_mul(block_height))
            .ok_or(TexturePoolError::AddressOverflow)?;
        let level_storage_end = source_offset.checked_add(level_storage_size)
            .ok_or(TexturePoolError::AddressOverflow)?;
        if level_storage_end > header.storage_byte_len {
            return Err(TexturePoolError::TexturePayloadTooSmall);
        }

        let row_bytes_usize = usize::try_from(row_bytes)
            .map_err(|_| TexturePoolError::AddressOverflow)?;
        let rows_usize = usize::try_from(blocks_y)
            .map_err(|_| TexturePoolError::AddressOverflow)?;
        let destination_base = usize::try_from(mip_offsets[usize::from(level)])
            .map_err(|_| TexturePoolError::AddressOverflow)?;
        for y in 0..rows_usize {
            let y64 = y as u64;
            let row_offset = y.checked_mul(row_bytes_usize)
                .ok_or(TexturePoolError::AddressOverflow)?;
            for x in (0..row_bytes_usize).step_by(16) {
                let x64 = x as u64;
                let tiled_offset = gob_byte_offset_2d(
                    x64, y64, gobs_wide, block_height,
                )?;
                let source_at = source_offset.checked_add(tiled_offset)
                    .ok_or(TexturePoolError::AddressOverflow)?;
                let source_start = usize::try_from(source_at)
                    .map_err(|_| TexturePoolError::AddressOverflow)?;
                let length = (row_bytes_usize - x).min(16);
                let source_end = source_start.checked_add(length)
                    .ok_or(TexturePoolError::AddressOverflow)?;
                let destination_start = destination_base.checked_add(row_offset)
                    .and_then(|value| value.checked_add(x))
                    .ok_or(TexturePoolError::AddressOverflow)?;
                let destination_end = destination_start.checked_add(length)
                    .ok_or(TexturePoolError::AddressOverflow)?;
                let source_slice = source.get(source_start..source_end)
                    .ok_or(TexturePoolError::TexturePayloadTooSmall)?;
                let destination_slice = output.get_mut(destination_start..destination_end)
                    .ok_or(TexturePoolError::AddressOverflow)?;
                destination_slice.copy_from_slice(source_slice);
            }
        }
        source_offset = level_storage_end;
    }

    Ok(DeswizzledTexturePayload {
        source: source_identity,
        format: header.format.vk_format,
        width: header.width,
        height: header.height,
        mip_levels: header.max_mip_level + 1,
        mip_offsets,
        mip_byte_lengths,
        bytes: output,
    })
}

/// Resolve descriptor registers, copy the complete guest allocation with a
/// stable revision, and deswizzle supported 2D mip chains for a Vulkan upload.
pub fn read_and_deswizzle_texture<R: GuestGpuMemoryReader>(
    snapshot: &MaxwellRenderStateSnapshot,
    texture_index: u32,
    sampler_index: u32,
    reader: &R,
) -> Result<(ResolvedMaxwellTextureBinding, DeswizzledTexturePayload), TexturePoolError> {
    let binding = resolve_texture_sampler(snapshot, texture_index, sampler_index, reader)?;
    let source_len = usize::try_from(binding.image_data.byte_len)
        .map_err(|_| TexturePoolError::AddressOverflow)?;
    let mut source = Vec::new();
    source.try_reserve_exact(source_len)
        .map_err(|_| TexturePoolError::TexturePayloadTooLarge)?;
    source.resize(source_len, 0);
    let copied_revision = reader.read_with_identity_and_revision(
        binding.image_data.guest_address,
        binding.image_data.identity,
        &mut source,
    ).map_err(|_| TexturePoolError::GuestAddressOutOfRange)?;
    if copied_revision != binding.image_data.content_revision {
        return Err(TexturePoolError::GuestMemoryChanged);
    }
    let payload = deswizzle_texture_payload(
        binding.image_header,
        binding.image_data,
        &source,
    )?;
    Ok((binding, payload))
}

pub fn resolve_texture_sampler<R: GuestGpuMemoryReader>(
    snapshot: &MaxwellRenderStateSnapshot,
    texture_index: u32,
    sampler_index: u32,
    reader: &R,
) -> Result<ResolvedMaxwellTextureBinding, TexturePoolError> {
    let header_pool = TextureDescriptorPool::from_raw(
        snapshot.texture_header_pool, TexturePoolKind::Header,
    )?;
    let sampler_pool = TextureDescriptorPool::from_raw(
        snapshot.texture_sampler_pool, TexturePoolKind::Sampler,
    )?;
    let header_address = header_pool.entry_address(texture_index)?;
    let sampler_address = sampler_pool.entry_address(sampler_index)?;
    let (raw_header, header_descriptor) = read_descriptor(reader, header_address)?;
    let (raw_sampler, sampler_descriptor) = read_descriptor(reader, sampler_address)?;
    let image_header = decode_texture_header(raw_header)?;
    let sampler = decode_texture_sampler(raw_sampler)?;
    let (image_identity, image_revision) = reader.identity_and_revision(
        image_header.data_address,
        usize::try_from(image_header.storage_byte_len)
            .map_err(|_| TexturePoolError::AddressOverflow)?,
    ).map_err(|_| TexturePoolError::GuestAddressOutOfRange)?;
    Ok(ResolvedMaxwellTextureBinding {
        texture_index, sampler_index, image_header, sampler,
        header_descriptor, sampler_descriptor,
        image_data: TextureDescriptorIdentity {
            identity: image_identity,
            content_revision: image_revision,
            guest_address: image_header.data_address,
            byte_len: image_header.storage_byte_len,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_render_state::RawMethodValue;

    fn raw_pool(base: u64, max_index: u32) -> RawTextureDescriptorPoolState {
        RawTextureDescriptorPoolState {
            address_upper: RawMethodValue { raw: (base >> 32) as u32, valid: 1 },
            address_lower: RawMethodValue { raw: base as u32, valid: 1 },
            maximum_index: RawMethodValue { raw: max_index, valid: 1 },
        }
    }


    #[test]
    fn decodes_packed_nvn_tic_tsc_handle_fields() {
        let handle = decode_nvn_texture_handle(0xabc5_4321);
        assert_eq!(handle.texture_index, 0x54321);
        assert_eq!(handle.sampler_index, 0xabc);
    }

    #[test]
    fn descriptor_pool_checks_limits_alignment_and_bounds() {
        let pool = TextureDescriptorPool::from_raw(
            raw_pool(0x1_0000_2000, 7), TexturePoolKind::Header,
        ).expect("valid pool");
        assert_eq!(pool.entry_address(7), Ok(0x1_0000_20e0));
        assert_eq!(pool.entry_address(8), Err(TexturePoolError::PoolIndexOutOfRange));
        assert_eq!(
            TextureDescriptorPool::from_raw(raw_pool(0x1_0000_2001, 7), TexturePoolKind::Header),
            Err(TexturePoolError::MisalignedPoolBase),
        );
        assert_eq!(
            TextureDescriptorPool::from_raw(
                raw_pool(0x1_0000_2000, 1 << 22), TexturePoolKind::Header,
            ),
            Err(TexturePoolError::InvalidPoolIndex),
        );
    }

    fn sample_header_descriptor() -> RawTextureDescriptor {
        let mut words = [0u32; 8];
        words[0] = 0x08 | (2 << 7) | (2 << 10) | (2 << 13) | (2 << 16)
            | (2 << 19) | (3 << 22) | (4 << 25) | (5 << 28);
        words[1] = 0x0000_4000;
        words[2] = 3 << 21;
        words[3] = 4 << 3; // 16 GOBs high; one GOB wide/deep.
        words[4] = 1919 | (1 << 23);
        words[5] = 1079;
        RawTextureDescriptor { words }
    }

    #[test]
    fn applies_maxwell_component_swizzle_selectors_without_losing_constants() {
        let mut raw = sample_header_descriptor();
        raw.words[0] &= !(
            (0x7 << 19) | (0x7 << 22) | (0x7 << 25) | (0x7 << 28)
        );
        raw.words[0] |= (0 << 19) | (2 << 22) | (5 << 25) | (7 << 28);
        let header = decode_texture_header(raw).expect("valid swizzled TIC");
        let mapping = header.vk_component_mapping().expect("valid component mapping");
        assert_eq!(mapping.r, vk::ComponentSwizzle::ZERO);
        assert_eq!(mapping.g, vk::ComponentSwizzle::R);
        assert_eq!(mapping.b, vk::ComponentSwizzle::A);
        assert_eq!(mapping.a, vk::ComponentSwizzle::ONE);

        raw.words[0] &= !(0x7 << 28);
        raw.words[0] |= 6 << 28;
        let integer_one = decode_texture_header(raw).expect("integer-one swizzle");
        assert_eq!(
            integer_one.vk_component_mapping().expect("Vulkan mapping").a,
            vk::ComponentSwizzle::ONE,
        );
    }

    #[test]
    fn rejects_reserved_component_swizzle_selector_with_its_own_error() {
        let mut raw = sample_header_descriptor();
        raw.words[0] = (raw.words[0] & !(0x7 << 19)) | (1 << 19);
        assert_eq!(
            decode_texture_header(raw),
            Err(TexturePoolError::InvalidTextureComponentSwizzle(1)),
        );
    }

    #[test]
    fn exposes_only_the_tic_view_mip_subrange() {
        let mut raw = small_2d_header(4);
        raw.words[7] = 2 | (4 << 4);
        let header = decode_texture_header(raw).expect("valid mip view");
        assert_eq!(header.view_mip_range(), Ok((2, 3)));

        raw.words[7] = 4 | (2 << 4);
        assert_eq!(
            decode_texture_header(raw),
            Err(TexturePoolError::InvalidMipView),
        );
    }

    #[test]
    fn decodes_block_linear_rgba8_header_geometry_and_payload_size() {
        let header = decode_texture_header(sample_header_descriptor())
            .expect("valid 2D texture header");
        assert_eq!(header.format.vk_format, vk::Format::R8G8B8A8_UNORM);
        assert_eq!((header.width, header.height, header.depth_or_layers), (1920, 1080, 1));
        assert_eq!(header.texture_type, MaxwellTextureType::TwoD);
        assert_eq!(header.component_swizzle, [2, 3, 4, 5]);
        assert_eq!(header.data_address, 0x4000);
        assert_eq!(header.level_zero_byte_len, 1920 * 1080 * 4);
        assert_eq!(header.gob_height_log2, 4);
    }

    #[test]
    fn astc_format_catalog_maps_switch_codes_and_rejects_unknown_values() {
        let mut astc = sample_header_descriptor();
        astc.words[0] = (astc.words[0] & !0x7f) | 0x40;
        let header = decode_texture_header(astc).expect("ASTC 4x4 header");
        assert_eq!(header.format.vk_format, vk::Format::ASTC_4X4_UNORM_BLOCK);
        assert_eq!((header.format.block_width, header.format.block_height), (4, 4));
        let mut unsupported = sample_header_descriptor();
        unsupported.words[0] = (unsupported.words[0] & !0x7f) | 0x4f;
        assert_eq!(
            decode_texture_header(unsupported),
            Err(TexturePoolError::UnsupportedTextureFormat(0x4f)),
        );
    }

    #[test]
    fn rejects_pitch_header_and_unsupported_multisample_without_guessing() {
        let mut pitch = sample_header_descriptor();
        pitch.words[2] = (pitch.words[2] & !(0x7 << 21)) | (2 << 21);
        assert_eq!(
            decode_texture_header(pitch),
            Err(TexturePoolError::InvalidTextureHeaderVersion(2)),
        );
        let mut msaa = sample_header_descriptor();
        msaa.words[7] = 1 << 8;
        assert_eq!(
            decode_texture_header(msaa),
            Err(TexturePoolError::UnsupportedMultisampleMode(1)),
        );
    }

    fn sample_sampler_descriptor() -> RawTextureDescriptor {
        let mut words = [0u32; 8];
        words[0] = 0 | (2 << 3) | (3 << 6) | (1 << 9) | (3 << 10) | (2 << 20);
        words[1] = 2 | (2 << 4) | (3 << 6) | (128 << 12);
        words[2] = 0 | (512 << 12);
        words[4] = 0.25f32.to_bits();
        words[5] = 0.5f32.to_bits();
        words[6] = 0.75f32.to_bits();
        words[7] = 1.0f32.to_bits();
        RawTextureDescriptor { words }
    }

    #[test]
    fn decodes_sampler_wrap_filters_comparison_lod_and_border() {
        let sampler = decode_texture_sampler(sample_sampler_descriptor())
            .expect("valid sampler");
        assert_eq!(sampler.address_u, MaxwellTextureAddressMode::Repeat);
        assert_eq!(sampler.address_v, MaxwellTextureAddressMode::ClampToEdge);
        assert_eq!(sampler.address_w, MaxwellTextureAddressMode::ClampToBorder);
        assert_eq!(sampler.mag_filter, vk::Filter::LINEAR);
        assert_eq!(sampler.min_filter, vk::Filter::LINEAR);
        assert_eq!(sampler.mipmap_mode, vk::SamplerMipmapMode::LINEAR);
        assert!(sampler.compare_enable);
        assert_eq!(sampler.compare_op, vk::CompareOp::LESS_OR_EQUAL);
        assert_eq!(sampler.anisotropy, 4.0);
        assert_eq!(sampler.lod_bias, 0.5);
        assert_eq!(sampler.max_lod, 2.0);
        assert_eq!(sampler.border_color, [0.25, 0.5, 0.75, 1.0]);
        assert!(sampler.to_vk_create_info(true).is_none());
    }

    #[test]
    fn rejects_sampler_modes_not_supported_by_the_current_host_mapping() {
        let mut raw = sample_sampler_descriptor();
        raw.words[0] = (raw.words[0] & !0x7) | 7;
        assert_eq!(
            decode_texture_sampler(raw),
            Err(TexturePoolError::UnsupportedSamplerAddressMode(7)),
        );
        let mut reduction = sample_sampler_descriptor();
        reduction.words[1] |= 1 << 10;
        assert_eq!(
            decode_texture_sampler(reduction),
            Err(TexturePoolError::UnsupportedSamplerReduction(1)),
        );
        let mut lod = sample_sampler_descriptor();
        lod.words[2] = 512 | (1 << 12);
        assert_eq!(
            decode_texture_sampler(lod),
            Err(TexturePoolError::InvalidSamplerLodRange),
        );

        let mut trilinear = sample_sampler_descriptor();
        trilinear.words[1] |= 1 << 26;
        let decoded = decode_texture_sampler(trilinear).expect("descriptor fields decode");
        assert!(
            decoded.to_vk_create_info(true).is_none(),
            "unsupported trilinear optimization must not be silently ignored",
        );
    }

    fn small_2d_header(max_mip_level: u8) -> RawTextureDescriptor {
        let mut words = [0u32; 8];
        words[0] = 0x08 | (2 << 7) | (2 << 10) | (2 << 13) | (2 << 16)
            | (2 << 19) | (3 << 22) | (4 << 25) | (5 << 28);
        words[1] = 0x0000_4000;
        words[2] = 3 << 21;
        words[3] = (1 << 3) | (u32::from(max_mip_level) << 28);
        words[4] = 15 | (1 << 23);
        words[5] = 7;
        RawTextureDescriptor { words }
    }

    fn sample_tiled_16x8_rgba8() -> Vec<u8> {
        let mut tiled = vec![0u8; 512];
        for y in 0..8u64 {
            for x in 0..64u64 {
                let offset = gob_byte_offset_2d(x, y, 1, 1)
                    .expect("valid GOB byte offset") as usize;
                tiled[offset] = (y * 64 + x) as u8;
            }
        }
        tiled
    }

    #[test]
    fn deswizzles_a_full_switch1_gob_to_row_major_rgba_bytes() {
        let header = decode_texture_header(small_2d_header(0))
            .expect("valid small texture");
        assert_eq!(header.level_zero_storage_byte_len, 512);
        assert_eq!(header.storage_byte_len, 512);
        let tiled = sample_tiled_16x8_rgba8();
        let source_identity = TextureDescriptorIdentity {
            identity: crate::guest_gpu_memory_map::GuestGpuBufferIdentity {
                memory_handle: 8,
                allocation_generation: 3,
                allocation_offset: 0,
            },
            content_revision: 44,
            guest_address: 0x4000,
            byte_len: 512,
        };
        let result = deswizzle_texture_payload(header, source_identity, &tiled)
            .expect("valid block-linear payload");
        assert_eq!(result.mip_levels, 1);
        assert_eq!(result.mip_offsets[0], 0);
        assert_eq!(result.mip_byte_lengths[0], 512);
        assert_eq!(result.bytes.len(), 512);
        for (index, value) in result.bytes.iter().enumerate() {
            assert_eq!(*value, index as u8);
        }
    }

    #[test]
    fn deswizzles_each_mip_with_its_reduced_block_height() {
        let mut descriptor = small_2d_header(1);
        descriptor.words[4] = 15 | (1 << 23);
        descriptor.words[5] = 15;
        descriptor.words[3] = (1 << 3) | (1 << 28); // Two GOBs high at mip zero.
        let header = decode_texture_header(descriptor).expect("valid mipmapped image");
        assert_eq!(header.level_zero_storage_byte_len, 1024);
        assert_eq!(header.storage_byte_len, 1536);

        let mut tiled = vec![0u8; 1536];
        for y in 0..16u64 {
            for x in 0..64u64 {
                let offset = gob_byte_offset_2d(x, y, 1, 2)
                    .expect("mip-zero GOB offset") as usize;
                tiled[offset] = (y * 64 + x) as u8;
            }
        }
        for y in 0..8u64 {
            for x in 0..32u64 {
                let offset = 1024 + gob_byte_offset_2d(x, y, 1, 1)
                    .expect("mip-one GOB offset") as usize;
                tiled[offset] = (0x80 + y * 32 + x) as u8;
            }
        }
        let source_identity = TextureDescriptorIdentity {
            identity: crate::guest_gpu_memory_map::GuestGpuBufferIdentity {
                memory_handle: 8,
                allocation_generation: 4,
                allocation_offset: 0,
            },
            content_revision: 45,
            guest_address: 0x4000,
            byte_len: 1536,
        };
        let result = deswizzle_texture_payload(header, source_identity, &tiled)
            .expect("two-level block-linear payload");
        assert_eq!(result.mip_levels, 2);
        assert_eq!(result.mip_offsets[0], 0);
        assert_eq!(result.mip_offsets[1], 1024);
        assert_eq!(result.mip_byte_lengths[0], 1024);
        assert_eq!(result.mip_byte_lengths[1], 256);
        for index in 0..1024usize {
            assert_eq!(result.bytes[index], (index & 0xff) as u8);
        }
        for index in 0..256usize {
            assert_eq!(result.bytes[1024 + index], (0x80 + index) as u8);
        }
    }

    #[derive(Clone)]
    struct TextureMemoryRegion {
        base: u64,
        bytes: Vec<u8>,
        identity: crate::guest_gpu_memory_map::GuestGpuBufferIdentity,
        revision: u64,
    }

    struct TextureMemoryReader {
        regions: Vec<TextureMemoryRegion>,
        mutate_revision_on_copy: bool,
    }

    impl GuestGpuMemoryReader for TextureMemoryReader {
        type Error = ();

        fn identity_and_revision(
            &self,
            gpu_va: u64,
            byte_len: usize,
        ) -> Result<(crate::guest_gpu_memory_map::GuestGpuBufferIdentity, u64), Self::Error> {
            let length = u64::try_from(byte_len).map_err(|_| ())?;
            let region = self.regions.iter().find(|region| {
                gpu_va >= region.base
                    && gpu_va.checked_add(length).is_some_and(|end| {
                        end <= region.base + region.bytes.len() as u64
                    })
            }).ok_or(())?;
            let mut identity = region.identity;
            identity.allocation_offset = identity.allocation_offset
                .checked_add(gpu_va - region.base)
                .ok_or(())?;
            Ok((identity, region.revision))
        }

        fn read_with_identity_and_revision(
            &self,
            gpu_va: u64,
            expected: crate::guest_gpu_memory_map::GuestGpuBufferIdentity,
            output: &mut [u8],
        ) -> Result<u64, Self::Error> {
            let region = self.regions.iter().find(|region| {
                expected.memory_handle == region.identity.memory_handle
                    && expected.allocation_generation == region.identity.allocation_generation
                    && gpu_va >= region.base
                    && gpu_va.checked_add(output.len() as u64).is_some_and(|end| {
                        end <= region.base + region.bytes.len() as u64
                    })
                    && expected.allocation_offset
                        == region.identity.allocation_offset + (gpu_va - region.base)
            }).ok_or(())?;
            let start = usize::try_from(gpu_va - region.base).map_err(|_| ())?;
            let end = start.checked_add(output.len()).ok_or(())?;
            output.copy_from_slice(region.bytes.get(start..end).ok_or(())?);
            Ok(region.revision + u64::from(self.mutate_revision_on_copy))
        }
    }

    fn descriptor_bytes(descriptor: RawTextureDescriptor) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(32);
        for word in descriptor.words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    fn texture_reader(mutate_revision_on_copy: bool) -> TextureMemoryReader {
        let header = descriptor_bytes(small_2d_header(0));
        let sampler = descriptor_bytes(sample_sampler_descriptor());
        let mut header_pool = RawTextureDescriptorPoolState::default();
        header_pool.address_lower = RawMethodValue { raw: 0x1000, valid: 1 };
        header_pool.maximum_index = RawMethodValue { raw: 0, valid: 1 };
        header_pool.address_upper = RawMethodValue { raw: 0, valid: 1 };
        let _ = header_pool;
        TextureMemoryReader {
            regions: vec![
                TextureMemoryRegion {
                    base: 0x1000,
                    bytes: header,
                    identity: crate::guest_gpu_memory_map::GuestGpuBufferIdentity {
                        memory_handle: 10, allocation_generation: 1, allocation_offset: 0,
                    },
                    revision: 7,
                },
                TextureMemoryRegion {
                    base: 0x2000,
                    bytes: sampler,
                    identity: crate::guest_gpu_memory_map::GuestGpuBufferIdentity {
                        memory_handle: 11, allocation_generation: 1, allocation_offset: 0,
                    },
                    revision: 9,
                },
                TextureMemoryRegion {
                    base: 0x4000,
                    bytes: sample_tiled_16x8_rgba8(),
                    identity: crate::guest_gpu_memory_map::GuestGpuBufferIdentity {
                        memory_handle: 12, allocation_generation: 1, allocation_offset: 0,
                    },
                    revision: 13,
                },
            ],
            mutate_revision_on_copy,
        }
    }

    fn texture_snapshot() -> MaxwellRenderStateSnapshot {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.texture_header_pool = RawTextureDescriptorPoolState {
            address_upper: RawMethodValue { raw: 0, valid: 1 },
            address_lower: RawMethodValue { raw: 0x1000, valid: 1 },
            maximum_index: RawMethodValue { raw: 0, valid: 1 },
        };
        snapshot.texture_sampler_pool = RawTextureDescriptorPoolState {
            address_upper: RawMethodValue { raw: 0, valid: 1 },
            address_lower: RawMethodValue { raw: 0x2000, valid: 1 },
            maximum_index: RawMethodValue { raw: 0, valid: 1 },
        };
        snapshot
    }

    #[test]
    fn resolves_tic_tsc_and_reads_a_revision_checked_guest_texture() {
        let reader = texture_reader(false);
        let (binding, payload) = read_and_deswizzle_texture(
            &texture_snapshot(), 0, 0, &reader,
        ).expect("resolve and read guest texture");
        assert_eq!(binding.header_descriptor.identity.memory_handle, 10);
        assert_eq!(binding.sampler_descriptor.identity.memory_handle, 11);
        assert_eq!(binding.image_data.identity.memory_handle, 12);
        assert_eq!(binding.image_data.content_revision, 13);
        assert_eq!(payload.source.content_revision, 13);
        assert_eq!(payload.bytes, (0u16..512).map(|x| x as u8).collect::<Vec<_>>());
    }

    #[test]
    fn texture_read_rejects_a_content_revision_change_between_validate_and_copy() {
        let reader = texture_reader(true);
        assert_eq!(
            read_and_deswizzle_texture(&texture_snapshot(), 0, 0, &reader).err(),
            Some(TexturePoolError::GuestMemoryChanged),
        );
    }



    #[test]
    fn prepares_tightly_packed_vulkan_buffer_image_copies_for_each_mip() {
        let mut descriptor = small_2d_header(1);
        descriptor.words[4] = 15 | (1 << 23);
        descriptor.words[5] = 15;
        descriptor.words[3] = (1 << 3) | (1 << 28);
        let header = decode_texture_header(descriptor).expect("valid two-mip header");
        let tiled = vec![0u8; 1536];
        let result = deswizzle_texture_payload(
            header,
            TextureDescriptorIdentity {
                identity: crate::guest_gpu_memory_map::GuestGpuBufferIdentity {
                    memory_handle: 15, allocation_generation: 1, allocation_offset: 0,
                },
                content_revision: 1,
                guest_address: 0x4000,
                byte_len: 1536,
            },
            &tiled,
        ).expect("deswizzle two-level test image");
        let copies = result.vk_buffer_image_copy_regions().expect("Vulkan mip copy regions");
        assert_eq!(copies.len(), 2);
        assert_eq!(copies[0].buffer_offset, 0);
        assert_eq!(copies[0].image_extent.width, 16);
        assert_eq!(copies[0].image_extent.height, 16);
        assert_eq!(copies[1].buffer_offset, 1024);
        assert_eq!(copies[1].image_extent.width, 8);
        assert_eq!(copies[1].image_extent.height, 8);
        assert_eq!(copies[1].image_subresource.mip_level, 1);
    }


}
