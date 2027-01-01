//! Decoder and validation for B197 color-target surface descriptors.
//!
//! This module preserves the guest target's address, format and tiling state
//! without claiming that the current swapchain presenter writes those guest
//! allocations. Only formats and layouts with known Vulkan representations are
//! admitted; target execution/writeback remains a separate backend step.

use crate::maxwell_render_state::{
    MaxwellRenderStateSnapshot, RawColorTargetState,
};
use ash::vk;

pub const MAX_GUEST_COLOR_TARGET_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellColorTargetError {
    InvalidTargetIndex,
    MissingRegister(&'static str),
    InvalidUpperAddress,
    InvalidAddress,
    InvalidDimensions,
    InvalidPitchStride,
    InvalidWidthRegister,
    InvalidHeightRegister,
    InvalidFormatRegister,
    InvalidThirdDimensionRegister,
    InvalidLayerOffsetRegister,
    UnsupportedRenderTargetShape,
    RenderTargetSizeOverflow,
    RenderTargetTooLarge,
    DisabledTarget,
    UnsupportedFormat(u8),
    UnsupportedMemoryLayout(u32),
    UnsupportedBlockGeometry {
        width_log2: u8,
        height_log2: u8,
        depth_log2: u8,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellColorTargetFormat {
    pub raw: u8,
    pub vk_format: vk::Format,
    pub bytes_per_pixel: u8,
}

impl MaxwellColorTargetFormat {
    fn decode(raw: u8) -> Result<Self, MaxwellColorTargetError> {
        let (vk_format, bytes_per_pixel) = match raw {
            0xc0 => (vk::Format::R32G32B32A32_SFLOAT, 16),
            0xc1 => (vk::Format::R32G32B32A32_SINT, 16),
            0xc2 => (vk::Format::R32G32B32A32_UINT, 16),
            0xc6 => (vk::Format::R16G16B16A16_UNORM, 8),
            0xc7 => (vk::Format::R16G16B16A16_SNORM, 8),
            0xc8 => (vk::Format::R16G16B16A16_SINT, 8),
            0xc9 => (vk::Format::R16G16B16A16_UINT, 8),
            0xca => (vk::Format::R16G16B16A16_SFLOAT, 8),
            0xcb => (vk::Format::R32G32_SFLOAT, 8),
            0xcc => (vk::Format::R32G32_SINT, 8),
            0xcd => (vk::Format::R32G32_UINT, 8),
            0xde => (vk::Format::R16G16_SFLOAT, 4),
            0xe0 => (vk::Format::B10G11R11_UFLOAT_PACK32, 4),
            0xe3 => (vk::Format::R32_SINT, 4),
            0xe4 => (vk::Format::R32_UINT, 4),
            0xe5 => (vk::Format::R32_SFLOAT, 4),
            0xcf => (vk::Format::B8G8R8A8_UNORM, 4),
            0xd5 => (vk::Format::R8G8B8A8_UNORM, 4),
            0xd6 => (vk::Format::R8G8B8A8_SRGB, 4),
            0x47 => (vk::Format::B8G8R8A8_UNORM, 4),
            0xf2 => (vk::Format::R16_SFLOAT, 2),
            0xf3 => (vk::Format::R8_UNORM, 1),
            0xf5 => (vk::Format::R8_SINT, 1),
            0xf6 => (vk::Format::R8_UINT, 1),
            other => return Err(MaxwellColorTargetError::UnsupportedFormat(other)),
        };
        Ok(Self { raw, vk_format, bytes_per_pixel })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellColorTargetLayout {
    BlockLinear {
        block_height_gobs_log2: u8,
    },
    Pitch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellColorTargetDescriptor {
    pub index: u8,
    pub gpu_address: u64,
    pub width: u32,
    pub height: u32,
    pub format: MaxwellColorTargetFormat,
    pub layout: MaxwellColorTargetLayout,
    /// Raw third-dimension extent. Its interpretation is selected separately.
    pub third_dimension: u32,
    pub third_dimension_is_depth: bool,
    /// Raw B197 array-pitch register; its layout-specific unit has not yet
    /// been converted into a byte stride.
    pub raw_array_pitch: u32,
    pub layer_offset: u16,
    pub raw_memory_layout: u32,
}

impl MaxwellColorTargetDescriptor {
    /// B197 WIDTH is a byte stride for PITCH layout and a pixel width for
    /// BLOCKLINEAR layout. The executable pitch-only subset preserves the full
    /// row stride, including pixels outside the guest viewport.
    pub fn pitch_bytes_per_row(self) -> Result<u32, MaxwellColorTargetError> {
        if self.layout != MaxwellColorTargetLayout::Pitch
            || self.third_dimension != 1
            || self.third_dimension_is_depth
            || self.raw_array_pitch != 0
            || self.layer_offset != 0
        {
            return Err(MaxwellColorTargetError::UnsupportedRenderTargetShape);
        }
        if self.width == 0 || self.height == 0 || self.format.bytes_per_pixel == 0 {
            return Err(MaxwellColorTargetError::InvalidDimensions);
        }
        if self.gpu_address % 256 != 0 {
            return Err(MaxwellColorTargetError::InvalidAddress);
        }
        if self.width % 64 != 0 {
            return Err(MaxwellColorTargetError::InvalidPitchStride);
        }
        if self.width % u32::from(self.format.bytes_per_pixel) != 0 {
            return Err(MaxwellColorTargetError::InvalidPitchStride);
        }
        Ok(self.width)
    }

    pub fn logical_width_pixels(self) -> Result<u32, MaxwellColorTargetError> {
        self.pitch_bytes_per_row()
            .map(|pitch| pitch / u32::from(self.format.bytes_per_pixel))
    }

    /// Complete guest byte span for the PITCH surface, including its row padding.
    pub fn pitch_writeback_byte_len(self) -> Result<u64, MaxwellColorTargetError> {
        let pitch = self.pitch_bytes_per_row()?;
        let byte_len = u64::from(pitch)
            .checked_mul(u64::from(self.height))
            .ok_or(MaxwellColorTargetError::RenderTargetSizeOverflow)?;
        let end = self.gpu_address.checked_add(byte_len)
            .ok_or(MaxwellColorTargetError::RenderTargetSizeOverflow)?;
        if end > (1u64 << 40) {
            return Err(MaxwellColorTargetError::InvalidAddress);
        }
        if byte_len > MAX_GUEST_COLOR_TARGET_BYTES {
            return Err(MaxwellColorTargetError::RenderTargetTooLarge);
        }
        Ok(byte_len)
    }
}

fn require_valid(value: crate::maxwell_render_state::RawMethodValue, name: &'static str)
    -> Result<u32, MaxwellColorTargetError>
{
    if value.valid == 0 {
        return Err(MaxwellColorTargetError::MissingRegister(name));
    }
    Ok(value.raw)
}

pub fn decode_color_target(
    snapshot: &MaxwellRenderStateSnapshot,
    index: usize,
) -> Result<MaxwellColorTargetDescriptor, MaxwellColorTargetError> {
    let target: &RawColorTargetState = snapshot.color_targets.get(index)
        .ok_or(MaxwellColorTargetError::InvalidTargetIndex)?;

    let upper = require_valid(target.address_upper, "address_upper")?;
    if upper & !0xff != 0 {
        return Err(MaxwellColorTargetError::InvalidUpperAddress);
    }
    let lower = require_valid(target.address_lower, "address_lower")?;
    let gpu_address = (u64::from(upper & 0xff) << 32) | u64::from(lower);
    if gpu_address == 0 || gpu_address >= (1u64 << 40) {
        return Err(MaxwellColorTargetError::InvalidAddress);
    }

    let width_raw = require_valid(target.width, "width")?;
    let height_raw = require_valid(target.height, "height")?;
    if width_raw & !0x0fff_ffff != 0 {
        return Err(MaxwellColorTargetError::InvalidWidthRegister);
    }
    if height_raw & !0x0001_ffff != 0 {
        return Err(MaxwellColorTargetError::InvalidHeightRegister);
    }
    let width = width_raw;
    let height = height_raw;
    if width == 0 || height == 0 {
        return Err(MaxwellColorTargetError::InvalidDimensions);
    }

    let format_register = require_valid(target.format, "format")?;
    if format_register & !0xff != 0 {
        return Err(MaxwellColorTargetError::InvalidFormatRegister);
    }
    let format_raw = format_register;
    if format_raw == 0 {
        return Err(MaxwellColorTargetError::DisabledTarget);
    }
    let format = MaxwellColorTargetFormat::decode(format_raw as u8)?;

    let raw_memory_layout = require_valid(target.memory_layout, "memory_layout")?;
    let block_width_log2 = (raw_memory_layout & 0xf) as u8;
    let block_height_log2 = ((raw_memory_layout >> 4) & 0xf) as u8;
    let block_depth_log2 = ((raw_memory_layout >> 8) & 0xf) as u8;
    let layout_kind = (raw_memory_layout >> 12) & 1;
    const DECODED_MEMORY_LAYOUT_MASK: u32 = 0x0001_1fff;
    let unknown_layout_bits = raw_memory_layout & !DECODED_MEMORY_LAYOUT_MASK;
    if unknown_layout_bits != 0 {
        return Err(MaxwellColorTargetError::UnsupportedMemoryLayout(unknown_layout_bits));
    }
    let third_dimension_is_depth = ((raw_memory_layout >> 16) & 1) != 0;
    if block_width_log2 > 5 || block_height_log2 > 5 || block_depth_log2 > 5 {
        return Err(MaxwellColorTargetError::UnsupportedBlockGeometry {
            width_log2: block_width_log2,
            height_log2: block_height_log2,
            depth_log2: block_depth_log2,
        });
    }
    let layout = match layout_kind {
        0 => {
            // This backend's first render-target tranche covers one horizontal
            // GOB and one depth GOB. Wider/deeper blocks need their own address
            // swizzle implementation, not an assumed linear fallback.
            if block_width_log2 != 0 || block_depth_log2 != 0 {
                return Err(MaxwellColorTargetError::UnsupportedBlockGeometry {
                    width_log2: block_width_log2,
                    height_log2: block_height_log2,
                    depth_log2: block_depth_log2,
                });
            }
            MaxwellColorTargetLayout::BlockLinear {
                block_height_gobs_log2: block_height_log2,
            }
        }
        1 => {
            if block_width_log2 != 0 || block_height_log2 != 0 || block_depth_log2 != 0 {
                return Err(MaxwellColorTargetError::UnsupportedBlockGeometry {
                    width_log2: block_width_log2,
                    height_log2: block_height_log2,
                    depth_log2: block_depth_log2,
                });
            }
            MaxwellColorTargetLayout::Pitch
        }
        other => return Err(MaxwellColorTargetError::UnsupportedMemoryLayout(other)),
    };

    let third_dimension = require_valid(target.third_dimension, "third_dimension")?;
    if third_dimension & !0x0fff_ffff != 0 {
        return Err(MaxwellColorTargetError::InvalidThirdDimensionRegister);
    }
    let layer_offset = require_valid(target.layer_offset, "layer_offset")?;
    if layer_offset & !0xffff != 0 {
        return Err(MaxwellColorTargetError::InvalidLayerOffsetRegister);
    }

    Ok(MaxwellColorTargetDescriptor {
        index: index as u8,
        gpu_address,
        width,
        height,
        format,
        layout,
        third_dimension,
        third_dimension_is_depth,
        raw_array_pitch: require_valid(target.array_pitch, "array_pitch")?,
        layer_offset: layer_offset as u16,
        raw_memory_layout,
    })
}

/// Decode all targets whose format register is present and non-disabled. A
/// missing format register means that target slot has not been configured.
pub fn decode_enabled_color_targets(
    snapshot: &MaxwellRenderStateSnapshot,
) -> Result<[Option<MaxwellColorTargetDescriptor>; 8], MaxwellColorTargetError> {
    let mut decoded = [None; 8];
    for (index, raw) in snapshot.color_targets.iter().enumerate() {
        if raw.format.valid == 0 || raw.format.raw & 0xff == 0 {
            continue;
        }
        decoded[index] = Some(decode_color_target(snapshot, index)?);
    }
    Ok(decoded)
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<MaxwellColorTargetFormat>() == 8
        && core::mem::size_of::<MaxwellColorTargetDescriptor>() <= 64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_render_state::RawMethodValue;

    fn value(raw: u32) -> RawMethodValue {
        RawMethodValue { raw, valid: 1 }
    }

    fn target_snapshot() -> MaxwellRenderStateSnapshot {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.color_targets[0] = RawColorTargetState {
            address_upper: value(1),
            address_lower: value(0x2000),
            width: value(1280),
            height: value(720),
            format: value(0xca),
            memory_layout: value(2 << 4),
            third_dimension: value(1),
            array_pitch: value(0),
            layer_offset: value(0),
        };
        snapshot
    }

    #[test]
    fn decodes_b197_block_linear_color_target_without_reinterpreting_address() {
        let decoded = decode_color_target(&target_snapshot(), 0).expect("valid target");
        assert_eq!(decoded.gpu_address, 0x1_0000_2000);
        assert_eq!((decoded.width, decoded.height), (1280, 720));
        assert_eq!(decoded.format.vk_format, vk::Format::R16G16B16A16_SFLOAT);
        assert_eq!(decoded.format.bytes_per_pixel, 8);
        assert_eq!(
            decoded.layout,
            MaxwellColorTargetLayout::BlockLinear { block_height_gobs_log2: 2 },
        );
        assert_eq!(decoded.third_dimension, 1);
    }

    #[test]
    fn decodes_common_b197_rgba_pitch_target_formats() {
        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].width = value(5120);
        snapshot.color_targets[0].memory_layout = value(1 << 12);
        snapshot.color_targets[0].format = value(0xd5);
        let rgba = decode_color_target(&snapshot, 0).expect("RGBA8 target");
        assert_eq!(rgba.format.vk_format, vk::Format::R8G8B8A8_UNORM);
        assert_eq!(rgba.logical_width_pixels(), Ok(1280));

        snapshot.color_targets[0].format = value(0xd6);
        let srgb = decode_color_target(&snapshot, 0).expect("sRGB target");
        assert_eq!(srgb.format.vk_format, vk::Format::R8G8B8A8_SRGB);
        assert_eq!(srgb.pitch_writeback_byte_len(), Ok(5120 * 720));
    }

    #[test]
    fn decodes_pitch_target_and_enabled_slots_only() {
        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].format = value(0x47);
        snapshot.color_targets[0].memory_layout = value(1 << 12);
        let decoded = decode_color_target(&snapshot, 0).expect("pitch target");
        assert_eq!(decoded.format.vk_format, vk::Format::B8G8R8A8_UNORM);
        assert_eq!(decoded.layout, MaxwellColorTargetLayout::Pitch);
        let enabled = decode_enabled_color_targets(&snapshot).expect("enabled targets");
        assert!(enabled[0].is_some());
        assert!(enabled[1].is_none());
    }


    #[test]
    fn computes_pitch_surface_writeback_size_and_rejects_tiled_or_layered_targets() {
        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].format = value(0x47);
        snapshot.color_targets[0].width = value(5120);
        snapshot.color_targets[0].memory_layout = value(1 << 12);
        let target = decode_color_target(&snapshot, 0).expect("valid pitch surface");
        assert_eq!(target.pitch_bytes_per_row(), Ok(5120));
        assert_eq!(target.logical_width_pixels(), Ok(1280));
        assert_eq!(target.pitch_writeback_byte_len(), Ok(5120 * 720));

        let mut invalid_stride = target;
        invalid_stride.width = 5119;
        assert_eq!(
            invalid_stride.pitch_bytes_per_row(),
            Err(MaxwellColorTargetError::InvalidPitchStride),
        );

        let mut tiled = target;
        tiled.layout = MaxwellColorTargetLayout::BlockLinear { block_height_gobs_log2: 1 };
        assert_eq!(
            tiled.pitch_writeback_byte_len(),
            Err(MaxwellColorTargetError::UnsupportedRenderTargetShape),
        );

        let mut layered = target;
        layered.third_dimension = 2;
        assert_eq!(
            layered.pitch_writeback_byte_len(),
            Err(MaxwellColorTargetError::UnsupportedRenderTargetShape),
        );
    }

    #[test]
    fn rejects_incomplete_or_unimplemented_target_state() {
        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].height.valid = 0;
        assert_eq!(
            decode_color_target(&snapshot, 0),
            Err(MaxwellColorTargetError::MissingRegister("height")),
        );

        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].format = value(0x81);
        assert_eq!(
            decode_color_target(&snapshot, 0),
            Err(MaxwellColorTargetError::UnsupportedFormat(0x81)),
        );

        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].memory_layout = value(2);
        assert!(matches!(
            decode_color_target(&snapshot, 0),
            Err(MaxwellColorTargetError::UnsupportedBlockGeometry { .. }),
        ));
    }

    #[test]
    fn rejects_reserved_bits_in_target_registers() {
        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].width = value((1 << 28) | 1280);
        assert_eq!(
            decode_color_target(&snapshot, 0),
            Err(MaxwellColorTargetError::InvalidWidthRegister),
        );

        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].height = value((1 << 17) | 720);
        assert_eq!(
            decode_color_target(&snapshot, 0),
            Err(MaxwellColorTargetError::InvalidHeightRegister),
        );

        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].format = value((1 << 8) | 0xca);
        assert_eq!(
            decode_color_target(&snapshot, 0),
            Err(MaxwellColorTargetError::InvalidFormatRegister),
        );

        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].third_dimension = value(1 << 28);
        assert_eq!(
            decode_color_target(&snapshot, 0),
            Err(MaxwellColorTargetError::InvalidThirdDimensionRegister),
        );

        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].layer_offset = value(1 << 16);
        assert_eq!(
            decode_color_target(&snapshot, 0),
            Err(MaxwellColorTargetError::InvalidLayerOffsetRegister),
        );
    }

    #[test]
    fn rejects_pitch_target_address_and_byte_budget_violations() {
        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].format = value(0x47);
        snapshot.color_targets[0].width = value(5120);
        snapshot.color_targets[0].memory_layout = value(1 << 12);
        snapshot.color_targets[0].address_lower = value(0x2001);
        let unaligned = decode_color_target(&snapshot, 0).expect("descriptor itself decodes");
        assert_eq!(
            unaligned.pitch_bytes_per_row(),
            Err(MaxwellColorTargetError::InvalidAddress),
        );

        let mut snapshot = target_snapshot();
        snapshot.color_targets[0].format = value(0x47);
        snapshot.color_targets[0].width = value(16_448);
        snapshot.color_targets[0].height = value(4096);
        snapshot.color_targets[0].memory_layout = value(1 << 12);
        let oversized = decode_color_target(&snapshot, 0).expect("large descriptor decodes");
        assert_eq!(
            oversized.pitch_writeback_byte_len(),
            Err(MaxwellColorTargetError::RenderTargetTooLarge),
        );
    }

    #[test]
    fn rejects_unmapped_indices_and_disabled_targets() {
        let snapshot = target_snapshot();
        assert_eq!(
            decode_color_target(&snapshot, 8),
            Err(MaxwellColorTargetError::InvalidTargetIndex),
        );
        let mut disabled = target_snapshot();
        disabled.color_targets[0].format = value(0);
        assert_eq!(
            decode_color_target(&disabled, 0),
            Err(MaxwellColorTargetError::DisabledTarget),
        );
    }
}
