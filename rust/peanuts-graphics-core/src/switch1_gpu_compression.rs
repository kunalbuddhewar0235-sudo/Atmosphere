//! Switch 1 NVN texture/surface compression semantics, including Tegra X1 Maxwell DCC.
//!
//! This module describes guest storage layout and compression intent. It does
//! not implement Tegra-private compression tags on the host. An Adreno/Vulkan
//! backend may select a native representation only after validating an exact
//! compatible host path; otherwise it must use an uncompressed representation.

use ash::vk;

pub const NVN_TEXTURE_FLAGS_COMPRESSIBLE: u32 = 0x8;
pub const TEGRA_BIG_PAGE_BYTES: u64 = 0x1_0000;
pub const TEGRA_ZCULL_TILE_WIDTH: u64 = 32;
pub const TEGRA_ZCULL_TILE_HEIGHT: u64 = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestTextureTiling {
    Linear,
    BlockLinear,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestPoolCpuAccess {
    CpuAccessible,
    CpuNoAccess,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestPoolCompressionSupport {
    Ordinary,
    Compressible,
    Virtual,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestSurfaceFormat {
    /// Ordinary color surface; bytes per pixel are 4, 8, or 16 for the
    /// Tegra hardware color compression kinds modelled here.
    Color { bytes_per_pixel: u8 },
    DepthStencil,
    /// ASTC remains a texture block format, not Tegra framebuffer compression.
    Astc { block_width: u8, block_height: u8, block_bytes: u8 },
    /// Other guest block-compressed formats (BCn and related formats).
    BlockCompressed { block_width: u8, block_height: u8, block_bytes: u8 },
}

/// Logical Tegra X1 surface compression classes selected by NVN storage rules.
/// Maxwell's ROP/3D hardware performs the lossless color path, including
/// third-generation Delta Color Compression (DCC), plus depth/Z compression.
/// These enum values are guest metadata only; they are not Vulkan format tags.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TegraCompressionKind {
    Generic16Bx2,
    Color32,
    Color64,
    Color128,
    DepthStencil,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostSurfaceRepresentation {
    /// Allowed only when the host backend has verified a compatible native
    /// representation and all required format/image features are enabled.
    NativeCompatibleCompression,
    /// Correctness fallback: keep host storage uncompressed and preserve the
    /// guest compression/layout rules at the translation boundary.
    UncompressedFallback,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestSurfaceRequest {
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub format: GuestSurfaceFormat,
    pub tiling: GuestTextureTiling,
    pub pool_cpu_access: GuestPoolCpuAccess,
    /// NVN rejects COMPRESSIBLE textures on pools that are neither
    /// COMPRESSIBLE nor VIRTUAL, independently of CPU mapping visibility.
    pub pool_compression_support: GuestPoolCompressionSupport,
    /// Guest NVN device state; a request flag alone does not enable Tegra kinds.
    pub device_compression_enabled: bool,
    pub texture_flags: u32,
    /// Uncompressed guest payload size before Tegra big-page tail padding.
    pub uncompressed_storage_bytes: u64,
    /// Unpadded byte stride between array/3D layers, when applicable.
    pub layer_stride_bytes: u64,
    pub zcull_enabled: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestSurfaceLayout {
    pub compression_requested: bool,
    pub hardware_compression_eligible: bool,
    pub compression_kind: TegraCompressionKind,
    pub storage_alignment_bytes: u64,
    pub uncompressed_storage_bytes: u64,
    pub allocated_storage_bytes: u64,
    pub layer_stride_bytes: u64,
    pub zcull_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurfaceLayoutError {
    InvalidDimensions,
    InvalidLayerStride,
    InvalidFormat,
    ArithmeticOverflow,
    InvalidStorageSize,
    CompressibleTextureRequiresEligiblePool,
}

fn align_up(value: u64, alignment: u64) -> Result<u64, SurfaceLayoutError> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return Err(SurfaceLayoutError::InvalidFormat);
    }
    let mask = alignment - 1;
    value.checked_add(mask)
        .map(|rounded| rounded & !mask)
        .ok_or(SurfaceLayoutError::ArithmeticOverflow)
}

fn div_ceil(value: u64, divisor: u64) -> Result<u64, SurfaceLayoutError> {
    value.checked_add(divisor - 1)
        .map(|rounded| rounded / divisor)
        .ok_or(SurfaceLayoutError::ArithmeticOverflow)
}

/// NVN1's non-adaptive ZCull save-area size for depth/stencil formats.
/// The formula is kept separate from texture payload size and is not
/// fabricated for color or ASTC surfaces.
pub fn tegra_zcull_size_bytes(
    width: u32,
    height: u32,
    layers: u32,
) -> Result<u64, SurfaceLayoutError> {
    if width == 0 || height == 0 || layers == 0 {
        return Err(SurfaceLayoutError::InvalidDimensions);
    }
    let tiles_x = div_ceil(u64::from(width), TEGRA_ZCULL_TILE_WIDTH)?;
    let tiles_y = div_ceil(u64::from(height), TEGRA_ZCULL_TILE_HEIGHT)?;
    tiles_x.checked_mul(tiles_y)
        .and_then(|tiles| tiles.checked_mul(u64::from(layers)))
        .and_then(|tiles| tiles.checked_mul(32))
        .and_then(|bytes| bytes.checked_add(224))
        .ok_or(SurfaceLayoutError::ArithmeticOverflow)
}

fn compression_kind(format: GuestSurfaceFormat) -> Result<TegraCompressionKind, SurfaceLayoutError> {
    match format {
        GuestSurfaceFormat::Color { bytes_per_pixel: 4 } => Ok(TegraCompressionKind::Color32),
        GuestSurfaceFormat::Color { bytes_per_pixel: 8 } => Ok(TegraCompressionKind::Color64),
        GuestSurfaceFormat::Color { bytes_per_pixel: 16 } => Ok(TegraCompressionKind::Color128),
        GuestSurfaceFormat::DepthStencil => Ok(TegraCompressionKind::DepthStencil),
        GuestSurfaceFormat::Color { bytes_per_pixel: 0 } => Err(SurfaceLayoutError::InvalidFormat),
        GuestSurfaceFormat::Color { .. }
        | GuestSurfaceFormat::Astc { .. }
        | GuestSurfaceFormat::BlockCompressed { .. } => Ok(TegraCompressionKind::Generic16Bx2),
    }
}

pub fn plan_guest_surface(
    request: GuestSurfaceRequest,
) -> Result<GuestSurfaceLayout, SurfaceLayoutError> {
    if request.width == 0 || request.height == 0 || request.layers == 0 {
        return Err(SurfaceLayoutError::InvalidDimensions);
    }
    if request.uncompressed_storage_bytes == 0 {
        return Err(SurfaceLayoutError::InvalidStorageSize);
    }
    if request.layer_stride_bytes != 0 {
        let minimum = request.layer_stride_bytes
            .checked_mul(u64::from(request.layers))
            .ok_or(SurfaceLayoutError::ArithmeticOverflow)?;
        if minimum > request.uncompressed_storage_bytes {
            return Err(SurfaceLayoutError::InvalidLayerStride);
        }
    }

    // Validate texture block geometry even though the caller supplies the
    // guest-computed payload size.
    match request.format {
        GuestSurfaceFormat::Astc { block_width, block_height, block_bytes }
        | GuestSurfaceFormat::BlockCompressed { block_width, block_height, block_bytes } => {
            if block_width == 0 || block_height == 0 || block_bytes == 0 {
                return Err(SurfaceLayoutError::InvalidFormat);
            }
        }
        _ => {}
    }

    let compression_requested =
        request.texture_flags & NVN_TEXTURE_FLAGS_COMPRESSIBLE != 0;
    if compression_requested
        && request.pool_compression_support == GuestPoolCompressionSupport::Ordinary
    {
        return Err(SurfaceLayoutError::CompressibleTextureRequiresEligiblePool);
    }
    let candidate_kind = compression_kind(request.format)?;
    let hardware_compression_eligible = compression_requested
        && request.device_compression_enabled
        && request.tiling == GuestTextureTiling::BlockLinear
        && request.pool_cpu_access == GuestPoolCpuAccess::CpuNoAccess
        && request.pool_compression_support != GuestPoolCompressionSupport::Ordinary
        && candidate_kind != TegraCompressionKind::Generic16Bx2;
    // GetStorageClass reports the generic kind whenever the NVN compression
    // conditions are not met (including a CPU-writable pool or disabled device).
    let selected_kind = if hardware_compression_eligible {
        candidate_kind
    } else {
        TegraCompressionKind::Generic16Bx2
    };

    let storage_alignment_bytes = if hardware_compression_eligible {
        TEGRA_BIG_PAGE_BYTES
    } else {
        HORIZON_TEXTURE_DEFAULT_ALIGNMENT_BYTES
    };
    let allocated_storage_bytes = if hardware_compression_eligible {
        align_up(request.uncompressed_storage_bytes, TEGRA_BIG_PAGE_BYTES)?
    } else {
        request.uncompressed_storage_bytes
    };
    let zcull_bytes = if request.zcull_enabled
        && matches!(request.format, GuestSurfaceFormat::DepthStencil)
    {
        tegra_zcull_size_bytes(request.width, request.height, request.layers)?
    } else {
        0
    };

    Ok(GuestSurfaceLayout {
        compression_requested,
        hardware_compression_eligible,
        compression_kind: selected_kind,
        storage_alignment_bytes,
        uncompressed_storage_bytes: request.uncompressed_storage_bytes,
        allocated_storage_bytes,
        layer_stride_bytes: request.layer_stride_bytes,
        zcull_bytes,
    })
}

pub const HORIZON_TEXTURE_DEFAULT_ALIGNMENT_BYTES: u64 = 0x200;

pub fn choose_host_surface_representation(
    guest_layout: GuestSurfaceLayout,
    host_has_verified_switch_compatible_compression: bool,
) -> HostSurfaceRepresentation {
    if guest_layout.hardware_compression_eligible
        && host_has_verified_switch_compatible_compression
    {
        HostSurfaceRepresentation::NativeCompatibleCompression
    } else {
        HostSurfaceRepresentation::UncompressedFallback
    }
}

/// Compute the payload size for a block-compressed 2D array without padding
/// the per-layer stride. ASTC uses this path but never acquires a Tegra
/// framebuffer compression kind by virtue of being ASTC.
pub fn block_compressed_payload_size(
    width: u32,
    height: u32,
    layers: u32,
    block_width: u8,
    block_height: u8,
    block_bytes: u8,
) -> Result<u64, SurfaceLayoutError> {
    if width == 0 || height == 0 || layers == 0 {
        return Err(SurfaceLayoutError::InvalidDimensions);
    }
    if block_width == 0 || block_height == 0 || block_bytes == 0 {
        return Err(SurfaceLayoutError::InvalidFormat);
    }
    let blocks_x = div_ceil(u64::from(width), u64::from(block_width))?;
    let blocks_y = div_ceil(u64::from(height), u64::from(block_height))?;
    blocks_x.checked_mul(blocks_y)
        .and_then(|blocks| blocks.checked_mul(u64::from(block_bytes)))
        .and_then(|bytes| bytes.checked_mul(u64::from(layers)))
        .ok_or(SurfaceLayoutError::ArithmeticOverflow)
}


/// Map a Switch texture's block geometry to the corresponding Vulkan ASTC
/// format. ASTC is preserved as a native block-compressed texture format;
/// it is independent of Tegra Maxwell's framebuffer DCC metadata.
pub fn astc_vulkan_format(block_width: u8, block_height: u8) -> Option<vk::Format> {
    match (block_width, block_height) {
        (4, 4) => Some(vk::Format::ASTC_4X4_UNORM_BLOCK),
        (5, 4) => Some(vk::Format::ASTC_5X4_UNORM_BLOCK),
        (5, 5) => Some(vk::Format::ASTC_5X5_UNORM_BLOCK),
        (6, 5) => Some(vk::Format::ASTC_6X5_UNORM_BLOCK),
        (6, 6) => Some(vk::Format::ASTC_6X6_UNORM_BLOCK),
        (8, 5) => Some(vk::Format::ASTC_8X5_UNORM_BLOCK),
        (8, 6) => Some(vk::Format::ASTC_8X6_UNORM_BLOCK),
        (8, 8) => Some(vk::Format::ASTC_8X8_UNORM_BLOCK),
        (10, 5) => Some(vk::Format::ASTC_10X5_UNORM_BLOCK),
        (10, 6) => Some(vk::Format::ASTC_10X6_UNORM_BLOCK),
        (10, 8) => Some(vk::Format::ASTC_10X8_UNORM_BLOCK),
        (10, 10) => Some(vk::Format::ASTC_10X10_UNORM_BLOCK),
        (12, 10) => Some(vk::Format::ASTC_12X10_UNORM_BLOCK),
        (12, 12) => Some(vk::Format::ASTC_12X12_UNORM_BLOCK),
        _ => None,
    }
}

/// Select the uncompressed host VkFormat corresponding to a Switch guest
/// format when the guest has requested Tegra-private surface compression.
/// The Vulkan image remains a normal image on Adreno; Tegra DCC/comptags are
/// never fabricated as Qualcomm Vulkan metadata.
pub fn host_vulkan_format(format: GuestSurfaceFormat) -> Option<vk::Format> {
    match format {
        GuestSurfaceFormat::Color { bytes_per_pixel: 4 } =>
            Some(vk::Format::R8G8B8A8_UNORM),
        GuestSurfaceFormat::Color { bytes_per_pixel: 8 } =>
            Some(vk::Format::R16G16B16A16_SFLOAT),
        GuestSurfaceFormat::Color { bytes_per_pixel: 16 } =>
            Some(vk::Format::R32G32B32A32_SFLOAT),
        GuestSurfaceFormat::DepthStencil =>
            Some(vk::Format::D32_SFLOAT_S8_UINT),
        GuestSurfaceFormat::Astc { block_width, block_height, .. } =>
            astc_vulkan_format(block_width, block_height),
        GuestSurfaceFormat::Color { .. } | GuestSurfaceFormat::BlockCompressed { .. } => None,
    }
}

pub fn abi_self_check() -> bool {
    NVN_TEXTURE_FLAGS_COMPRESSIBLE == 0x8
        && TEGRA_BIG_PAGE_BYTES == 0x1_0000
        && tegra_zcull_size_bytes(1920, 1080, 1) == Ok(0xffe0)
        && astc_vulkan_format(4, 4) == Some(vk::Format::ASTC_4X4_UNORM_BLOCK)
        && astc_vulkan_format(12, 12) == Some(vk::Format::ASTC_12X12_UNORM_BLOCK)
        && astc_vulkan_format(7, 7).is_none()
        && host_vulkan_format(GuestSurfaceFormat::DepthStencil)
            == Some(vk::Format::D32_SFLOAT_S8_UINT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color_request(cpu_access: GuestPoolCpuAccess) -> GuestSurfaceRequest {
        GuestSurfaceRequest {
            width: 960,
            height: 540,
            layers: 1,
            format: GuestSurfaceFormat::Color { bytes_per_pixel: 4 },
            tiling: GuestTextureTiling::BlockLinear,
            pool_cpu_access: cpu_access,
            pool_compression_support: GuestPoolCompressionSupport::Compressible,
            device_compression_enabled: true,
            texture_flags: NVN_TEXTURE_FLAGS_COMPRESSIBLE,
            uncompressed_storage_bytes: 0x258000,
            layer_stride_bytes: 0x258000,
            zcull_enabled: false,
        }
    }

    #[test]
    fn switch_compressible_block_linear_gpu_only_color_surface_uses_big_page_alignment() {
        let plan = plan_guest_surface(color_request(GuestPoolCpuAccess::CpuNoAccess)).expect("test setup must succeed");
        assert!(plan.hardware_compression_eligible);
        assert_eq!(plan.compression_kind, TegraCompressionKind::Color32);
        assert_eq!(plan.storage_alignment_bytes, 0x10000);
        assert_eq!(plan.allocated_storage_bytes, 0x260000);
    }

    #[test]
    fn compressible_flag_does_not_compress_cpu_accessible_storage() {
        let plan = plan_guest_surface(color_request(GuestPoolCpuAccess::CpuAccessible)).expect("test setup must succeed");
        assert!(plan.compression_requested);
        assert!(!plan.hardware_compression_eligible);
        assert_eq!(plan.compression_kind, TegraCompressionKind::Generic16Bx2);
        assert_eq!(plan.allocated_storage_bytes, 0x258000);
        assert_eq!(plan.storage_alignment_bytes, HORIZON_TEXTURE_DEFAULT_ALIGNMENT_BYTES);
    }

    #[test]
    fn compressible_texture_requires_compressible_or_virtual_memory_pool() {
        let mut request = color_request(GuestPoolCpuAccess::CpuNoAccess);
        request.pool_compression_support = GuestPoolCompressionSupport::Ordinary;
        assert_eq!(
            plan_guest_surface(request),
            Err(SurfaceLayoutError::CompressibleTextureRequiresEligiblePool),
        );

        request.pool_compression_support = GuestPoolCompressionSupport::Virtual;
        let virtual_pool_plan = plan_guest_surface(request).expect("virtual pool supports compression");
        assert!(virtual_pool_plan.hardware_compression_eligible);
    }

    #[test]
    fn disabled_device_compression_selects_the_generic_pte_kind() {
        let mut request = color_request(GuestPoolCpuAccess::CpuNoAccess);
        request.device_compression_enabled = false;
        let plan = plan_guest_surface(request).expect("generic fallback should remain valid");
        assert!(plan.compression_requested);
        assert!(!plan.hardware_compression_eligible);
        assert_eq!(plan.compression_kind, TegraCompressionKind::Generic16Bx2);
        assert_eq!(plan.storage_alignment_bytes, HORIZON_TEXTURE_DEFAULT_ALIGNMENT_BYTES);
    }

    #[test]
    fn astc_is_block_compressed_texture_storage_not_tegra_color_compression() {
        let payload = block_compressed_payload_size(128, 128, 1, 4, 4, 16).expect("test setup must succeed");
        assert_eq!(payload, 16 * 32 * 32);
        let mut request = color_request(GuestPoolCpuAccess::CpuNoAccess);
        request.format = GuestSurfaceFormat::Astc { block_width: 4, block_height: 4, block_bytes: 16 };
        request.uncompressed_storage_bytes = payload;
        request.layer_stride_bytes = payload;
        let plan = plan_guest_surface(request).expect("test setup must succeed");
        assert!(!plan.hardware_compression_eligible);
        assert_eq!(plan.compression_kind, TegraCompressionKind::Generic16Bx2);
    }

    #[test]
    fn zcull_size_uses_switch_nvN1_depth_formula() {
        assert_eq!(tegra_zcull_size_bytes(1920, 1080, 1), Ok(0xffe0));
        assert_eq!(tegra_zcull_size_bytes(32, 32, 2), Ok(288));
    }

    #[test]
    fn adreno_translation_falls_back_uncompressed_without_verified_native_support() {
        let plan = plan_guest_surface(color_request(GuestPoolCpuAccess::CpuNoAccess)).expect("test setup must succeed");
        assert_eq!(
            choose_host_surface_representation(plan, false),
            HostSurfaceRepresentation::UncompressedFallback,
        );
        assert_eq!(
            choose_host_surface_representation(plan, true),
            HostSurfaceRepresentation::NativeCompatibleCompression,
        );
    }

    #[test]
    fn non_block_linear_and_non_compressible_formats_do_not_gain_hardware_compression() {
        let mut request = color_request(GuestPoolCpuAccess::CpuNoAccess);
        request.tiling = GuestTextureTiling::Linear;
        assert!(!plan_guest_surface(request).expect("test setup must succeed").hardware_compression_eligible);
        request = color_request(GuestPoolCpuAccess::CpuNoAccess);
        request.texture_flags = 0;
        assert!(!plan_guest_surface(request).expect("test setup must succeed").hardware_compression_eligible);
    }
}
