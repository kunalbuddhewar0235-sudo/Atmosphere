//! B197 framebuffer logic-operation decoding and Vulkan compatibility checks.
//!
//! The guest register values remain explicit until the bounded RT0 Vulkan
//! pipeline validates the optional logicOp feature and the color format class.

use crate::maxwell_render_state::MaxwellRenderStateSnapshot;
use ash::vk;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellLogicOpStateError {
    InvalidEnable(u32),
    UnsupportedOperation(u32),
}

/// Validated B197 logic-op state for one Vulkan color attachment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestLogicOpState {
    pub enabled: bool,
    pub operation: vk::LogicOp,
}

impl GuestLogicOpState {
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            operation: vk::LogicOp::CLEAR,
        }
    }

    /// Pipeline-key words. Unlike blend constants, both fields are static
    /// Vulkan pipeline state and must distinguish cached pipelines.
    pub fn cache_key_words(self) -> [u32; 2] {
        [u32::from(self.enabled), self.operation.as_raw() as u32]
    }
}

fn decode_operation(raw: u32) -> Result<vk::LogicOp, MaxwellLogicOpStateError> {
    let operation = match raw {
        0x1500 => vk::LogicOp::CLEAR,
        0x1501 => vk::LogicOp::AND,
        0x1502 => vk::LogicOp::AND_REVERSE,
        0x1503 => vk::LogicOp::COPY,
        0x1504 => vk::LogicOp::AND_INVERTED,
        0x1505 => vk::LogicOp::NO_OP,
        0x1506 => vk::LogicOp::XOR,
        0x1507 => vk::LogicOp::OR,
        0x1508 => vk::LogicOp::NOR,
        0x1509 => vk::LogicOp::EQUIVALENT,
        0x150a => vk::LogicOp::INVERT,
        0x150b => vk::LogicOp::OR_REVERSE,
        0x150c => vk::LogicOp::COPY_INVERTED,
        0x150d => vk::LogicOp::OR_INVERTED,
        0x150e => vk::LogicOp::NAND,
        0x150f => vk::LogicOp::SET,
        other => return Err(MaxwellLogicOpStateError::UnsupportedOperation(other)),
    };
    Ok(operation)
}

/// Decode the two B197 methods captured by `maxwell_render_state.rs`.
///
/// Unwritten enable means disabled; an unwritten operation while enabled
/// follows Maxwell emulator fallback behavior (NO_OP). An operation register
/// is ignored when the logic-op unit is disabled.
pub fn decode_guest_logic_op(
    snapshot: &MaxwellRenderStateSnapshot,
) -> Result<GuestLogicOpState, MaxwellLogicOpStateError> {
    let enable = snapshot.logic_op.enable;
    if enable.valid == 0 || enable.raw == 0 {
        return Ok(GuestLogicOpState::disabled());
    }
    if enable.raw != 1 {
        return Err(MaxwellLogicOpStateError::InvalidEnable(enable.raw));
    }

    let operation = if snapshot.logic_op.operation.valid == 0 {
        0x1505
    } else {
        snapshot.logic_op.operation.raw
    };
    Ok(GuestLogicOpState {
        enabled: true,
        operation: decode_operation(operation)?,
    })
}

/// Whether a format decoded from the current Maxwell RT table belongs to the
/// integer or normalized-integer classes on which Vulkan framebuffer logic
/// operations are defined. Floating-point, sRGB, and UFLOAT targets fail closed.
pub fn vk_format_supports_logic_op(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::A2B10G10R10_UNORM_PACK32
            | vk::Format::R32G32B32A32_SINT
            | vk::Format::R32G32B32A32_UINT
            | vk::Format::R16G16B16A16_UNORM
            | vk::Format::R16G16B16A16_SNORM
            | vk::Format::R16G16B16A16_SINT
            | vk::Format::R16G16B16A16_UINT
            | vk::Format::R32G32_SINT
            | vk::Format::R32G32_UINT
            | vk::Format::R32_SINT
            | vk::Format::R32_UINT
            | vk::Format::B8G8R8A8_UNORM
            | vk::Format::R8G8B8A8_UNORM
            | vk::Format::R8_UNORM
            | vk::Format::R8_SINT
            | vk::Format::R8_UINT
    )
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<GuestLogicOpState>() <= 8
        && decode_operation(0x1500) == Ok(vk::LogicOp::CLEAR)
        && decode_operation(0x150f) == Ok(vk::LogicOp::SET)
        && decode_operation(0x1510).is_err()
        && !vk_format_supports_logic_op(vk::Format::R32G32B32A32_SFLOAT)
        && vk_format_supports_logic_op(vk::Format::R8G8B8A8_UNORM)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_render_state::RawMethodValue;

    fn value(raw: u32) -> RawMethodValue {
        RawMethodValue { raw, valid: 1 }
    }

    #[test]
    fn decodes_all_sixteen_maxwell_logic_operations() {
        let expected = [
            vk::LogicOp::CLEAR,
            vk::LogicOp::AND,
            vk::LogicOp::AND_REVERSE,
            vk::LogicOp::COPY,
            vk::LogicOp::AND_INVERTED,
            vk::LogicOp::NO_OP,
            vk::LogicOp::XOR,
            vk::LogicOp::OR,
            vk::LogicOp::NOR,
            vk::LogicOp::EQUIVALENT,
            vk::LogicOp::INVERT,
            vk::LogicOp::OR_REVERSE,
            vk::LogicOp::COPY_INVERTED,
            vk::LogicOp::OR_INVERTED,
            vk::LogicOp::NAND,
            vk::LogicOp::SET,
        ];
        for (offset, operation) in expected.into_iter().enumerate() {
            assert_eq!(decode_operation(0x1500 + offset as u32), Ok(operation));
        }
    }

    #[test]
    fn disabled_logic_op_ignores_unwritten_or_unknown_operation() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.logic_op.operation = value(0xffff_ffff);
        assert_eq!(decode_guest_logic_op(&snapshot), Ok(GuestLogicOpState::disabled()));
        snapshot.logic_op.enable = value(0);
        assert_eq!(decode_guest_logic_op(&snapshot), Ok(GuestLogicOpState::disabled()));
    }

    #[test]
    fn enabled_logic_op_defaults_to_maxwell_no_op_fallback() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.logic_op.enable = value(1);
        assert_eq!(
            decode_guest_logic_op(&snapshot),
            Ok(GuestLogicOpState {
                enabled: true,
                operation: vk::LogicOp::NO_OP,
            }),
        );
    }

    #[test]
    fn rejects_malformed_enable_and_unknown_operation() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.logic_op.enable = value(2);
        assert_eq!(
            decode_guest_logic_op(&snapshot),
            Err(MaxwellLogicOpStateError::InvalidEnable(2)),
        );

        snapshot.logic_op.enable = value(1);
        snapshot.logic_op.operation = value(0x1510);
        assert_eq!(
            decode_guest_logic_op(&snapshot),
            Err(MaxwellLogicOpStateError::UnsupportedOperation(0x1510)),
        );
    }

    #[test]
    fn only_integer_and_normalized_integer_formats_are_allowed() {
        for format in [
            vk::Format::A2B10G10R10_UNORM_PACK32,
            vk::Format::R32G32B32A32_SINT,
            vk::Format::R32G32B32A32_UINT,
            vk::Format::R16G16B16A16_UNORM,
            vk::Format::R16G16B16A16_SNORM,
            vk::Format::R16G16B16A16_SINT,
            vk::Format::R16G16B16A16_UINT,
            vk::Format::R32G32_SINT,
            vk::Format::R32G32_UINT,
            vk::Format::R32_SINT,
            vk::Format::R32_UINT,
            vk::Format::B8G8R8A8_UNORM,
            vk::Format::R8G8B8A8_UNORM,
            vk::Format::R8_UNORM,
            vk::Format::R8_SINT,
            vk::Format::R8_UINT,
        ] {
            assert!(vk_format_supports_logic_op(format), "{format:?}");
        }
        for format in [
            vk::Format::R32G32B32A32_SFLOAT,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::Format::R32G32_SFLOAT,
            vk::Format::R32_SFLOAT,
            vk::Format::B10G11R11_UFLOAT_PACK32,
            vk::Format::R8G8B8A8_SRGB,
            vk::Format::UNDEFINED,
        ] {
            assert!(!vk_format_supports_logic_op(format), "{format:?}");
        }
    }
}
