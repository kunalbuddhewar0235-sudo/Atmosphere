//! Maxwell-to-Vulkan texture format/sampler translation and Tegra X1
//! block-linear (GOB) deswizzling for linear/optimal `VkImage` uploads.
//!
//! Designed for Nothing Phone 3a (A059) / Adreno 810:
//! - Maps all 14 ASTC 2D formats to native `VK_FORMAT_ASTC_*_BLOCK` formats.
//! - Capability-gates ASTC, BC/DXT, ETC2/EAC, and anisotropic filtering.
//! - Deswizzles Tegra X1 64B x 8-row (512-byte) GOB block-linear layouts for
//!   both uncompressed texels and block-compressed formats (ASTC/BC/ETC2).
//! - Bounds texture/sampler cache counts and per-upload byte budgets.

use crate::maxwell_texture_desc::{
    MaxwellTicDescriptor, MaxwellTscDescriptor, TicComponentFormat, TicDataType, TicMemoryLayout,
    TicSwizzle, TicTextureType, TscAddressMode, TscDepthCompareFunc, TscMagFilter, TscMinFilter,
    TscMipFilter, TscReductionFilter,
};
use ash::vk;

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
    };
    if source_bytes == 0 || source_bytes > MAX_SINGLE_TEXTURE_UPLOAD_BYTES {
        return Err(TextureUploadError::UploadBudgetExceeded);
    }
    Ok(source_bytes)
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
    }
    Ok(info)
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
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
