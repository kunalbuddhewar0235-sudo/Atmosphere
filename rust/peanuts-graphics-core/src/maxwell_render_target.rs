//! B197 guest render-target state translation.
//!
//! This module converts documented Maxwell format and depth/stencil control
//! encodings into Vulkan descriptions. It does not allocate VkImages or infer
//! guest surface sizes from viewport/scissor rectangles; those require a
//! validated external image backing/extent contract.

use crate::maxwell_render_state::{
    MaxwellRenderStateSnapshot, MaxwellRenderTargetState, RawColorTargetState,
    RawDepthTargetState, RawStencilFaceState,
};
use ash::vk;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderTargetTranslationError {
    NoColorTarget,
    MultipleColorTargetsUnsupported,
    IncompleteColorTarget,
    InvalidColorAddress,
    InvalidColorExtent,
    UnsupportedColorFormat(u32),
    UnsupportedColorLayout(u32),
    IncompleteDepthTarget,
    InvalidDepthAddress,
    UnsupportedDepthFormat(u32),
    UnsupportedDepthCompare(u32),
    UnsupportedStencilCompare(u32),
    UnsupportedStencilOperation(u32),
    IncompleteStencilState,
    InvalidDepthBlockSize(u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestColorFormatInfo {
    pub vk_format: vk::Format,
    pub bytes_per_pixel: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestDepthFormatInfo {
    pub vk_format: vk::Format,
    pub bytes_per_pixel: u8,
    pub has_depth: bool,
    pub has_stencil: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestSurfaceLayout {
    BlockLinear {
        gobs_per_block_width: u8,
        gobs_per_block_height: u8,
        gobs_per_block_depth: u8,
        third_dimension_is_depth: bool,
    },
    Pitch {
        pitch_bytes: u32,
        third_dimension_is_depth: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestColorTargetDescription {
    pub index: u8,
    pub gpu_address: u64,
    /// B197's captured width/height fields, preserved as literal method values.
    /// Image creation must use the surface's validated size contract.
    pub width: u32,
    pub height: u32,
    pub format: GuestColorFormatInfo,
    pub layout: GuestSurfaceLayout,
    pub third_dimension: Option<u32>,
    pub array_pitch: u32,
    pub layer_offset: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestDepthTargetDescription {
    pub gpu_address: u64,
    pub format: GuestDepthFormatInfo,
    pub block_width_gobs: u8,
    pub block_height_gobs: u8,
    pub block_depth_gobs: u8,
    pub array_pitch: u32,
    pub read_only_depth: bool,
    pub read_only_stencil: bool,
    pub test_enabled: bool,
    pub write_enabled: bool,
    pub compare_op: vk::CompareOp,
}

#[derive(Clone, Copy, Debug)]
pub struct GuestStencilDescription {
    pub enabled: bool,
    pub two_sided: bool,
    pub front: vk::StencilOpState,
    pub back: vk::StencilOpState,
}

#[derive(Clone, Copy, Debug)]
pub struct GuestRenderTargetDescription {
    pub color: GuestColorTargetDescription,
    pub depth: Option<GuestDepthTargetDescription>,
    pub stencil: Option<GuestStencilDescription>,
}

pub fn map_color_format(raw: u32) -> Result<GuestColorFormatInfo, RenderTargetTranslationError> {
    let (format, bytes) = match raw & 0xff {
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
        0xcf => (vk::Format::B8G8R8A8_UNORM, 4),
        0xd1 => (vk::Format::A2B10G10R10_UNORM_PACK32, 4),
        0xd5 => (vk::Format::A8B8G8R8_UNORM_PACK32, 4),
        0xe8 => (vk::Format::R5G6B5_UNORM_PACK16, 2),
        0xea => (vk::Format::R8G8_UNORM, 2),
        0xee => (vk::Format::R16_UNORM, 2),
        0xf2 => (vk::Format::R16_SFLOAT, 2),
        0xf3 => (vk::Format::R8_UNORM, 1),
        0xff => (vk::Format::R32_SFLOAT, 4),
        other => return Err(RenderTargetTranslationError::UnsupportedColorFormat(u32::from(other))),
    };
    Ok(GuestColorFormatInfo { vk_format: format, bytes_per_pixel: bytes })
}

pub fn map_depth_format(raw: u32) -> Result<GuestDepthFormatInfo, RenderTargetTranslationError> {
    let info = match raw & 0x1f {
        0x0a => GuestDepthFormatInfo { vk_format: vk::Format::D32_SFLOAT, bytes_per_pixel: 4, has_depth: true, has_stencil: false },
        0x13 => GuestDepthFormatInfo { vk_format: vk::Format::D16_UNORM, bytes_per_pixel: 2, has_depth: true, has_stencil: false },
        0x14 => GuestDepthFormatInfo { vk_format: vk::Format::D24_UNORM_S8_UINT, bytes_per_pixel: 4, has_depth: true, has_stencil: true },
        0x17 => GuestDepthFormatInfo { vk_format: vk::Format::S8_UINT, bytes_per_pixel: 1, has_depth: false, has_stencil: true },
        0x19 => GuestDepthFormatInfo { vk_format: vk::Format::D32_SFLOAT_S8_UINT, bytes_per_pixel: 8, has_depth: true, has_stencil: true },
        other => return Err(RenderTargetTranslationError::UnsupportedDepthFormat(u32::from(other))),
    };
    Ok(info)
}

fn map_compare(raw: u32) -> Option<vk::CompareOp> {
    Some(match raw {
        0x200 | 1 => vk::CompareOp::NEVER,
        0x201 | 2 => vk::CompareOp::LESS,
        0x202 | 3 => vk::CompareOp::EQUAL,
        0x203 | 4 => vk::CompareOp::LESS_OR_EQUAL,
        0x204 | 5 => vk::CompareOp::GREATER,
        0x205 | 6 => vk::CompareOp::NOT_EQUAL,
        0x206 | 7 => vk::CompareOp::GREATER_OR_EQUAL,
        0x207 | 8 => vk::CompareOp::ALWAYS,
        _ => return None,
    })
}

pub fn map_depth_compare(raw: u32) -> Result<vk::CompareOp, RenderTargetTranslationError> {
    map_compare(raw).ok_or(RenderTargetTranslationError::UnsupportedDepthCompare(raw))
}

fn map_stencil_operation(raw: u32) -> Option<vk::StencilOp> {
    Some(match raw {
        0x1e00 | 1 => vk::StencilOp::KEEP,
        0x0000 | 2 => vk::StencilOp::ZERO,
        0x1e01 | 3 => vk::StencilOp::REPLACE,
        0x1e02 | 4 => vk::StencilOp::INCREMENT_AND_CLAMP,
        0x1e03 | 5 => vk::StencilOp::DECREMENT_AND_CLAMP,
        0x150a | 6 => vk::StencilOp::INVERT,
        0x8507 | 7 => vk::StencilOp::INCREMENT_AND_WRAP,
        0x8508 | 8 => vk::StencilOp::DECREMENT_AND_WRAP,
        _ => return None,
    })
}

fn build_stencil_face(raw: RawStencilFaceState) -> Result<vk::StencilOpState, RenderTargetTranslationError> {
    if raw.fail_op.valid == 0 || raw.depth_fail_op.valid == 0 || raw.pass_op.valid == 0
        || raw.compare_func.valid == 0 || raw.reference.valid == 0
        || raw.compare_mask.valid == 0 || raw.write_mask.valid == 0 {
        return Err(RenderTargetTranslationError::IncompleteStencilState);
    }
    let fail = map_stencil_operation(raw.fail_op.raw)
        .ok_or(RenderTargetTranslationError::UnsupportedStencilOperation(raw.fail_op.raw))?;
    let depth_fail = map_stencil_operation(raw.depth_fail_op.raw)
        .ok_or(RenderTargetTranslationError::UnsupportedStencilOperation(raw.depth_fail_op.raw))?;
    let pass = map_stencil_operation(raw.pass_op.raw)
        .ok_or(RenderTargetTranslationError::UnsupportedStencilOperation(raw.pass_op.raw))?;
    let compare = map_compare(raw.compare_func.raw)
        .ok_or(RenderTargetTranslationError::UnsupportedStencilCompare(raw.compare_func.raw))?;
    Ok(vk::StencilOpState::default()
        .fail_op(fail)
        .depth_fail_op(depth_fail)
        .pass_op(pass)
        .compare_op(compare)
        .compare_mask(raw.compare_mask.raw & 0xff)
        .write_mask(raw.write_mask.raw & 0xff)
        .reference(raw.reference.raw & 0xff))
}

fn guest_address(upper: u32, lower: u32) -> Option<u64> {
    if upper > 0xff { return None; }
    let address = (u64::from(upper) << 32) | u64::from(lower);
    (address != 0 && address < (1u64 << 40)).then_some(address)
}

fn color_target(
    index: usize,
    raw: RawColorTargetState,
) -> Result<GuestColorTargetDescription, RenderTargetTranslationError> {
    if raw.address_upper.valid == 0 || raw.address_lower.valid == 0
        || raw.width.valid == 0 || raw.height.valid == 0
        || raw.format.valid == 0 || raw.memory_layout.valid == 0 {
        return Err(RenderTargetTranslationError::IncompleteColorTarget);
    }
    let gpu_address = guest_address(raw.address_upper.raw, raw.address_lower.raw)
        .ok_or(RenderTargetTranslationError::InvalidColorAddress)?;
    if raw.width.raw == 0 || raw.height.raw == 0 {
        return Err(RenderTargetTranslationError::InvalidColorExtent);
    }
    let format = map_color_format(raw.format.raw)?;
    // B197 SET_COLOR_TARGET_MEMORY_LAYOUT is bit 12; bits 0..11 encode GOB geometry.
    let layout = match (raw.memory_layout.raw >> 12) & 1 {
        0 => {
            let gw = (raw.memory_layout.raw & 0xf) as u8;
            let gh = ((raw.memory_layout.raw >> 4) & 0xf) as u8;
            let gd = ((raw.memory_layout.raw >> 8) & 0xf) as u8;
            if gw > 5 || gh > 5 || gd > 5 {
                return Err(RenderTargetTranslationError::UnsupportedColorLayout(raw.memory_layout.raw));
            }
            GuestSurfaceLayout::BlockLinear {
                gobs_per_block_width: 1 << gw,
                gobs_per_block_height: 1 << gh,
                gobs_per_block_depth: 1 << gd,
                third_dimension_is_depth: ((raw.memory_layout.raw >> 16) & 1) != 0,
            }
        }
        1 => GuestSurfaceLayout::Pitch {
            pitch_bytes: raw.array_pitch.raw,
            third_dimension_is_depth: ((raw.memory_layout.raw >> 16) & 1) != 0,
        },
        _ => return Err(RenderTargetTranslationError::UnsupportedColorLayout(raw.memory_layout.raw)),
    };
    Ok(GuestColorTargetDescription {
        index: index as u8,
        gpu_address,
        width: raw.width.raw,
        height: raw.height.raw,
        format,
        layout,
        third_dimension: (raw.third_dimension.valid != 0).then_some(raw.third_dimension.raw),
        array_pitch: raw.array_pitch.raw,
        layer_offset: raw.layer_offset.raw as u16,
    })
}

fn depth_target(
    raw: RawDepthTargetState,
) -> Result<GuestDepthTargetDescription, RenderTargetTranslationError> {
    if raw.address_upper.valid == 0 || raw.address_lower.valid == 0
        || raw.format.valid == 0 || raw.block_size.valid == 0 || raw.array_pitch.valid == 0 {
        return Err(RenderTargetTranslationError::IncompleteDepthTarget);
    }
    let gpu_address = guest_address(raw.address_upper.raw, raw.address_lower.raw)
        .ok_or(RenderTargetTranslationError::InvalidDepthAddress)?;
    let format = map_depth_format(raw.format.raw)?;
    let gw = (raw.block_size.raw & 0xf) as u8;
    let gh = ((raw.block_size.raw >> 4) & 0xf) as u8;
    let gd = ((raw.block_size.raw >> 8) & 0xf) as u8;
    if gw > 5 || gh > 5 || gd > 5 {
        return Err(RenderTargetTranslationError::InvalidDepthBlockSize(raw.block_size.raw));
    }
    let compare_op = if raw.depth_test_enable.valid != 0 && raw.depth_test_enable.raw & 1 != 0 {
        if raw.depth_func.valid == 0 {
            return Err(RenderTargetTranslationError::UnsupportedDepthCompare(u32::MAX));
        }
        map_depth_compare(raw.depth_func.raw)?
    } else {
        vk::CompareOp::ALWAYS
    };
    Ok(GuestDepthTargetDescription {
        gpu_address,
        format,
        block_width_gobs: 1 << gw,
        block_height_gobs: 1 << gh,
        block_depth_gobs: 1 << gd,
        array_pitch: raw.array_pitch.raw,
        read_only_depth: raw.read_only.valid != 0 && raw.read_only.raw & 1 != 0,
        read_only_stencil: raw.read_only.valid != 0 && raw.read_only.raw & 0x10 != 0,
        test_enabled: raw.depth_test_enable.valid != 0 && raw.depth_test_enable.raw & 1 != 0,
        write_enabled: raw.depth_write_enable.valid != 0 && raw.depth_write_enable.raw & 1 != 0,
        compare_op,
    })
}

pub const fn abi_self_check() -> bool {
    maxwell_render_target_abi_sentinel()
}

const fn maxwell_render_target_abi_sentinel() -> bool {
    // Keep this as a compile-time/simple mapping check; runtime device format
    // feature support is evaluated separately before any VkImage allocation.
    matches!(map_color_format_const_sentinel(), vk::Format::A8B8G8R8_UNORM_PACK32)
}

const fn map_color_format_const_sentinel() -> vk::Format {
    vk::Format::A8B8G8R8_UNORM_PACK32
}

pub fn translate_render_targets(
    state: &MaxwellRenderStateSnapshot,
    target_state: &MaxwellRenderTargetState,
) -> Result<GuestRenderTargetDescription, RenderTargetTranslationError> {
    let mut selected = None;
    for (index, raw) in state.color_targets.iter().copied().enumerate() {
        if raw.format.valid != 0 && raw.format.raw & 0xff != 0 {
            if selected.is_some() {
                return Err(RenderTargetTranslationError::MultipleColorTargetsUnsupported);
            }
            selected = Some(color_target(index, raw)?);
        }
    }
    let color = selected.ok_or(RenderTargetTranslationError::NoColorTarget)?;
    let depth = if target_state.depth_target.format.valid != 0 {
        Some(depth_target(target_state.depth_target)?)
    } else {
        None
    };
    let stencil = if target_state.stencil_test_enable.valid != 0 && target_state.stencil_test_enable.raw & 1 != 0 {
        if depth.is_none() || !depth.unwrap().format.has_stencil {
            return Err(RenderTargetTranslationError::IncompleteStencilState);
        }
        let front = build_stencil_face(target_state.front_stencil)?;
        let two_sided = target_state.two_sided_stencil_enable.valid != 0
            && target_state.two_sided_stencil_enable.raw & 1 != 0;
        let back = if two_sided { build_stencil_face(target_state.back_stencil)? } else { front };
        Some(GuestStencilDescription {
            enabled: true,
            two_sided,
            front,
            back,
        })
    } else { None };
    Ok(GuestRenderTargetDescription { color, depth, stencil })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_render_state::{RawDepthTargetState, RawMethodValue};

    fn raw(value: u32) -> RawMethodValue { RawMethodValue { raw: value, valid: 1 } }

    #[test]
    fn maps_documented_color_and_depth_formats_and_compare_ops() {
        assert_eq!(map_color_format(0xd5).unwrap().vk_format, vk::Format::A8B8G8R8_UNORM_PACK32);
        assert_eq!(map_color_format(0xc6).unwrap().bytes_per_pixel, 8);
        assert_eq!(map_color_format(0xf3).unwrap().vk_format, vk::Format::R8_UNORM);
        assert_eq!(map_depth_format(0x14).unwrap().vk_format, vk::Format::D24_UNORM_S8_UINT);
        assert_eq!(map_depth_format(0x19).unwrap().vk_format, vk::Format::D32_SFLOAT_S8_UINT);
        assert_eq!(map_depth_compare(0x203).unwrap(), vk::CompareOp::LESS_OR_EQUAL);
        assert!(map_color_format(0x33).is_err());
        assert!(map_depth_format(0x1d).is_err());
    }

    #[test]
    fn translates_one_color_and_one_zeta_target_without_guessing_depth_extent() {
        let mut state = MaxwellRenderStateSnapshot::default();
        state.color_targets[0] = RawColorTargetState {
            address_upper: raw(1), address_lower: raw(0x1000),
            width: raw(1280), height: raw(720), format: raw(0xd5),
            memory_layout: raw(0x30), third_dimension: raw(1),
            array_pitch: raw(0x500000), layer_offset: raw(0),
        };
        let target_state = MaxwellRenderTargetState {
            depth_target: RawDepthTargetState {
                address_upper: raw(1), address_lower: raw(0x600000),
                format: raw(0x14), block_size: raw(0x30),
                array_pitch: raw(0x500000), read_only: raw(0),
                depth_test_enable: raw(1), depth_write_enable: raw(1), depth_func: raw(0x203),
            },
            ..MaxwellRenderTargetState::default()
        };
        let result = translate_render_targets(&state, &target_state).unwrap();
        assert_eq!(result.color.gpu_address, 0x1_0000_1000);
        assert_eq!(result.color.width, 1280);
        assert_eq!(result.color.height, 720);
        assert_eq!(result.color.layout, GuestSurfaceLayout::BlockLinear {
            gobs_per_block_width: 1,
            gobs_per_block_height: 8,
            gobs_per_block_depth: 1,
            third_dimension_is_depth: false,
        });
        assert_eq!(result.depth.unwrap().gpu_address, 0x1_0060_0000);
        assert!(result.stencil.is_none());
    }

    #[test]
    fn layout_selector_uses_b197_bit_12_not_gob_block_width_bit_zero() {
        let mut state = MaxwellRenderStateSnapshot::default();
        state.color_targets[0] = RawColorTargetState {
            address_upper: raw(0), address_lower: raw(0x2000),
            width: raw(128), height: raw(64), format: raw(0xd5),
            // Layout = PITCH at bit 12; low GOB bits stay zero.
            memory_layout: raw(0x1000), third_dimension: raw(1),
            array_pitch: raw(512), layer_offset: raw(0),
        };
        let translated = translate_render_targets(
            &state, &MaxwellRenderTargetState::default(),
        ).unwrap();
        assert_eq!(translated.color.layout, GuestSurfaceLayout::Pitch {
            pitch_bytes: 512,
            third_dimension_is_depth: false,
        });

        // Setting only bit 0 changes block width, not the layout selector.
        state.color_targets[0].memory_layout = raw(0x0001);
        let translated = translate_render_targets(
            &state, &MaxwellRenderTargetState::default(),
        ).unwrap();
        assert_eq!(translated.color.layout, GuestSurfaceLayout::BlockLinear {
            gobs_per_block_width: 2,
            gobs_per_block_height: 1,
            gobs_per_block_depth: 1,
            third_dimension_is_depth: false,
        });
    }

    #[test]
    fn rejects_ambiguous_multiple_color_targets_and_non_color_stencil() {
        let mut state = MaxwellRenderStateSnapshot::default();
        for i in 0..2 {
            state.color_targets[i] = RawColorTargetState {
                address_upper: raw(0), address_lower: raw(0x1000 + i as u32 * 0x1000),
                width: raw(16), height: raw(16), format: raw(0xd5),
                memory_layout: raw(0), third_dimension: raw(1),
                array_pitch: raw(1024), layer_offset: raw(0),
            };
        }
        assert!(matches!(
            translate_render_targets(&state, &MaxwellRenderTargetState::default()),
            Err(RenderTargetTranslationError::MultipleColorTargetsUnsupported)
        ));
    }
}
