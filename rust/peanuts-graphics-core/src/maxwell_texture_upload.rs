//! Maxwell-to-Vulkan texture format/sampler translation and Tegra X1
//! block-linear (GOB) deswizzling for linear/optimal `VkImage` uploads.
//!
//! Designed for Nothing Phone 3a (A059) / Adreno 810:
//! - Maps all 14 ASTC 2D formats to native `VK_FORMAT_ASTC_*_BLOCK` formats.
//! - Capability-gates ASTC, BC/DXT, ETC2/EAC, and anisotropic filtering.
//! - Deswizzles Tegra X1 64B x 8-row (512-byte) GOB block-linear layouts for
//!   both uncompressed texels and block-compressed formats (ASTC/BC/ETC2).
//! - Bounds texture/sampler cache counts and per-upload byte budgets.

use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use crate::maxwell_texture_desc::{
    MaxwellTicDescriptor, MaxwellTscDescriptor, TicComponentFormat, TicDataType, TicMemoryLayout,
    TicSwizzle, TicTextureType, TscAddressMode, TscDepthCompareFunc, TscMagFilter, TscMinFilter,
    TscMipFilter, TscReductionFilter,
};
use ash::{vk, Device};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use crate::memory_pools::{
    reserve_active_memory_pool, resize_active_memory_pool_lease,
    MemoryPoolKind, MemoryPoolLease,
};

/// Tegra X1 Group of Bytes (GOB) width in bytes.
pub const TEGRA_GOB_WIDTH_BYTES: usize = 64;
/// Tegra X1 GOB height in rows (texel rows or compressed-block rows).
pub const TEGRA_GOB_HEIGHT_ROWS: usize = 8;
/// Tegra X1 GOB size in bytes (`64 * 8 = 512`).
pub const TEGRA_GOB_SIZE_BYTES: usize = TEGRA_GOB_WIDTH_BYTES * TEGRA_GOB_HEIGHT_ROWS;
/// Upper bound on cached guest `VkImage`/`VkImageView` entries.
pub const MAX_CACHED_GUEST_TEXTURES: usize = 64;
/// Upper bound on cached guest `VkSampler` entries.
pub const MAX_CACHED_GUEST_SAMPLERS: usize = 64;
/// Total device-local allocation budget for cached guest texture images.
pub const MAX_CACHED_GUEST_TEXTURE_ALLOCATION_BYTES: u64 = 192 * 1024 * 1024;
/// Upper bound on a single guest texture staging upload (16 MiB).
pub const MAX_SINGLE_TEXTURE_UPLOAD_BYTES: usize = 16 * 1024 * 1024;
/// Upper bound on per-frame `COMBINED_IMAGE_SAMPLER` descriptor sets.
pub const MAX_TEXTURE_DESCRIPTOR_POOL_SETS: u32 = 64;
/// Upper bound on per-frame `COMBINED_IMAGE_SAMPLER` descriptors.
pub const MAX_TEXTURE_DESCRIPTOR_POOL_SAMPLERS: u32 = 256;

/// Device texture/sampler feature flags used to gate TIC/TSC translation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextureDeviceCapabilities {
    pub texture_compression_astc_ldr: bool,
    pub texture_compression_bc: bool,
    pub texture_compression_etc2: bool,
    pub sampler_anisotropy: bool,
    pub max_sampler_anisotropy: u8,
    pub max_image_dimension_2d: u32,
}

impl TextureDeviceCapabilities {
    /// Conservative baseline matching Vulkan 1.1 mobile devices (Adreno 810
    /// typically advertises ASTC LDR + ETC2 + anisotropy).
    pub const fn vulkan_1_1_adreno_baseline() -> Self {
        Self {
            texture_compression_astc_ldr: true,
            texture_compression_bc: false,
            texture_compression_etc2: true,
            sampler_anisotropy: true,
            max_sampler_anisotropy: 16,
            max_image_dimension_2d: 4096,
        }
    }

    pub fn from_physical_device(
        properties: &vk::PhysicalDeviceProperties,
        features: &vk::PhysicalDeviceFeatures,
    ) -> Self {
        Self {
            texture_compression_astc_ldr: features.texture_compression_astc_ldr == vk::TRUE,
            texture_compression_bc: features.texture_compression_bc == vk::TRUE,
            texture_compression_etc2: features.texture_compression_etc2 == vk::TRUE,
            sampler_anisotropy: features.sampler_anisotropy == vk::TRUE,
            max_sampler_anisotropy: properties.limits.max_sampler_anisotropy.clamp(1.0, 16.0) as u8,
            max_image_dimension_2d: properties.limits.max_image_dimension2_d,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextureUploadError {
    UnsupportedFormat(TicComponentFormat, TicDataType),
    UnsupportedTextureType(TicTextureType),
    MissingDeviceFeature(&'static str),
    DimensionLimitExceeded { width: u32, height: u32, max: u32 },
    UnsupportedMultisampleCount(u8),
    InvalidPitchAlignment(u32),
    InvalidBlockDimensions,
    UploadBudgetExceeded,
    SourceBufferTooSmall { required: usize, provided: usize },
    ArithmeticOverflow,
    UnsupportedReductionFilter(TscReductionFilter),
    Vulkan(vk::Result),
    NoCompatibleMemoryType,
    TextureCacheFull,
    SamplerCacheFull,
    InvalidTextureCacheIdentity,
    MemoryPool(crate::memory_pools::MemoryPoolError),
}

impl From<vk::Result> for TextureUploadError {
    fn from(error: vk::Result) -> Self {
        Self::Vulkan(error)
    }
}

/// Geometry of a single 2D image level (uncompressed texels or compressed blocks).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageLevelFormatInfo {
    pub vk_format: vk::Format,
    /// Block width in texels (`1` for uncompressed formats, `4..=12` for ASTC/BC/ETC2).
    pub block_width: u32,
    /// Block height in texels (`1` for uncompressed formats, `4..=12` for ASTC/BC/ETC2).
    pub block_height: u32,
    /// Bytes per texel (uncompressed) or per compressed block (`8` or `16`).
    pub bytes_per_block: usize,
    pub is_compressed: bool,
    pub is_depth: bool,
}

impl ImageLevelFormatInfo {
    /// Computes linear tightly-packed row pitch, block rows, and total byte size.
    pub fn linear_level_bytes(
        self,
        width: u32,
        height: u32,
    ) -> Result<(usize, usize, usize), TextureUploadError> {
        if width == 0 || height == 0 {
            return Err(TextureUploadError::InvalidBlockDimensions);
        }
        let blocks_x = width.div_ceil(self.block_width) as usize;
        let blocks_y = height.div_ceil(self.block_height) as usize;
        let row_bytes = blocks_x
            .checked_mul(self.bytes_per_block)
            .ok_or(TextureUploadError::ArithmeticOverflow)?;
        let total = row_bytes
            .checked_mul(blocks_y)
            .ok_or(TextureUploadError::ArithmeticOverflow)?;
        Ok((row_bytes, blocks_y, total))
    }

    /// Computes exact Tegra X1 block-linear byte size for a 2D level.
    pub fn block_linear_level_bytes(
        self,
        width: u32,
        height: u32,
        gobs_per_block_width: u8,
        gobs_per_block_height: u8,
    ) -> Result<(usize, usize, usize), TextureUploadError> {
        if gobs_per_block_width == 0
            || gobs_per_block_height == 0
            || !gobs_per_block_width.is_power_of_two()
            || !gobs_per_block_height.is_power_of_two()
        {
            return Err(TextureUploadError::InvalidBlockDimensions);
        }
        let (row_bytes, blocks_y, _) = self.linear_level_bytes(width, height)?;
        let gobs_x = row_bytes.div_ceil(TEGRA_GOB_WIDTH_BYTES);
        let gobs_y = blocks_y.div_ceil(TEGRA_GOB_HEIGHT_ROWS);
        let bw = usize::from(gobs_per_block_width);
        let bh = usize::from(gobs_per_block_height);
        let blocks_per_row = gobs_x.div_ceil(bw);
        let blocks_per_col = gobs_y.div_ceil(bh);
        let block_bytes = bw
            .checked_mul(bh)
            .and_then(|v| v.checked_mul(TEGRA_GOB_SIZE_BYTES))
            .ok_or(TextureUploadError::ArithmeticOverflow)?;
        let total = blocks_per_row
            .checked_mul(blocks_per_col)
            .and_then(|v| v.checked_mul(block_bytes))
            .ok_or(TextureUploadError::ArithmeticOverflow)?;
        Ok((gobs_x, gobs_y, total))
    }
}

/// Maps a Maxwell TIC descriptor to a validated Vulkan 2D format and block metrics.
pub fn map_tic_format_to_vk(
    tic: &MaxwellTicDescriptor,
    caps: &TextureDeviceCapabilities,
) -> Result<ImageLevelFormatInfo, TextureUploadError> {
    let dt = tic.data_types[0];
    let srgb = tic.srgb;

    if let Some((bw, bh)) = tic.format.astc_block_dims() {
        if !caps.texture_compression_astc_ldr {
            return Err(TextureUploadError::MissingDeviceFeature(
                "textureCompressionASTC_LDR",
            ));
        }
        let vk_format = match (tic.format, srgb) {
            (TicComponentFormat::Astc2d4x4, false) => vk::Format::ASTC_4X4_UNORM_BLOCK,
            (TicComponentFormat::Astc2d4x4, true) => vk::Format::ASTC_4X4_SRGB_BLOCK,
            (TicComponentFormat::Astc2d5x4, false) => vk::Format::ASTC_5X4_UNORM_BLOCK,
            (TicComponentFormat::Astc2d5x4, true) => vk::Format::ASTC_5X4_SRGB_BLOCK,
            (TicComponentFormat::Astc2d5x5, false) => vk::Format::ASTC_5X5_UNORM_BLOCK,
            (TicComponentFormat::Astc2d5x5, true) => vk::Format::ASTC_5X5_SRGB_BLOCK,
            (TicComponentFormat::Astc2d6x5, false) => vk::Format::ASTC_6X5_UNORM_BLOCK,
            (TicComponentFormat::Astc2d6x5, true) => vk::Format::ASTC_6X5_SRGB_BLOCK,
            (TicComponentFormat::Astc2d6x6, false) => vk::Format::ASTC_6X6_UNORM_BLOCK,
            (TicComponentFormat::Astc2d6x6, true) => vk::Format::ASTC_6X6_SRGB_BLOCK,
            (TicComponentFormat::Astc2d8x5, false) => vk::Format::ASTC_8X5_UNORM_BLOCK,
            (TicComponentFormat::Astc2d8x5, true) => vk::Format::ASTC_8X5_SRGB_BLOCK,
            (TicComponentFormat::Astc2d8x6, false) => vk::Format::ASTC_8X6_UNORM_BLOCK,
            (TicComponentFormat::Astc2d8x6, true) => vk::Format::ASTC_8X6_SRGB_BLOCK,
            (TicComponentFormat::Astc2d8x8, false) => vk::Format::ASTC_8X8_UNORM_BLOCK,
            (TicComponentFormat::Astc2d8x8, true) => vk::Format::ASTC_8X8_SRGB_BLOCK,
            (TicComponentFormat::Astc2d10x5, false) => vk::Format::ASTC_10X5_UNORM_BLOCK,
            (TicComponentFormat::Astc2d10x5, true) => vk::Format::ASTC_10X5_SRGB_BLOCK,
            (TicComponentFormat::Astc2d10x6, false) => vk::Format::ASTC_10X6_UNORM_BLOCK,
            (TicComponentFormat::Astc2d10x6, true) => vk::Format::ASTC_10X6_SRGB_BLOCK,
            (TicComponentFormat::Astc2d10x8, false) => vk::Format::ASTC_10X8_UNORM_BLOCK,
            (TicComponentFormat::Astc2d10x8, true) => vk::Format::ASTC_10X8_SRGB_BLOCK,
            (TicComponentFormat::Astc2d10x10, false) => vk::Format::ASTC_10X10_UNORM_BLOCK,
            (TicComponentFormat::Astc2d10x10, true) => vk::Format::ASTC_10X10_SRGB_BLOCK,
            (TicComponentFormat::Astc2d12x10, false) => vk::Format::ASTC_12X10_UNORM_BLOCK,
            (TicComponentFormat::Astc2d12x10, true) => vk::Format::ASTC_12X10_SRGB_BLOCK,
            (TicComponentFormat::Astc2d12x12, false) => vk::Format::ASTC_12X12_UNORM_BLOCK,
            (TicComponentFormat::Astc2d12x12, true) => vk::Format::ASTC_12X12_SRGB_BLOCK,
            _ => unreachable!(),
        };
        return Ok(ImageLevelFormatInfo {
            vk_format,
            block_width: u32::from(bw),
            block_height: u32::from(bh),
            bytes_per_block: 16,
            is_compressed: true,
            is_depth: false,
        });
    }

    let make = |vk_format, bytes_per_block, is_depth| {
        Ok(ImageLevelFormatInfo {
            vk_format,
            block_width: 1,
            block_height: 1,
            bytes_per_block,
            is_compressed: false,
            is_depth,
        })
    };
    let make_bc = |vk_format, bytes_per_block| {
        if !caps.texture_compression_bc {
            return Err(TextureUploadError::MissingDeviceFeature("textureCompressionBC"));
        }
        Ok(ImageLevelFormatInfo {
            vk_format,
            block_width: 4,
            block_height: 4,
            bytes_per_block,
            is_compressed: true,
            is_depth: false,
        })
    };
    let make_etc2 = |vk_format, bytes_per_block| {
        if !caps.texture_compression_etc2 {
            return Err(TextureUploadError::MissingDeviceFeature("textureCompressionETC2"));
        }
        Ok(ImageLevelFormatInfo {
            vk_format,
            block_width: 4,
            block_height: 4,
            bytes_per_block,
            is_compressed: true,
            is_depth: false,
        })
    };

    match (tic.format, dt, srgb) {
        (TicComponentFormat::A8B8G8R8 | TicComponentFormat::X8B8G8R8, TicDataType::Unorm, false) => {
            make(vk::Format::R8G8B8A8_UNORM, 4, false)
        }
        (TicComponentFormat::A8B8G8R8 | TicComponentFormat::X8B8G8R8, TicDataType::Unorm, true) => {
            make(vk::Format::R8G8B8A8_SRGB, 4, false)
        }
        (TicComponentFormat::A8B8G8R8, TicDataType::Snorm, false) => {
            make(vk::Format::R8G8B8A8_SNORM, 4, false)
        }
        (TicComponentFormat::A8B8G8R8, TicDataType::Uint, false) => {
            make(vk::Format::R8G8B8A8_UINT, 4, false)
        }
        (TicComponentFormat::A8B8G8R8, TicDataType::Sint, false) => {
            make(vk::Format::R8G8B8A8_SINT, 4, false)
        }
        (TicComponentFormat::B5G6R5, TicDataType::Unorm, false) => {
            make(vk::Format::R5G6B5_UNORM_PACK16, 2, false)
        }
        (TicComponentFormat::A2B10G10R10, TicDataType::Unorm, false) => {
            make(vk::Format::A2B10G10R10_UNORM_PACK32, 4, false)
        }
        (TicComponentFormat::G8R8, TicDataType::Unorm, false) => {
            make(vk::Format::R8G8_UNORM, 2, false)
        }
        (TicComponentFormat::R8, TicDataType::Unorm, false) => {
            make(vk::Format::R8_UNORM, 1, false)
        }
        (TicComponentFormat::R16, TicDataType::Unorm, false) => {
            make(vk::Format::R16_UNORM, 2, false)
        }
        (TicComponentFormat::R16, TicDataType::Float, false) => {
            make(vk::Format::R16_SFLOAT, 2, false)
        }
        (TicComponentFormat::R16G16, TicDataType::Float, false) => {
            make(vk::Format::R16G16_SFLOAT, 4, false)
        }
        (TicComponentFormat::R16G16B16A16, TicDataType::Float, false) => {
            make(vk::Format::R16G16B16A16_SFLOAT, 8, false)
        }
        (TicComponentFormat::R32, TicDataType::Float, false) => {
            make(vk::Format::R32_SFLOAT, 4, false)
        }
        (TicComponentFormat::R32G32, TicDataType::Float, false) => {
            make(vk::Format::R32G32_SFLOAT, 8, false)
        }
        (TicComponentFormat::R32G32B32A32, TicDataType::Float, false) => {
            make(vk::Format::R32G32B32A32_SFLOAT, 16, false)
        }
        (TicComponentFormat::Dxt1, _, false) => make_bc(vk::Format::BC1_RGBA_UNORM_BLOCK, 8),
        (TicComponentFormat::Dxt1, _, true) => make_bc(vk::Format::BC1_RGBA_SRGB_BLOCK, 8),
        (TicComponentFormat::Dxt23, _, false) => make_bc(vk::Format::BC2_UNORM_BLOCK, 16),
        (TicComponentFormat::Dxt23, _, true) => make_bc(vk::Format::BC2_SRGB_BLOCK, 16),
        (TicComponentFormat::Dxt45, _, false) => make_bc(vk::Format::BC3_UNORM_BLOCK, 16),
        (TicComponentFormat::Dxt45, _, true) => make_bc(vk::Format::BC3_SRGB_BLOCK, 16),
        (TicComponentFormat::Dxn1, TicDataType::Unorm, false) => {
            make_bc(vk::Format::BC4_UNORM_BLOCK, 8)
        }
        (TicComponentFormat::Dxn1, TicDataType::Snorm, false) => {
            make_bc(vk::Format::BC4_SNORM_BLOCK, 8)
        }
        (TicComponentFormat::Dxn2, TicDataType::Unorm, false) => {
            make_bc(vk::Format::BC5_UNORM_BLOCK, 16)
        }
        (TicComponentFormat::Dxn2, TicDataType::Snorm, false) => {
            make_bc(vk::Format::BC5_SNORM_BLOCK, 16)
        }
        (TicComponentFormat::Bc6hUf16, _, false) => make_bc(vk::Format::BC6H_UFLOAT_BLOCK, 16),
        (TicComponentFormat::Bc6hSf16, _, false) => make_bc(vk::Format::BC6H_SFLOAT_BLOCK, 16),
        (TicComponentFormat::Bc7u, _, false) => make_bc(vk::Format::BC7_UNORM_BLOCK, 16),
        (TicComponentFormat::Bc7u, _, true) => make_bc(vk::Format::BC7_SRGB_BLOCK, 16),
        (TicComponentFormat::Etc2Rgb, _, false) => make_etc2(vk::Format::ETC2_R8G8B8_UNORM_BLOCK, 8),
        (TicComponentFormat::Etc2Rgb, _, true) => make_etc2(vk::Format::ETC2_R8G8B8_SRGB_BLOCK, 8),
        (TicComponentFormat::Etc2RgbPta, _, false) => {
            make_etc2(vk::Format::ETC2_R8G8B8A1_UNORM_BLOCK, 8)
        }
        (TicComponentFormat::Etc2RgbPta, _, true) => {
            make_etc2(vk::Format::ETC2_R8G8B8A1_SRGB_BLOCK, 8)
        }
        (TicComponentFormat::Etc2Rgba, _, false) => {
            make_etc2(vk::Format::ETC2_R8G8B8A8_UNORM_BLOCK, 16)
        }
        (TicComponentFormat::Etc2Rgba, _, true) => {
            make_etc2(vk::Format::ETC2_R8G8B8A8_SRGB_BLOCK, 16)
        }
        (TicComponentFormat::Eac, TicDataType::Unorm, false) => {
            make_etc2(vk::Format::EAC_R11_UNORM_BLOCK, 8)
        }
        (TicComponentFormat::Eac, TicDataType::Snorm, false) => {
            make_etc2(vk::Format::EAC_R11_SNORM_BLOCK, 8)
        }
        (TicComponentFormat::EacX2, TicDataType::Unorm, false) => {
            make_etc2(vk::Format::EAC_R11G11_UNORM_BLOCK, 16)
        }
        (TicComponentFormat::EacX2, TicDataType::Snorm, false) => {
            make_etc2(vk::Format::EAC_R11G11_SNORM_BLOCK, 16)
        }
        (TicComponentFormat::Z16, _, false) => make(vk::Format::D16_UNORM, 2, true),
        (TicComponentFormat::Zf32, _, false) => make(vk::Format::D32_SFLOAT, 4, true),
        (TicComponentFormat::Z24S8 | TicComponentFormat::S8Z24, _, false) => {
            make(vk::Format::D24_UNORM_S8_UINT, 4, true)
        }
        _ => Err(TextureUploadError::UnsupportedFormat(tic.format, dt)),
    }
}

pub fn map_tic_swizzle_to_vk(swizzle: TicSwizzle) -> vk::ComponentSwizzle {
    match swizzle {
        TicSwizzle::Zero => vk::ComponentSwizzle::ZERO,
        TicSwizzle::R => vk::ComponentSwizzle::R,
        TicSwizzle::G => vk::ComponentSwizzle::G,
        TicSwizzle::B => vk::ComponentSwizzle::B,
        TicSwizzle::A => vk::ComponentSwizzle::A,
        TicSwizzle::OneInt | TicSwizzle::OneFloat => vk::ComponentSwizzle::ONE,
    }
}

pub fn map_tsc_address_mode_to_vk(mode: TscAddressMode) -> vk::SamplerAddressMode {
    match mode {
        TscAddressMode::Wrap => vk::SamplerAddressMode::REPEAT,
        TscAddressMode::Mirror => vk::SamplerAddressMode::MIRRORED_REPEAT,
        TscAddressMode::ClampToEdge | TscAddressMode::ClampOgl => {
            vk::SamplerAddressMode::CLAMP_TO_EDGE
        }
        TscAddressMode::Border => vk::SamplerAddressMode::CLAMP_TO_BORDER,
        TscAddressMode::MirrorOnceClampToEdge
        | TscAddressMode::MirrorOnceBorder
        | TscAddressMode::MirrorOnceClampOgl => vk::SamplerAddressMode::MIRROR_CLAMP_TO_EDGE,
    }
}

pub fn map_tsc_compare_op_to_vk(func: TscDepthCompareFunc) -> vk::CompareOp {
    match func {
        TscDepthCompareFunc::Never => vk::CompareOp::NEVER,
        TscDepthCompareFunc::Less => vk::CompareOp::LESS,
        TscDepthCompareFunc::Equal => vk::CompareOp::EQUAL,
        TscDepthCompareFunc::LessEqual => vk::CompareOp::LESS_OR_EQUAL,
        TscDepthCompareFunc::Greater => vk::CompareOp::GREATER,
        TscDepthCompareFunc::NotEqual => vk::CompareOp::NOT_EQUAL,
        TscDepthCompareFunc::GreaterEqual => vk::CompareOp::GREATER_OR_EQUAL,
        TscDepthCompareFunc::Always => vk::CompareOp::ALWAYS,
    }
}

/// Converts a decoded Maxwell TSC descriptor into a Vulkan sampler description.
pub fn build_vk_sampler_create_info(
    tsc: &MaxwellTscDescriptor,
    caps: &TextureDeviceCapabilities,
) -> Result<vk::SamplerCreateInfo<'static>, TextureUploadError> {
    if tsc.reduction_filter != TscReductionFilter::None {
        return Err(TextureUploadError::UnsupportedReductionFilter(
            tsc.reduction_filter,
        ));
    }
    let mag_filter = match tsc.mag_filter {
        TscMagFilter::Point => vk::Filter::NEAREST,
        TscMagFilter::Linear | TscMagFilter::Vcaa4Tap | TscMagFilter::Vcaa8Tap => vk::Filter::LINEAR,
    };
    let min_filter = match tsc.min_filter {
        TscMinFilter::Point => vk::Filter::NEAREST,
        TscMinFilter::Linear | TscMinFilter::Aniso => vk::Filter::LINEAR,
    };
    let mipmap_mode = match tsc.mip_filter {
        TscMipFilter::None | TscMipFilter::Point => vk::SamplerMipmapMode::NEAREST,
        TscMipFilter::Linear => vk::SamplerMipmapMode::LINEAR,
    };
    let wants_aniso = tsc.max_anisotropy > 1 && tsc.min_filter == TscMinFilter::Aniso;
    let anisotropy_enable = wants_aniso && caps.sampler_anisotropy;
    let max_anisotropy = if anisotropy_enable {
        f32::from(tsc.max_anisotropy.min(caps.max_sampler_anisotropy))
    } else {
        1.0
    };
    let max_lod = if tsc.mip_filter == TscMipFilter::None {
        tsc.min_lod_clamp().min(0.25)
    } else {
        tsc.max_lod_clamp().max(tsc.min_lod_clamp())
    };
    let border_color = if tsc.border_color_rgba[3] == 0.0 {
        vk::BorderColor::FLOAT_TRANSPARENT_BLACK
    } else if tsc.border_color_rgba[0] >= 0.5
        && tsc.border_color_rgba[1] >= 0.5
        && tsc.border_color_rgba[2] >= 0.5
    {
        vk::BorderColor::FLOAT_OPAQUE_WHITE
    } else {
        vk::BorderColor::FLOAT_OPAQUE_BLACK
    };

    Ok(vk::SamplerCreateInfo::default()
        .mag_filter(mag_filter)
        .min_filter(min_filter)
        .mipmap_mode(mipmap_mode)
        .address_mode_u(map_tsc_address_mode_to_vk(tsc.address_u))
        .address_mode_v(map_tsc_address_mode_to_vk(tsc.address_v))
        .address_mode_w(map_tsc_address_mode_to_vk(tsc.address_p))
        .mip_lod_bias(tsc.mip_lod_bias())
        .anisotropy_enable(anisotropy_enable)
        .max_anisotropy(max_anisotropy)
        .compare_enable(tsc.depth_compare)
        .compare_op(map_tsc_compare_op_to_vk(tsc.depth_compare_func))
        .min_lod(tsc.min_lod_clamp())
        .max_lod(max_lod)
        .border_color(border_color)
        .unnormalized_coordinates(tsc.force_unnormalized_coords))
}

/// Computes the byte offset of `(x_byte, y)` inside a single 512-byte Tegra X1
/// GOB (`64 bytes wide x 8 rows tall`).
#[inline]
pub const fn tegra_gob_inner_offset(x_byte: usize, y: usize) -> usize {
    let xb = x_byte & 63;
    let yr = y & 7;
    ((xb >> 5) << 8) | ((yr >> 1) << 6) | (((xb >> 4) & 1) << 5) | ((yr & 1) << 4) | (xb & 15)
}

/// Deswizzles a 2D Tegra X1 block-linear surface (uncompressed or compressed
/// ASTC/BC/ETC2 blocks) into tightly-packed linear bytes ready for
/// `vkCmdCopyBufferToImage`.
pub fn deswizzle_block_linear_2d(
    src: &[u8],
    info: ImageLevelFormatInfo,
    width: u32,
    height: u32,
    gobs_per_block_width: u8,
    gobs_per_block_height: u8,
    dst: &mut Vec<u8>,
) -> Result<(), TextureUploadError> {
    let (row_bytes, blocks_y, linear_total) = info.linear_level_bytes(width, height)?;
    if linear_total > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
        return Err(TextureUploadError::UploadBudgetExceeded);
    }
    let (gobs_x, _gobs_y, swizzled_total) =
        info.block_linear_level_bytes(width, height, gobs_per_block_width, gobs_per_block_height)?;
    if src.len() < swizzled_total {
        return Err(TextureUploadError::SourceBufferTooSmall {
            required: swizzled_total,
            provided: src.len(),
        });
    }

    dst.clear();
    dst.resize(linear_total, 0);

    let bw = usize::from(gobs_per_block_width);
    let bh = usize::from(gobs_per_block_height);
    let blocks_per_row = gobs_x.div_ceil(bw);
    let block_bytes = bw * bh * TEGRA_GOB_SIZE_BYTES;

    // Copy in 16-byte sectors whenever aligned (true for ASTC/BC/ETC2 and most RGBA rows),
    // falling back to byte-exact copies for narrow tails.
    for y in 0..blocks_y {
        let gob_y = y / TEGRA_GOB_HEIGHT_ROWS;
        let block_y = gob_y / bh;
        let gob_y_in_block = gob_y % bh;
        let dst_row_start = y * row_bytes;
        let mut x_byte = 0usize;
        while x_byte < row_bytes {
            let gob_x = x_byte / TEGRA_GOB_WIDTH_BYTES;
            let block_x = gob_x / bw;
            let gob_x_in_block = gob_x % bw;
            let gob_base = (block_y * blocks_per_row + block_x) * block_bytes
                + (gob_y_in_block * bw + gob_x_in_block) * TEGRA_GOB_SIZE_BYTES;
            let src_off = gob_base + tegra_gob_inner_offset(x_byte, y);
            let sector_rem = 16 - (x_byte & 15);
            let row_rem = row_bytes - x_byte;
            let chunk = sector_rem.min(row_rem);
            let dst_off = dst_row_start + x_byte;
            dst[dst_off..dst_off + chunk].copy_from_slice(&src[src_off..src_off + chunk]);
            x_byte += chunk;
        }
    }
    Ok(())
}

/// Inverse of `deswizzle_block_linear_2d`: packs tightly-pitched linear
/// texel/block rows into the exact Tegra X1 block-linear GOB byte layout.
/// Padding bytes in the final GOBs are zeroed deterministically.
pub fn swizzle_block_linear_2d(
    src: &[u8],
    info: ImageLevelFormatInfo,
    width: u32,
    height: u32,
    gobs_per_block_width: u8,
    gobs_per_block_height: u8,
    dst: &mut Vec<u8>,
) -> Result<(), TextureUploadError> {
    let (row_bytes, blocks_y, linear_total) = info.linear_level_bytes(width, height)?;
    if src.len() < linear_total {
        return Err(TextureUploadError::SourceBufferTooSmall {
            required: linear_total,
            provided: src.len(),
        });
    }
    if linear_total > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
        return Err(TextureUploadError::UploadBudgetExceeded);
    }
    let (gobs_x, _, swizzled_total) = info.block_linear_level_bytes(
        width, height, gobs_per_block_width, gobs_per_block_height,
    )?;
    if swizzled_total > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
        return Err(TextureUploadError::UploadBudgetExceeded);
    }
    let bw = usize::from(gobs_per_block_width);
    let bh = usize::from(gobs_per_block_height);
    let blocks_per_row = gobs_x.div_ceil(bw);
    let block_bytes = bw.checked_mul(bh)
        .and_then(|v| v.checked_mul(TEGRA_GOB_SIZE_BYTES))
        .ok_or(TextureUploadError::ArithmeticOverflow)?;
    dst.clear();
    dst.resize(swizzled_total, 0);

    for y in 0..blocks_y {
        let gob_y = y / TEGRA_GOB_HEIGHT_ROWS;
        let block_y = gob_y / bh;
        let gob_y_in_block = gob_y % bh;
        let src_row_start = y.checked_mul(row_bytes)
            .ok_or(TextureUploadError::ArithmeticOverflow)?;
        let mut x_byte = 0usize;
        while x_byte < row_bytes {
            let gob_x = x_byte / TEGRA_GOB_WIDTH_BYTES;
            let block_x = gob_x / bw;
            let gob_x_in_block = gob_x % bw;
            let gob_base = block_y.checked_mul(blocks_per_row)
                .and_then(|v| v.checked_add(block_x))
                .and_then(|v| v.checked_mul(block_bytes))
                .and_then(|v| v.checked_add((gob_y_in_block * bw + gob_x_in_block) * TEGRA_GOB_SIZE_BYTES))
                .ok_or(TextureUploadError::ArithmeticOverflow)?;
            let dst_off = gob_base.checked_add(tegra_gob_inner_offset(x_byte, y))
                .ok_or(TextureUploadError::ArithmeticOverflow)?;
            let chunk = (16 - (x_byte & 15)).min(row_bytes - x_byte);
            let dst_end = dst_off.checked_add(chunk)
                .ok_or(TextureUploadError::ArithmeticOverflow)?;
            let src_off = src_row_start.checked_add(x_byte)
                .ok_or(TextureUploadError::ArithmeticOverflow)?;
            let src_end = src_off.checked_add(chunk)
                .ok_or(TextureUploadError::ArithmeticOverflow)?;
            if dst_end > dst.len() || src_end > src.len() {
                return Err(TextureUploadError::ArithmeticOverflow);
            }
            dst[dst_off..dst_end].copy_from_slice(&src[src_off..src_end]);
            x_byte += chunk;
        }
    }
    Ok(())
}

/// Returns the exact bounded guest-memory span required by a TIC 2D
/// base level before any image allocation or copy occurs.
pub fn required_tic_2d_level0_source_bytes(
    tic: &MaxwellTicDescriptor,
    caps: &TextureDeviceCapabilities,
) -> Result<usize, TextureUploadError> {
    if !matches!(tic.texture_type, TicTextureType::TwoD | TicTextureType::TwoDNoMipmap) {
        return Err(TextureUploadError::UnsupportedTextureType(tic.texture_type));
    }
    if tic.multisample_count_raw != 0 {
        return Err(TextureUploadError::UnsupportedMultisampleCount(tic.multisample_count_raw));
    }
    if tic.width > caps.max_image_dimension_2d || tic.height > caps.max_image_dimension_2d {
        return Err(TextureUploadError::DimensionLimitExceeded {
            width: tic.width, height: tic.height, max: caps.max_image_dimension_2d,
        });
    }
    let info = map_tic_format_to_vk(tic, caps)?;
    let (row_bytes, blocks_y, linear_total) = info.linear_level_bytes(tic.width, tic.height)?;
    if linear_total > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
        return Err(TextureUploadError::UploadBudgetExceeded);
    }
    let source_bytes = match tic.layout {
        TicMemoryLayout::BlockLinear { gobs_per_block_width, gobs_per_block_height, .. } => {
            info.block_linear_level_bytes(
                tic.width, tic.height, gobs_per_block_width, gobs_per_block_height,
            )?.2
        }
        TicMemoryLayout::Pitch { pitch_bytes } => {
            let pitch = usize::try_from(pitch_bytes).map_err(|_| TextureUploadError::ArithmeticOverflow)?;
            if pitch < row_bytes || (pitch & 31) != 0 {
                return Err(TextureUploadError::InvalidPitchAlignment(pitch_bytes));
            }
            pitch.checked_mul(blocks_y).ok_or(TextureUploadError::ArithmeticOverflow)?
        }
        TicMemoryLayout::OneDBuffer => {
            return Err(TextureUploadError::UnsupportedTextureType(TicTextureType::OneDBuffer));
        }
    };
    if source_bytes == 0 || source_bytes > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
        return Err(TextureUploadError::UploadBudgetExceeded);
    }
    Ok(source_bytes)
}

/// Computes the exact contiguous guest-memory span consumed by the 2D
/// mip-chain uploader. All level offsets, GOB padding and aggregate sizes are
/// checked before the guest read happens.
pub fn required_tic_2d_mipchain_source_bytes(
    tic: &MaxwellTicDescriptor,
    caps: &TextureDeviceCapabilities,
) -> Result<usize, TextureUploadError> {
    if !matches!(tic.texture_type, TicTextureType::TwoD | TicTextureType::TwoDNoMipmap) {
        return Err(TextureUploadError::UnsupportedTextureType(tic.texture_type));
    }
    if tic.multisample_count_raw != 0 {
        return Err(TextureUploadError::UnsupportedMultisampleCount(tic.multisample_count_raw));
    }
    if tic.width == 0 || tic.height == 0
        || tic.width > caps.max_image_dimension_2d
        || tic.height > caps.max_image_dimension_2d
    {
        return Err(TextureUploadError::DimensionLimitExceeded {
            width: tic.width, height: tic.height, max: caps.max_image_dimension_2d,
        });
    }
    let info = map_tic_format_to_vk(tic, caps)?;
    let level_count = if tic.texture_type == TicTextureType::TwoDNoMipmap {
        1usize
    } else {
        usize::from(tic.max_mip_level).checked_add(1)
            .ok_or(TextureUploadError::ArithmeticOverflow)?
    };
    let total = match tic.layout {
        TicMemoryLayout::Pitch { pitch_bytes } => {
            if level_count != 1 {
                return Err(TextureUploadError::InvalidBlockDimensions);
            }
            let (row_bytes, blocks_y, linear_total) = info.linear_level_bytes(tic.width, tic.height)?;
            let pitch = usize::try_from(pitch_bytes).map_err(|_| TextureUploadError::ArithmeticOverflow)?;
            if pitch < row_bytes || (pitch & 31) != 0 {
                return Err(TextureUploadError::InvalidPitchAlignment(pitch_bytes));
            }
            if linear_total > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
                return Err(TextureUploadError::UploadBudgetExceeded);
            }
            pitch.checked_mul(blocks_y).ok_or(TextureUploadError::ArithmeticOverflow)?
        }
        TicMemoryLayout::BlockLinear {
            gobs_per_block_width,
            gobs_per_block_height,
            ..
        } => {
            if gobs_per_block_width == 0 || gobs_per_block_height == 0
                || !gobs_per_block_width.is_power_of_two()
                || !gobs_per_block_height.is_power_of_two()
            {
                return Err(TextureUploadError::InvalidBlockDimensions);
            }
            let mut source_total = 0usize;
            let mut linear_total = 0usize;
            for level in 0..level_count {
                let width = (tic.width >> level).max(1);
                let height = (tic.height >> level).max(1);
                let (_, blocks_y, linear_bytes) = info.linear_level_bytes(width, height)?;
                linear_total = linear_total.checked_add(linear_bytes)
                    .ok_or(TextureUploadError::ArithmeticOverflow)?;
                if linear_total > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
                    return Err(TextureUploadError::UploadBudgetExceeded);
                }
                let gobs_height = mip_gob_height(gobs_per_block_height, blocks_y);
                let source_bytes = info.block_linear_level_bytes(
                    width, height, gobs_per_block_width, gobs_height,
                )?.2;
                source_total = source_total.checked_add(source_bytes)
                    .ok_or(TextureUploadError::ArithmeticOverflow)?;
                if source_total > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
                    return Err(TextureUploadError::UploadBudgetExceeded);
                }
            }
            source_total
        }
        TicMemoryLayout::OneDBuffer => {
            return Err(TextureUploadError::UnsupportedTextureType(TicTextureType::OneDBuffer));
        }
    };
    if total == 0 || total > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
        return Err(TextureUploadError::UploadBudgetExceeded);
    }
    Ok(total)
}

/// Validates a TIC descriptor and converts a single 2D base level (block-linear
/// or pitch) into tightly-packed linear bytes ready for `vkCmdCopyBufferToImage`.
pub fn prepare_tic_2d_level0_upload(
    tic: &MaxwellTicDescriptor,
    guest_bytes: &[u8],
    caps: &TextureDeviceCapabilities,
    linear_out: &mut Vec<u8>,
) -> Result<ImageLevelFormatInfo, TextureUploadError> {
    if !matches!(
        tic.texture_type,
        TicTextureType::TwoD | TicTextureType::TwoDNoMipmap
    ) {
        return Err(TextureUploadError::UnsupportedTextureType(tic.texture_type));
    }
    if tic.multisample_count_raw != 0 {
        return Err(TextureUploadError::UnsupportedMultisampleCount(
            tic.multisample_count_raw,
        ));
    }
    if tic.width > caps.max_image_dimension_2d || tic.height > caps.max_image_dimension_2d {
        return Err(TextureUploadError::DimensionLimitExceeded {
            width: tic.width,
            height: tic.height,
            max: caps.max_image_dimension_2d,
        });
    }
    let info = map_tic_format_to_vk(tic, caps)?;
    let (row_bytes, blocks_y, linear_total) = info.linear_level_bytes(tic.width, tic.height)?;
    if linear_total > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
        return Err(TextureUploadError::UploadBudgetExceeded);
    }

    match tic.layout {
        TicMemoryLayout::BlockLinear {
            gobs_per_block_width,
            gobs_per_block_height,
            ..
        } => {
            deswizzle_block_linear_2d(
                guest_bytes,
                info,
                tic.width,
                tic.height,
                gobs_per_block_width,
                gobs_per_block_height,
                linear_out,
            )?;
        }
        TicMemoryLayout::Pitch { pitch_bytes } => {
            let pitch = pitch_bytes as usize;
            if pitch < row_bytes || (pitch & 31) != 0 {
                return Err(TextureUploadError::InvalidPitchAlignment(pitch_bytes));
            }
            let required = pitch
                .checked_mul(blocks_y)
                .ok_or(TextureUploadError::ArithmeticOverflow)?;
            if guest_bytes.len() < required {
                return Err(TextureUploadError::SourceBufferTooSmall {
                    required,
                    provided: guest_bytes.len(),
                });
            }
            linear_out.clear();
            linear_out.resize(linear_total, 0);
            for y in 0..blocks_y {
                let s = y * pitch;
                let d = y * row_bytes;
                linear_out[d..d + row_bytes].copy_from_slice(&guest_bytes[s..s + row_bytes]);
            }
        }
        TicMemoryLayout::OneDBuffer => {
            return Err(TextureUploadError::UnsupportedTextureType(
                TicTextureType::OneDBuffer,
            ));
        }
    }
    Ok(info)
}

/// Computes the effective Tegra X1 GOB block height for a mipmap level by
/// halving `base_gbh` until `gobs_y > mip_gbh / 2` or `mip_gbh == 1`.
pub const fn mip_gob_height(base_gbh: u8, blocks_y: usize) -> u8 {
    let gobs_y = blocks_y.div_ceil(TEGRA_GOB_HEIGHT_ROWS);
    let mut gbh = base_gbh;
    while gbh > 1 && gobs_y <= (gbh as usize / 2) {
        gbh /= 2;
    }
    gbh
}

/// Deswizzles every mip level (`0..=tic.max_mip_level`) of a 2D texture into
/// `linear_out` and returns exact `vk::BufferImageCopy` regions ready for
/// `vkCmdCopyBufferToImage`.
pub fn prepare_tic_2d_mipchain_upload(
    tic: &MaxwellTicDescriptor,
    guest_bytes: &[u8],
    caps: &TextureDeviceCapabilities,
    linear_out: &mut Vec<u8>,
) -> Result<(ImageLevelFormatInfo, Vec<vk::BufferImageCopy>), TextureUploadError> {
    if !matches!(
        tic.texture_type,
        TicTextureType::TwoD | TicTextureType::TwoDNoMipmap
    ) {
        return Err(TextureUploadError::UnsupportedTextureType(tic.texture_type));
    }
    if tic.multisample_count_raw != 0 {
        return Err(TextureUploadError::UnsupportedMultisampleCount(
            tic.multisample_count_raw,
        ));
    }
    if tic.width > caps.max_image_dimension_2d || tic.height > caps.max_image_dimension_2d {
        return Err(TextureUploadError::DimensionLimitExceeded {
            width: tic.width,
            height: tic.height,
            max: caps.max_image_dimension_2d,
        });
    }
    let info = map_tic_format_to_vk(tic, caps)?;
    let level_count = if tic.texture_type == TicTextureType::TwoDNoMipmap {
        1usize
    } else {
        usize::from(tic.max_mip_level) + 1
    };

    match tic.layout {
        TicMemoryLayout::Pitch { .. } => {
            if level_count != 1 {
                return Err(TextureUploadError::InvalidBlockDimensions);
            }
            prepare_tic_2d_level0_upload(tic, guest_bytes, caps, linear_out)?;
            let region = vk::BufferImageCopy::default()
                .buffer_offset(0)
                .buffer_row_length(0)
                .buffer_image_height(0)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: if info.is_depth {
                        vk::ImageAspectFlags::DEPTH
                    } else {
                        vk::ImageAspectFlags::COLOR
                    },
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: tic.width,
                    height: tic.height,
                    depth: 1,
                });
            Ok((info, vec![region]))
        }
        TicMemoryLayout::BlockLinear {
            gobs_per_block_width,
            gobs_per_block_height,
            ..
        } => {
            let mut src_off = 0usize;
            let mut dst_off = 0usize;
            let mut regions = Vec::with_capacity(level_count);
            let mut level_buf = Vec::new();
            linear_out.clear();
            let aspect_mask = if info.is_depth {
                vk::ImageAspectFlags::DEPTH
            } else {
                vk::ImageAspectFlags::COLOR
            };
            for lvl in 0..level_count {
                let mip_w = (tic.width >> lvl).max(1);
                let mip_h = (tic.height >> lvl).max(1);
                let (_, blocks_y, linear_size) = info.linear_level_bytes(mip_w, mip_h)?;
                let gbh = mip_gob_height(gobs_per_block_height, blocks_y);
                let (_, _, swiz_size) =
                    info.block_linear_level_bytes(mip_w, mip_h, gobs_per_block_width, gbh)?;
                let next_dst = dst_off
                    .checked_add(linear_size)
                    .ok_or(TextureUploadError::ArithmeticOverflow)?;
                if next_dst > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
                    return Err(TextureUploadError::UploadBudgetExceeded);
                }
                let next_src = src_off
                    .checked_add(swiz_size)
                    .ok_or(TextureUploadError::ArithmeticOverflow)?;
                if guest_bytes.len() < next_src {
                    return Err(TextureUploadError::SourceBufferTooSmall {
                        required: next_src,
                        provided: guest_bytes.len(),
                    });
                }
                deswizzle_block_linear_2d(
                    &guest_bytes[src_off..next_src],
                    info,
                    mip_w,
                    mip_h,
                    gobs_per_block_width,
                    gbh,
                    &mut level_buf,
                )?;
                linear_out.extend_from_slice(&level_buf);
                regions.push(
                    vk::BufferImageCopy::default()
                        .buffer_offset(dst_off as u64)
                        .buffer_row_length(0)
                        .buffer_image_height(0)
                        .image_subresource(vk::ImageSubresourceLayers {
                            aspect_mask,
                            mip_level: lvl as u32,
                            base_array_layer: 0,
                            layer_count: 1,
                        })
                        .image_extent(vk::Extent3D {
                            width: mip_w,
                            height: mip_h,
                            depth: 1,
                        }),
                );
                src_off = next_src;
                dst_off = next_dst;
            }
            Ok((info, regions))
        }
        TicMemoryLayout::OneDBuffer => Err(TextureUploadError::UnsupportedTextureType(
            TicTextureType::OneDBuffer,
        )),
    }
}

fn find_memory_type_index(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    required: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..props.memory_type_count as usize)
        .find(|&idx| {
            (type_bits & (1u32 << idx)) != 0
                && props.memory_types[idx].property_flags.contains(required)
        })
        .map(|idx| idx as u32)
}

/// Device-owned depth/stencil attachment image destroyed cleanly before `VkDevice`.
pub struct OwnedDepthStencilTarget {
    device: Arc<Device>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    image_view: vk::ImageView,
    format: vk::Format,
    extent: vk::Extent2D,
}

impl OwnedDepthStencilTarget {
    pub fn create(
        device: Arc<Device>,
        memory_properties: &vk::PhysicalDeviceMemoryProperties,
        extent: vk::Extent2D,
        format: vk::Format,
    ) -> Result<Self, TextureUploadError> {
        if extent.width == 0 || extent.height == 0 {
            return Err(TextureUploadError::InvalidBlockDimensions);
        }
        let aspect = if matches!(
            format,
            vk::Format::D24_UNORM_S8_UINT | vk::Format::D32_SFLOAT_S8_UINT
        ) {
            vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL
        } else {
            vk::ImageAspectFlags::DEPTH
        };
        let img_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = unsafe { device.create_image(&img_info, None)? };
        let reqs = unsafe { device.get_image_memory_requirements(image) };
        let Some(mem_type) = find_memory_type_index(
            memory_properties,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        ) else {
            unsafe { device.destroy_image(image, None); }
            return Err(TextureUploadError::NoCompatibleMemoryType);
        };
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(mem_type);
        let memory = match unsafe { device.allocate_memory(&alloc_info, None) } {
            Ok(m) => m,
            Err(e) => {
                unsafe { device.destroy_image(image, None); }
                return Err(e.into());
            }
        };
        if let Err(e) = unsafe { device.bind_image_memory(image, memory, 0) } {
            unsafe {
                device.free_memory(memory, None);
                device.destroy_image(image, None);
            }
            return Err(e.into());
        }
        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        let image_view = match unsafe { device.create_image_view(&view_info, None) } {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    device.free_memory(memory, None);
                    device.destroy_image(image, None);
                }
                return Err(e.into());
            }
        };
        Ok(Self {
            device,
            image,
            memory,
            image_view,
            format,
            extent,
        })
    }

    pub fn image_view(&self) -> vk::ImageView {
        self.image_view
    }

    pub fn format(&self) -> vk::Format {
        self.format
    }

    pub fn extent(&self) -> vk::Extent2D {
        self.extent
    }
}

impl Drop for OwnedDepthStencilTarget {
    fn drop(&mut self) {
        unsafe {
            if self.image_view != vk::ImageView::null() {
                self.device.destroy_image_view(self.image_view, None);
            }
            if self.image != vk::Image::null() {
                self.device.destroy_image(self.image, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                self.device.free_memory(self.memory, None);
            }
        }
    }
}

struct OwnedGuestImage {
    device: Arc<Device>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    image_view: vk::ImageView,
    format: vk::Format,
    mip_levels: u32,
    allocation_size: u64,
    /// Application-pool charge follows the VkImage until its final draw lease drops.
    _pool_lease: Mutex<Option<MemoryPoolLease>>,
    /// System-pool charge follows the retained cache key and host metadata.
    _metadata_pool_lease: Mutex<Option<MemoryPoolLease>>,
    metadata_pool_bytes: u64,
}

impl Drop for OwnedGuestImage {
    fn drop(&mut self) {
        unsafe {
            if self.image_view != vk::ImageView::null() {
                self.device.destroy_image_view(self.image_view, None);
            }
            if self.image != vk::Image::null() {
                self.device.destroy_image(self.image, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                self.device.free_memory(self.memory, None);
            }
        }
    }
}

/// Strong lease for a guest texture image referenced by a draw's descriptor
/// set. The cache may evict an image only after all current-batch leases drop.
#[derive(Clone)]
pub struct GuestTextureImageLease {
    image: Arc<OwnedGuestImage>,
}

impl GuestTextureImageLease {
    pub fn image_view(&self) -> vk::ImageView { self.image.image_view }
    pub fn format(&self) -> vk::Format { self.image.format }
    pub fn mip_levels(&self) -> u32 { self.image.mip_levels }
}

struct OwnedGuestSampler {
    device: Arc<Device>,
    sampler: vk::Sampler,
    pool_bytes: u64,
    pool_lease: Mutex<Option<MemoryPoolLease>>,
}

impl OwnedGuestSampler {
    fn ensure_pool_accounted(&self) -> Result<(), TextureUploadError> {
        resize_active_memory_pool_lease(
            &mut self.pool_lease.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            MemoryPoolKind::System,
            self.pool_bytes,
        ).map_err(TextureUploadError::MemoryPool)
    }
}

impl Drop for OwnedGuestSampler {
    fn drop(&mut self) {
        unsafe {
            if self.sampler != vk::Sampler::null() {
                self.device.destroy_sampler(self.sampler, None);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct GuestTextureImageCacheKey {
    session_identity: (u64, u64),
    source_identity: GuestGpuBufferIdentity,
    tic_words: [u32; 8],
    content_revision: u64,
}

/// Bounded device-owned cache of live guest `VkImage`/`VkImageView` and
/// `VkSampler` handles for sampled textures (`set = 1`). Must be dropped
/// before its originating `VkDevice`.
pub struct VulkanTextureCache {
    device: Arc<Device>,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    graphics_queue: vk::Queue,
    command_pool: vk::CommandPool,
    caps: TextureDeviceCapabilities,
    images: BTreeMap<GuestTextureImageCacheKey, Arc<OwnedGuestImage>>,
    image_lru: VecDeque<GuestTextureImageCacheKey>,
    total_image_allocation_bytes: u64,
    samplers: BTreeMap<[u32; 8], OwnedGuestSampler>,
}

impl VulkanTextureCache {
    pub fn create(
        device: Arc<Device>,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        graphics_queue: vk::Queue,
        graphics_queue_family: u32,
        caps: TextureDeviceCapabilities,
    ) -> Result<Self, TextureUploadError> {
        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(graphics_queue_family)
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        let command_pool = unsafe { device.create_command_pool(&pool_info, None)? };
        Ok(Self {
            device,
            memory_properties,
            graphics_queue,
            command_pool,
            caps,
            images: BTreeMap::new(),
            image_lru: VecDeque::new(),
            total_image_allocation_bytes: 0,
            samplers: BTreeMap::new(),
        })
    }

    pub fn cached_image_count(&self) -> usize {
        self.images.len()
    }

    pub fn cached_sampler_count(&self) -> usize {
        self.samplers.len()
    }

    pub fn cached_image_allocation_bytes(&self) -> u64 {
        self.total_image_allocation_bytes
    }

    /// Clear only after the frame fence has completed; descriptor sets from
    /// that frame must no longer be in use by the GPU.
    pub fn clear(&mut self) {
        self.images.clear();
        self.image_lru.clear();
        self.total_image_allocation_bytes = 0;
        self.samplers.clear();
    }

    pub fn get_or_create_sampler(
        &mut self,
        tsc_words: [u32; 8],
    ) -> Result<vk::Sampler, TextureUploadError> {
        if let Some(existing) = self.samplers.get(&tsc_words) {
            existing.ensure_pool_accounted()?;
            return Ok(existing.sampler);
        }
        if self.samplers.len() >= MAX_CACHED_GUEST_SAMPLERS {
            return Err(TextureUploadError::SamplerCacheFull);
        }
        let tsc = MaxwellTscDescriptor::parse_words(&tsc_words)
            .map_err(|_| TextureUploadError::InvalidBlockDimensions)?;
        let sci = build_vk_sampler_create_info(&tsc, &self.caps)?;
        let pool_bytes = (core::mem::size_of::<OwnedGuestSampler>()
            + core::mem::size_of_val(&tsc_words) + 128) as u64;
        let pool_lease = reserve_active_memory_pool(MemoryPoolKind::System, pool_bytes)
            .map_err(TextureUploadError::MemoryPool)?;
        let sampler = unsafe { self.device.create_sampler(&sci, None)? };
        self.samplers.insert(
            tsc_words,
            OwnedGuestSampler {
                device: Arc::clone(&self.device),
                sampler,
                pool_bytes,
                pool_lease: Mutex::new(pool_lease),
            },
        );
        Ok(sampler)
    }

    /// Uploads a 2D guest texture (including all mip levels) into a cached
    /// `OPTIMAL` `VkImage` keyed by authenticated title, exact guest allocation,
    /// raw TIC words and source content revision.
    pub fn get_or_upload_image_2d(
        &mut self,
        session_identity: (u64, u64),
        source_identity: GuestGpuBufferIdentity,
        tic_words: [u32; 8],
        content_revision: u64,
        guest_bytes: &[u8],
    ) -> Result<(GuestTextureImageLease, vk::Format, u32), TextureUploadError> {
        let source_len = u64::try_from(guest_bytes.len())
            .map_err(|_| TextureUploadError::InvalidTextureCacheIdentity)?;
        if session_identity.0 == 0 || session_identity.1 == 0
            || source_identity.memory_handle == 0
            || source_identity.allocation_generation == 0
            || source_len == 0
            || source_identity.allocation_offset.checked_add(source_len).is_none()
        {
            return Err(TextureUploadError::InvalidTextureCacheIdentity);
        }
        let key = GuestTextureImageCacheKey {
            session_identity,
            source_identity,
            tic_words,
            content_revision,
        };
        if let Some(existing) = self.images.get(&key) {
            resize_active_memory_pool_lease(
                &mut existing._metadata_pool_lease.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
                MemoryPoolKind::System,
                existing.metadata_pool_bytes,
            ).map_err(TextureUploadError::MemoryPool)?;
            resize_active_memory_pool_lease(
                &mut existing._pool_lease.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
                MemoryPoolKind::Application,
                existing.allocation_size,
            ).map_err(TextureUploadError::MemoryPool)?;
            let lease = GuestTextureImageLease { image: Arc::clone(existing) };
            let result = (lease, existing.format, existing.mip_levels);
            self.image_lru.retain(|cached| *cached != key);
            self.image_lru.push_back(key);
            return Ok(result);
        }
        let tic = MaxwellTicDescriptor::parse_words(&tic_words)
            .map_err(|_| TextureUploadError::InvalidBlockDimensions)?;
        let metadata_pool_bytes = (core::mem::size_of::<GuestTextureImageCacheKey>()
            + core::mem::size_of::<OwnedGuestImage>() + 128) as u64;
        let metadata_pool_lease = reserve_active_memory_pool(
            MemoryPoolKind::System,
            metadata_pool_bytes,
        ).map_err(TextureUploadError::MemoryPool)?;
        // Guest texture staging is a transient Application-pool allocation.
        // Its lease is local to this upload and is returned on every exit path.
        let mut scratch_pool_lease = reserve_active_memory_pool(
            MemoryPoolKind::Application,
            source_len,
        ).map_err(TextureUploadError::MemoryPool)?;
        let scratch_capacity = usize::try_from(source_len)
            .map_err(|_| TextureUploadError::UploadBudgetExceeded)?;
        let mut scratch_linear = Vec::new();
        scratch_linear.try_reserve_exact(scratch_capacity)
            .map_err(|_| TextureUploadError::UploadBudgetExceeded)?;
        let (info, regions) = prepare_tic_2d_mipchain_upload(
            &tic,
            guest_bytes,
            &self.caps,
            &mut scratch_linear,
        )?;
        resize_active_memory_pool_lease(
            &mut scratch_pool_lease,
            MemoryPoolKind::Application,
            u64::try_from(scratch_linear.capacity())
                .map_err(|_| TextureUploadError::UploadBudgetExceeded)?,
        ).map_err(TextureUploadError::MemoryPool)?;
        let mip_levels = regions.len() as u32;
        let aspect_mask = if info.is_depth {
            vk::ImageAspectFlags::DEPTH
        } else {
            vk::ImageAspectFlags::COLOR
        };

        // Allocate temporary HOST_VISIBLE staging buffer.
        let staging_size = scratch_linear.len() as u64;
        let buf_info = vk::BufferCreateInfo::default()
            .size(staging_size)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let staging_buf = unsafe { self.device.create_buffer(&buf_info, None)? };
        let buf_reqs = unsafe { self.device.get_buffer_memory_requirements(staging_buf) };
        let Some(buf_mem_type) = find_memory_type_index(
            &self.memory_properties,
            buf_reqs.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        ) else {
            unsafe { self.device.destroy_buffer(staging_buf, None); }
            return Err(TextureUploadError::NoCompatibleMemoryType);
        };
        let _staging_pool_lease = match reserve_active_memory_pool(
            MemoryPoolKind::Application,
            buf_reqs.size,
        ) {
            Ok(lease) => lease,
            Err(error) => {
                unsafe { self.device.destroy_buffer(staging_buf, None); }
                return Err(TextureUploadError::MemoryPool(error));
            }
        };
        let buf_alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(buf_reqs.size)
            .memory_type_index(buf_mem_type);
        let staging_mem = match unsafe { self.device.allocate_memory(&buf_alloc, None) } {
            Ok(m) => m,
            Err(e) => {
                unsafe { self.device.destroy_buffer(staging_buf, None); }
                return Err(e.into());
            }
        };
        let mut image_pool_lease: Option<MemoryPoolLease> = None;
        let upload_res: Result<(vk::Image, vk::DeviceMemory, vk::ImageView, u64), TextureUploadError> = (|| {
            unsafe {
                self.device.bind_buffer_memory(staging_buf, staging_mem, 0)?;
                let mapped = self
                    .device
                    .map_memory(staging_mem, 0, staging_size, vk::MemoryMapFlags::empty())?;
                core::ptr::copy_nonoverlapping(
                    scratch_linear.as_ptr(),
                    mapped.cast::<u8>(),
                    scratch_linear.len(),
                );
                self.device.unmap_memory(staging_mem);
            }
            let img_info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(info.vk_format)
                .extent(vk::Extent3D {
                    width: tic.width,
                    height: tic.height,
                    depth: 1,
                })
                .mip_levels(mip_levels)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let image = unsafe { self.device.create_image(&img_info, None)? };
            let img_reqs = unsafe { self.device.get_image_memory_requirements(image) };
            let Some(img_mem_type) = find_memory_type_index(
                &self.memory_properties,
                img_reqs.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            ) else {
                unsafe { self.device.destroy_image(image, None); }
                return Err(TextureUploadError::NoCompatibleMemoryType);
            };
            let img_alloc = vk::MemoryAllocateInfo::default()
                .allocation_size(img_reqs.size)
                .memory_type_index(img_mem_type);
            image_pool_lease = reserve_active_memory_pool(
                MemoryPoolKind::Application,
                img_reqs.size,
            ).map_err(TextureUploadError::MemoryPool)?;
            let image_mem = match unsafe { self.device.allocate_memory(&img_alloc, None) } {
                Ok(m) => m,
                Err(e) => {
                    unsafe { self.device.destroy_image(image, None); }
                    return Err(e.into());
                }
            };
            if let Err(e) = unsafe { self.device.bind_image_memory(image, image_mem, 0) } {
                unsafe {
                    self.device.free_memory(image_mem, None);
                    self.device.destroy_image(image, None);
                }
                return Err(e.into());
            }
            let alloc_cb = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.command_pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            let cmd = match unsafe { self.device.allocate_command_buffers(&alloc_cb) } {
                Ok(mut cbs) => cbs.remove(0),
                Err(e) => {
                    unsafe {
                        self.device.free_memory(image_mem, None);
                        self.device.destroy_image(image, None);
                    }
                    return Err(e.into());
                }
            };
            let range = vk::ImageSubresourceRange {
                aspect_mask,
                base_mip_level: 0,
                level_count: mip_levels,
                base_array_layer: 0,
                layer_count: 1,
            };
            let to_dst = [vk::ImageMemoryBarrier::default()
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(range)
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)];
            let to_read = [vk::ImageMemoryBarrier::default()
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(range)
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)];
            let fence = unsafe { self.device.create_fence(&vk::FenceCreateInfo::default(), None) }
                .map_err(|e| {
                    unsafe {
                        self.device.free_command_buffers(self.command_pool, &[cmd]);
                        self.device.free_memory(image_mem, None);
                        self.device.destroy_image(image, None);
                    }
                    TextureUploadError::Vulkan(e)
                })?;
            let submit_res = unsafe {
                let begin = vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
                self.device.begin_command_buffer(cmd, &begin)?;
                self.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &to_dst,
                );
                self.device.cmd_copy_buffer_to_image(
                    cmd,
                    staging_buf,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &regions,
                );
                self.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &to_read,
                );
                self.device.end_command_buffer(cmd)?;
                let submit = [vk::SubmitInfo::default().command_buffers(core::slice::from_ref(&cmd))];
                self.device.queue_submit(self.graphics_queue, &submit, fence)?;
                self.device.wait_for_fences(&[fence], true, u64::MAX)
            };
            unsafe {
                self.device.destroy_fence(fence, None);
                self.device.free_command_buffers(self.command_pool, &[cmd]);
            }
            if let Err(e) = submit_res {
                unsafe {
                    self.device.free_memory(image_mem, None);
                    self.device.destroy_image(image, None);
                }
                return Err(e.into());
            }
            let view_info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(info.vk_format)
                .components(vk::ComponentMapping {
                    r: map_tic_swizzle_to_vk(tic.swizzles[0]),
                    g: map_tic_swizzle_to_vk(tic.swizzles[1]),
                    b: map_tic_swizzle_to_vk(tic.swizzles[2]),
                    a: map_tic_swizzle_to_vk(tic.swizzles[3]),
                })
                .subresource_range(range);
            let image_view = match unsafe { self.device.create_image_view(&view_info, None) } {
                Ok(v) => v,
                Err(e) => {
                    unsafe {
                        self.device.free_memory(image_mem, None);
                        self.device.destroy_image(image, None);
                    }
                    return Err(e.into());
                }
            };
            Ok((image, image_mem, image_view, img_reqs.size))
        })();

        unsafe {
            self.device.destroy_buffer(staging_buf, None);
            self.device.free_memory(staging_mem, None);
        }

        let (image, memory, image_view, allocation_size) = upload_res?;
        let owned = Arc::new(OwnedGuestImage {
            device: Arc::clone(&self.device),
            image,
            memory,
            image_view,
            format: info.vk_format,
            mip_levels,
            allocation_size,
            _pool_lease: Mutex::new(image_pool_lease),
            _metadata_pool_lease: Mutex::new(metadata_pool_lease),
            metadata_pool_bytes,
        });
        if allocation_size > MAX_CACHED_GUEST_TEXTURE_ALLOCATION_BYTES {
            drop(owned);
            return Err(TextureUploadError::TextureCacheFull);
        }

        // The Android frame coordinator retires the previous fence before
        // calling this upload path. Thus any image referenced by old
        // descriptor sets is no longer in use when LRU eviction destroys it.
        while self.images.len() >= MAX_CACHED_GUEST_TEXTURES
            || self.total_image_allocation_bytes
                .checked_add(allocation_size)
                .is_none_or(|total| total > MAX_CACHED_GUEST_TEXTURE_ALLOCATION_BYTES)
        {
            let attempts_remaining = self.image_lru.len();
            if attempts_remaining == 0 {
                drop(owned);
                return Err(TextureUploadError::TextureCacheFull);
            }
            let Some(oldest) = self.image_lru.pop_front() else {
                drop(owned);
                return Err(TextureUploadError::TextureCacheFull);
            };
            let pinned = self.images.get(&oldest)
                .is_some_and(|entry| Arc::strong_count(entry) > 1);
            if pinned {
                self.image_lru.push_back(oldest);
                // If all entries are pinned by earlier draws in this very
                // submission, fail closed rather than invalidating a live descriptor.
                let all_pinned = self.image_lru.iter().all(|candidate| {
                    self.images.get(candidate)
                        .is_some_and(|entry| Arc::strong_count(entry) > 1)
                });
                if all_pinned {
                    drop(owned);
                    return Err(TextureUploadError::TextureCacheFull);
                }
                continue;
            }
            if let Some(evicted) = self.images.remove(&oldest) {
                self.total_image_allocation_bytes = self.total_image_allocation_bytes
                    .saturating_sub(evicted.allocation_size);
            }
        }
        self.total_image_allocation_bytes = self.total_image_allocation_bytes
            .checked_add(allocation_size)
            .ok_or(TextureUploadError::TextureCacheFull)?;
        self.images.insert(key, Arc::clone(&owned));
        self.image_lru.push_back(key);
        Ok((GuestTextureImageLease { image: owned }, info.vk_format, mip_levels))
    }
}

impl Drop for VulkanTextureCache {
    fn drop(&mut self) {
        self.images.clear();
        self.samplers.clear();
        unsafe {
            if self.command_pool != vk::CommandPool::null() {
                self.device.destroy_command_pool(self.command_pool, None);
            }
        }
    }
}

pub fn abi_self_check() -> bool {
    let caps = TextureDeviceCapabilities::vulkan_1_1_adreno_baseline();
    let tic_w = crate::maxwell_texture_desc::encode::tic_block_linear_2d(
        TicComponentFormat::Astc2d6x6,
        TicDataType::Unorm,
        0x1000_0000,
        64,
        64,
        0,
        0,
        true,
    );
    let tsc_w = crate::maxwell_texture_desc::encode::tsc_linear_repeat([0.0, 0.0, 0.0, 1.0]);
    let Ok(tic) = MaxwellTicDescriptor::parse_words(&tic_w) else {
        return false;
    };
    let Ok(tsc) = MaxwellTscDescriptor::parse_words(&tsc_w) else {
        return false;
    };
    let Ok(info) = map_tic_format_to_vk(&tic, &caps) else {
        return false;
    };
    info.vk_format == vk::Format::ASTC_6X6_SRGB_BLOCK
        && info.block_width == 6
        && info.block_height == 6
        && info.bytes_per_block == 16
        && build_vk_sampler_create_info(&tsc, &caps).is_ok()
        && tegra_gob_inner_offset(0, 0) == 0
        && tegra_gob_inner_offset(63, 7) == 511
}

#[cfg(test)]
mod cache_identity_tests {
    use super::*;

    #[test]
    fn guest_texture_cache_key_isolated_by_title_session_and_allocation_generation() {
        let source = GuestGpuBufferIdentity {
            memory_handle: 7,
            allocation_generation: 3,
            allocation_offset: 0x1000,
        };
        let base = GuestTextureImageCacheKey {
            session_identity: (11, 2),
            source_identity: source,
            tic_words: [0x55; 8],
            content_revision: 19,
        };
        let other_process = GuestTextureImageCacheKey {
            session_identity: (11, 3),
            ..base
        };
        let other_manager = GuestTextureImageCacheKey {
            session_identity: (12, 2),
            ..base
        };
        let other_allocation = GuestTextureImageCacheKey {
            source_identity: GuestGpuBufferIdentity {
                allocation_generation: 4,
                ..source
            },
            ..base
        };
        let other_offset = GuestTextureImageCacheKey {
            source_identity: GuestGpuBufferIdentity {
                allocation_offset: 0x2000,
                ..source
            },
            ..base
        };
        assert_ne!(base, other_process);
        assert_ne!(base, other_manager);
        assert_ne!(base, other_allocation);
        assert_ne!(base, other_offset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_texture_desc::encode::{tic_block_linear_2d, tic_pitch_2d, tsc_linear_repeat};

    #[test]
    fn tegra_gob_mapping_is_bijective_over_all_512_bytes() {
        let mut seen = [false; TEGRA_GOB_SIZE_BYTES];
        for y in 0..TEGRA_GOB_HEIGHT_ROWS {
            for x in 0..TEGRA_GOB_WIDTH_BYTES {
                let off = tegra_gob_inner_offset(x, y);
                assert!(off < TEGRA_GOB_SIZE_BYTES);
                assert!(!seen[off], "duplicate offset {off} at ({x}, {y})");
                seen[off] = true;
            }
        }
        assert!(seen.iter().all(|&s| s));
    }

    #[test]
    fn maps_all_14_astc_2d_formats_and_gates_features() {
        let caps = TextureDeviceCapabilities::vulkan_1_1_adreno_baseline();
        let no_astc = TextureDeviceCapabilities {
            texture_compression_astc_ldr: false,
            texture_compression_bc: false,
            texture_compression_etc2: false,
            sampler_anisotropy: false,
            max_sampler_anisotropy: 1,
            max_image_dimension_2d: 4096,
        };
        let formats = [
            (TicComponentFormat::Astc2d4x4, vk::Format::ASTC_4X4_UNORM_BLOCK, vk::Format::ASTC_4X4_SRGB_BLOCK),
            (TicComponentFormat::Astc2d5x4, vk::Format::ASTC_5X4_UNORM_BLOCK, vk::Format::ASTC_5X4_SRGB_BLOCK),
            (TicComponentFormat::Astc2d5x5, vk::Format::ASTC_5X5_UNORM_BLOCK, vk::Format::ASTC_5X5_SRGB_BLOCK),
            (TicComponentFormat::Astc2d6x5, vk::Format::ASTC_6X5_UNORM_BLOCK, vk::Format::ASTC_6X5_SRGB_BLOCK),
            (TicComponentFormat::Astc2d6x6, vk::Format::ASTC_6X6_UNORM_BLOCK, vk::Format::ASTC_6X6_SRGB_BLOCK),
            (TicComponentFormat::Astc2d8x5, vk::Format::ASTC_8X5_UNORM_BLOCK, vk::Format::ASTC_8X5_SRGB_BLOCK),
            (TicComponentFormat::Astc2d8x6, vk::Format::ASTC_8X6_UNORM_BLOCK, vk::Format::ASTC_8X6_SRGB_BLOCK),
            (TicComponentFormat::Astc2d8x8, vk::Format::ASTC_8X8_UNORM_BLOCK, vk::Format::ASTC_8X8_SRGB_BLOCK),
            (TicComponentFormat::Astc2d10x5, vk::Format::ASTC_10X5_UNORM_BLOCK, vk::Format::ASTC_10X5_SRGB_BLOCK),
            (TicComponentFormat::Astc2d10x6, vk::Format::ASTC_10X6_UNORM_BLOCK, vk::Format::ASTC_10X6_SRGB_BLOCK),
            (TicComponentFormat::Astc2d10x8, vk::Format::ASTC_10X8_UNORM_BLOCK, vk::Format::ASTC_10X8_SRGB_BLOCK),
            (TicComponentFormat::Astc2d10x10, vk::Format::ASTC_10X10_UNORM_BLOCK, vk::Format::ASTC_10X10_SRGB_BLOCK),
            (TicComponentFormat::Astc2d12x10, vk::Format::ASTC_12X10_UNORM_BLOCK, vk::Format::ASTC_12X10_SRGB_BLOCK),
            (TicComponentFormat::Astc2d12x12, vk::Format::ASTC_12X12_UNORM_BLOCK, vk::Format::ASTC_12X12_SRGB_BLOCK),
        ];
        for (fmt, unorm_vk, srgb_vk) in formats {
            let t_unorm = MaxwellTicDescriptor::parse_words(&tic_block_linear_2d(
                fmt, TicDataType::Unorm, 0x2000, 32, 32, 0, 0, false,
            ))
            .unwrap();
            let t_srgb = MaxwellTicDescriptor::parse_words(&tic_block_linear_2d(
                fmt, TicDataType::Unorm, 0x2000, 32, 32, 0, 0, true,
            ))
            .unwrap();
            assert_eq!(map_tic_format_to_vk(&t_unorm, &caps).unwrap().vk_format, unorm_vk);
            assert_eq!(map_tic_format_to_vk(&t_srgb, &caps).unwrap().vk_format, srgb_vk);
            assert_eq!(
                map_tic_format_to_vk(&t_unorm, &no_astc),
                Err(TextureUploadError::MissingDeviceFeature("textureCompressionASTC_LDR"))
            );
        }

        // BC1 fails closed on Adreno baseline without BC feature.
        let bc1 = MaxwellTicDescriptor::parse_words(&tic_block_linear_2d(
            TicComponentFormat::Dxt1, TicDataType::Unorm, 0x2000, 16, 16, 0, 0, false,
        ))
        .unwrap();
        assert_eq!(
            map_tic_format_to_vk(&bc1, &caps),
            Err(TextureUploadError::MissingDeviceFeature("textureCompressionBC"))
        );
    }

    #[test]
    fn deswizzles_block_linear_rgba8_and_astc_6x6_exact_roundtrip() {
        let caps = TextureDeviceCapabilities::vulkan_1_1_adreno_baseline();
        // 24x12 RGBA8 in 2-GOB-high block-linear layout.
        let tic = MaxwellTicDescriptor::parse_words(&tic_block_linear_2d(
            TicComponentFormat::A8B8G8R8, TicDataType::Unorm, 0x4000, 24, 12, 1, 0, false,
        ))
        .unwrap();
        let info = map_tic_format_to_vk(&tic, &caps).unwrap();
        let (row_bytes, blocks_y, linear_total) = info.linear_level_bytes(24, 12).unwrap();
        let (gobs_x, _gobs_y, swizzled_total) = info.block_linear_level_bytes(24, 12, 1, 2).unwrap();
        let blocks_per_row = gobs_x;
        let block_bytes = 2 * TEGRA_GOB_SIZE_BYTES;

        let mut expected = vec![0u8; linear_total];
        let mut swizzled = vec![0u8; swizzled_total];
        for y in 0..blocks_y {
            for x in 0..row_bytes {
                let val = ((y * 37 + x * 13) & 0xff) as u8;
                expected[y * row_bytes + x] = val;
                let gob_x = x / TEGRA_GOB_WIDTH_BYTES;
                let gob_y = y / TEGRA_GOB_HEIGHT_ROWS;
                let off = (gob_y / 2) * blocks_per_row * block_bytes
                    + gob_x * block_bytes
                    + (gob_y % 2) * TEGRA_GOB_SIZE_BYTES
                    + tegra_gob_inner_offset(x, y);
                swizzled[off] = val;
            }
        }
        let mut out = Vec::new();
        prepare_tic_2d_level0_upload(&tic, &swizzled, &caps, &mut out).unwrap();
        assert_eq!(out, expected);

        // ASTC 6x6 24x24 -> 4x4 blocks (64 bytes wide x 4 block-rows tall = 1 GOB).
        let astc_tic = MaxwellTicDescriptor::parse_words(&tic_block_linear_2d(
            TicComponentFormat::Astc2d6x6, TicDataType::Unorm, 0x8000, 24, 24, 0, 0, true,
        ))
        .unwrap();
        let astc_info = map_tic_format_to_vk(&astc_tic, &caps).unwrap();
        let (arow, abh, atotal) = astc_info.linear_level_bytes(24, 24).unwrap();
        assert_eq!((arow, abh, atotal), (64, 4, 256));
        let mut astc_exp = vec![0u8; atotal];
        let mut astc_swiz = vec![0u8; TEGRA_GOB_SIZE_BYTES];
        for y in 0..abh {
            for x in 0..arow {
                let v = ((y * 53 + x) & 0xff) as u8;
                astc_exp[y * arow + x] = v;
                astc_swiz[tegra_gob_inner_offset(x, y)] = v;
            }
        }
        let mut astc_out = Vec::new();
        prepare_tic_2d_level0_upload(&astc_tic, &astc_swiz, &caps, &mut astc_out).unwrap();
        assert_eq!(astc_out, astc_exp);
    }

    #[test]
    fn converts_pitch_rgba8_and_tsc_sampler_create_info() {
        let caps = TextureDeviceCapabilities::vulkan_1_1_adreno_baseline();
        let tic = MaxwellTicDescriptor::parse_words(&tic_pitch_2d(
            TicComponentFormat::A8B8G8R8, TicDataType::Unorm, 0x2000, 64, 4, 2,
        ))
        .unwrap();
        let mut pitch_src = vec![0xAAu8; 64 * 2];
        pitch_src[..16].copy_from_slice(&(0u8..16).collect::<Vec<_>>());
        pitch_src[64..80].copy_from_slice(&(16u8..32).collect::<Vec<_>>());
        let mut out = Vec::new();
        prepare_tic_2d_level0_upload(&tic, &pitch_src, &caps, &mut out).unwrap();
        assert_eq!(out, (0u8..32).collect::<Vec<_>>());

        let tsc = MaxwellTscDescriptor::parse_words(&tsc_linear_repeat([0.0, 0.0, 0.0, 0.0])).unwrap();
        let sci = build_vk_sampler_create_info(&tsc, &caps).unwrap();
        assert_eq!(sci.mag_filter, vk::Filter::LINEAR);
        assert_eq!(sci.min_filter, vk::Filter::LINEAR);
        assert_eq!(sci.mipmap_mode, vk::SamplerMipmapMode::LINEAR);
        assert_eq!(sci.address_mode_u, vk::SamplerAddressMode::REPEAT);
        assert_eq!(sci.border_color, vk::BorderColor::FLOAT_TRANSPARENT_BLACK);
    }

    #[test]
    fn block_linear_swizzle_is_exact_inverse_of_deswizzle_for_tail_and_gob_padding() {
        let info = ImageLevelFormatInfo {
            vk_format: vk::Format::R8G8B8A8_UNORM,
            block_width: 1,
            block_height: 1,
            bytes_per_block: 4,
            is_compressed: false,
            is_depth: false,
        };
        for (width, height, bw, bh) in [(17, 9, 1, 2), (128, 64, 2, 4), (3, 2, 1, 1)] {
            let (_, _, linear_len) = info.linear_level_bytes(width, height).unwrap();
            let linear: Vec<u8> = (0..linear_len).map(|i| (i as u8).wrapping_mul(37)).collect();
            let mut swizzled = Vec::new();
            swizzle_block_linear_2d(&linear, info, width, height, bw, bh, &mut swizzled).unwrap();
            let mut round_trip = Vec::new();
            deswizzle_block_linear_2d(&swizzled, info, width, height, bw, bh, &mut round_trip).unwrap();
            assert_eq!(round_trip, linear, "extent {width}x{height} gob {bw}x{bh}");
        }
    }

    #[test]
    fn deswizzles_multi_mip_block_linear_and_rejects_one_d_buffer() {
        let caps = TextureDeviceCapabilities::vulkan_1_1_adreno_baseline();
        // Verify Tegra X1 block-height shrinking: base 16 GOBs halves for smaller mips.
        assert_eq!(mip_gob_height(16, 128), 16); // 16 GOBs tall
        assert_eq!(mip_gob_height(16, 64), 8);   // 8 GOBs tall
        assert_eq!(mip_gob_height(16, 32), 4);   // 4 GOBs tall
        assert_eq!(mip_gob_height(16, 4), 1);    // 1 GOB tall

        // 2-mip RGBA8 32x16 -> mip 0: 32x16 (128x16), mip 1: 16x8 (64x8), base gob_height=2 (2 GOBs tall).
        let tic = MaxwellTicDescriptor::parse_words(&tic_block_linear_2d(
            TicComponentFormat::A8B8G8R8, TicDataType::Unorm, 0x4000, 32, 16, 1, 1, false,
        ))
        .unwrap();
        let info = map_tic_format_to_vk(&tic, &caps).unwrap();
        let (_, _, m0_swiz) = info.block_linear_level_bytes(32, 16, 1, 2).unwrap();
        let (_, _, m1_swiz) = info.block_linear_level_bytes(16, 8, 1, 1).unwrap();
        let (_, _, m0_lin) = info.linear_level_bytes(32, 16).unwrap();
        let (_, _, m1_lin) = info.linear_level_bytes(16, 8).unwrap();
        let swizzled = vec![0x3Cu8; m0_swiz + m1_swiz];
        let mut linear = Vec::new();
        let (out_info, regions) =
            prepare_tic_2d_mipchain_upload(&tic, &swizzled, &caps, &mut linear).unwrap();
        assert_eq!(out_info.vk_format, vk::Format::R8G8B8A8_UNORM);
        assert_eq!(linear.len(), m0_lin + m1_lin);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].buffer_offset, 0);
        assert_eq!(regions[0].image_extent, vk::Extent3D { width: 32, height: 16, depth: 1 });
        assert_eq!(regions[1].buffer_offset, m0_lin as u64);
        assert_eq!(regions[1].image_subresource.mip_level, 1);
        assert_eq!(regions[1].image_extent, vk::Extent3D { width: 16, height: 8, depth: 1 });
        assert!(linear.iter().all(|&b| b == 0x3C));

        // 1D-buffer TIC is rejected cleanly by the 2D image uploader.
        let mut one_d_w = tic_pitch_2d(
            TicComponentFormat::A8B8G8R8, TicDataType::Unorm, 0x2000, 64, 16, 1,
        );
        one_d_w[2] &= !(0x7u32 << 21);
        one_d_w[3] = 0;
        let one_d = MaxwellTicDescriptor::parse_words(&one_d_w).unwrap();
        assert_eq!(
            prepare_tic_2d_mipchain_upload(&one_d, &swizzled, &caps, &mut linear).unwrap_err(),
            TextureUploadError::UnsupportedTextureType(TicTextureType::OneDBuffer)
        );
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
