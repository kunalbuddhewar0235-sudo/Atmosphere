//! B197 shared and per-render-target blend-state decoding for the bounded Vulkan path.
//!
//! This module translates B197 shared/per-target blend equations, supported
//! factors, write masks, standard dynamic blend-color registers and dual-source
//! factors. Dual-source factors are only valid with a remapped secondary output
//! and a device that enables VK_FEATURE_DUAL_SRC_BLEND.

use crate::maxwell_render_state::{
    MaxwellRenderStateSnapshot, RawBlendTargetState, RawGlobalBlendState, RawMethodValue,
};
use ash::vk;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellBlendStateError {
    InvalidBlendEnable { target: u8, raw: u32 },
    UnsupportedBlendTarget(u8),
    MissingRegister(&'static str),
    InvalidSeparateAlpha(u32),
    InvalidColorWriteMask(u32),
    InvalidBlendStatePerTargetMode(u32),
    UnsupportedBlendOperation { field: &'static str, raw: u32 },
    UnsupportedBlendFactor { field: &'static str, raw: u32 },
    IllegalBlendFactorUse { field: &'static str, raw: u32 },
}

/// One Vulkan color attachment's translated B197 blend state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestColorBlendAttachment {
    pub enabled: bool,
    pub source_color: vk::BlendFactor,
    pub destination_color: vk::BlendFactor,
    pub color_operation: vk::BlendOp,
    pub source_alpha: vk::BlendFactor,
    pub destination_alpha: vk::BlendFactor,
    pub alpha_operation: vk::BlendOp,
    pub write_mask: vk::ColorComponentFlags,
    /// Exact guest f32 bit patterns for dynamic Vulkan blend constants.
    /// Dynamic values intentionally do not participate in the pipeline key.
    pub blend_constant_bits: [u32; 4],
}

impl GuestColorBlendAttachment {
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            source_color: vk::BlendFactor::ONE,
            destination_color: vk::BlendFactor::ZERO,
            color_operation: vk::BlendOp::ADD,
            source_alpha: vk::BlendFactor::ONE,
            destination_alpha: vk::BlendFactor::ZERO,
            alpha_operation: vk::BlendOp::ADD,
            write_mask: vk::ColorComponentFlags::RGBA,
            blend_constant_bits: [0; 4],
        }
    }

    pub fn to_vulkan(self) -> vk::PipelineColorBlendAttachmentState {
        vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(self.enabled)
            .src_color_blend_factor(self.source_color)
            .dst_color_blend_factor(self.destination_color)
            .color_blend_op(self.color_operation)
            .src_alpha_blend_factor(self.source_alpha)
            .dst_alpha_blend_factor(self.destination_alpha)
            .alpha_blend_op(self.alpha_operation)
            .color_write_mask(self.write_mask)
    }

    /// Convert the guest bit patterns for vkCmdSetBlendConstants.
    pub fn blend_constants(self) -> [f32; 4] {
        self.blend_constant_bits.map(f32::from_bits)
    }

    /// True when a color or alpha equation consumes Maxwell's secondary
    /// fragment output (SPH target 1, remapped to SPIR-V Location 0, Index 1).
    pub fn uses_dual_source(self) -> bool {
        [
            self.source_color,
            self.destination_color,
            self.source_alpha,
            self.destination_alpha,
        ]
        .into_iter()
        .any(|factor| matches!(
            factor,
            vk::BlendFactor::SRC1_COLOR
                | vk::BlendFactor::ONE_MINUS_SRC1_COLOR
                | vk::BlendFactor::SRC1_ALPHA
                | vk::BlendFactor::ONE_MINUS_SRC1_ALPHA
        ))
    }

    /// Stable equation/enable/write-mask words included in the pipeline key.
    /// Blend constants are dynamic Vulkan state and are deliberately excluded.
    pub fn cache_key_words(self) -> [u32; 8] {
        [
            u32::from(self.enabled),
            self.source_color.as_raw() as u32,
            self.destination_color.as_raw() as u32,
            self.color_operation.as_raw() as u32,
            self.source_alpha.as_raw() as u32,
            self.destination_alpha.as_raw() as u32,
            self.alpha_operation.as_raw() as u32,
            self.write_mask.as_raw() as u32,
        ]
    }
}

fn required(value: RawMethodValue, name: &'static str) -> Result<u32, MaxwellBlendStateError> {
    if value.valid == 0 {
        return Err(MaxwellBlendStateError::MissingRegister(name));
    }
    Ok(value.raw)
}

fn decode_operation(
    raw: u32,
    field: &'static str,
) -> Result<vk::BlendOp, MaxwellBlendStateError> {
    // B197 exposes both the OpenGL enum values and the compact D3D aliases.
    let operation = match raw {
        0x0000_8006 | 0x0000_0001 => vk::BlendOp::ADD,
        0x0000_800a | 0x0000_0002 => vk::BlendOp::SUBTRACT,
        0x0000_800b | 0x0000_0003 => vk::BlendOp::REVERSE_SUBTRACT,
        0x0000_8007 | 0x0000_0004 => vk::BlendOp::MIN,
        0x0000_8008 | 0x0000_0005 => vk::BlendOp::MAX,
        other => {
            return Err(MaxwellBlendStateError::UnsupportedBlendOperation {
                field,
                raw: other,
            });
        }
    };
    Ok(operation)
}

fn decode_factor(
    raw: u32,
    field: &'static str,
    source_factor: bool,
) -> Result<vk::BlendFactor, MaxwellBlendStateError> {
    // OpenGL-style B197 factors.
    let factor = match raw {
        0x0000_4000 | 0x0000_0001 => vk::BlendFactor::ZERO,
        0x0000_4001 | 0x0000_0002 => vk::BlendFactor::ONE,
        0x0000_4300 | 0x0000_0003 => vk::BlendFactor::SRC_COLOR,
        0x0000_4301 | 0x0000_0004 => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
        0x0000_4302 | 0x0000_0005 => vk::BlendFactor::SRC_ALPHA,
        0x0000_4303 | 0x0000_0006 => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        0x0000_4304 | 0x0000_0007 => vk::BlendFactor::DST_ALPHA,
        0x0000_4305 | 0x0000_0008 => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
        0x0000_4306 | 0x0000_0009 => vk::BlendFactor::DST_COLOR,
        0x0000_4307 | 0x0000_000a => vk::BlendFactor::ONE_MINUS_DST_COLOR,
        0x0000_4308 | 0x0000_000b if source_factor => {
            vk::BlendFactor::SRC_ALPHA_SATURATE
        }
        0x0000_4308 | 0x0000_000b => {
            return Err(MaxwellBlendStateError::IllegalBlendFactorUse { field, raw });
        }
        // GL constant color/alpha and D3D blend-factor aliases.
        0x0000_c001 | 0x0000_000e => vk::BlendFactor::CONSTANT_COLOR,
        0x0000_c002 | 0x0000_000f => vk::BlendFactor::ONE_MINUS_CONSTANT_COLOR,
        0x0000_c003 => vk::BlendFactor::CONSTANT_ALPHA,
        0x0000_c004 => vk::BlendFactor::ONE_MINUS_CONSTANT_ALPHA,
        // B197 SRC1 factors consume the secondary fragment color output.
        // The draw path remaps SPH target 1 to SPIR-V Location 0, Index 1 and
        // validates VK_FEATURE_DUAL_SRC_BLEND and maxFragmentDualSrcAttachments.
        0x0000_c900 | 0x0000_0010 => vk::BlendFactor::SRC1_COLOR,
        0x0000_c901 | 0x0000_0011 => vk::BlendFactor::ONE_MINUS_SRC1_COLOR,
        0x0000_c902 | 0x0000_0012 => vk::BlendFactor::SRC1_ALPHA,
        0x0000_c903 | 0x0000_0013 => vk::BlendFactor::ONE_MINUS_SRC1_ALPHA,
        other => {
            return Err(MaxwellBlendStateError::UnsupportedBlendFactor {
                field,
                raw: other,
            });
        }
    };
    Ok(factor)
}

fn decode_color_write_mask(
    value: RawMethodValue,
) -> Result<vk::ColorComponentFlags, MaxwellBlendStateError> {
    // An unwritten CT_WRITE register retains the all-components-enabled
    // default. The active register fields are single bits at 0/4/8/12.
    let raw = if value.valid == 0 { 0x1111 } else { value.raw };
    if raw & !0x1111 != 0 {
        return Err(MaxwellBlendStateError::InvalidColorWriteMask(raw));
    }
    let mut mask = vk::ColorComponentFlags::empty();
    if raw & 0x0001 != 0 {
        mask |= vk::ColorComponentFlags::R;
    }
    if raw & 0x0010 != 0 {
        mask |= vk::ColorComponentFlags::G;
    }
    if raw & 0x0100 != 0 {
        mask |= vk::ColorComponentFlags::B;
    }
    if raw & 0x1000 != 0 {
        mask |= vk::ColorComponentFlags::A;
    }
    Ok(mask)
}

#[derive(Clone, Copy, Debug)]
struct RawBlendEquation {
    separate_alpha: RawMethodValue,
    color_operation: RawMethodValue,
    color_source_factor: RawMethodValue,
    color_destination_factor: RawMethodValue,
    alpha_operation: RawMethodValue,
    alpha_source_factor: RawMethodValue,
    alpha_destination_factor: RawMethodValue,
}

impl From<&RawBlendTargetState> for RawBlendEquation {
    fn from(target: &RawBlendTargetState) -> Self {
        Self {
            separate_alpha: target.separate_alpha,
            color_operation: target.color_operation,
            color_source_factor: target.color_source_factor,
            color_destination_factor: target.color_destination_factor,
            alpha_operation: target.alpha_operation,
            alpha_source_factor: target.alpha_source_factor,
            alpha_destination_factor: target.alpha_destination_factor,
        }
    }
}

impl From<&RawGlobalBlendState> for RawBlendEquation {
    fn from(global: &RawGlobalBlendState) -> Self {
        Self {
            separate_alpha: global.separate_alpha,
            color_operation: global.color_operation,
            color_source_factor: global.color_source_factor,
            color_destination_factor: global.color_destination_factor,
            alpha_operation: global.alpha_operation,
            alpha_source_factor: global.alpha_source_factor,
            alpha_destination_factor: global.alpha_destination_factor,
        }
    }
}

impl RawBlendEquation {
    /// Maxwell3D reset defaults: separate alpha off; ADD with ONE/ZERO for
    /// both color and alpha. The guest need not rewrite untouched registers.
    fn with_hardware_defaults(mut self) -> Self {
        if self.separate_alpha.valid == 0 {
            self.separate_alpha = RawMethodValue { raw: 0, valid: 1 };
        }
        if self.color_operation.valid == 0 {
            self.color_operation = RawMethodValue { raw: 1, valid: 1 };
        }
        if self.color_source_factor.valid == 0 {
            self.color_source_factor = RawMethodValue { raw: 2, valid: 1 };
        }
        if self.color_destination_factor.valid == 0 {
            self.color_destination_factor = RawMethodValue { raw: 1, valid: 1 };
        }
        if self.alpha_operation.valid == 0 {
            self.alpha_operation = RawMethodValue { raw: 1, valid: 1 };
        }
        if self.alpha_source_factor.valid == 0 {
            self.alpha_source_factor = RawMethodValue { raw: 2, valid: 1 };
        }
        if self.alpha_destination_factor.valid == 0 {
            self.alpha_destination_factor = RawMethodValue { raw: 1, valid: 1 };
        }
        self
    }
}

fn decode_enabled_equation(
    raw: RawBlendEquation,
    write_mask: vk::ColorComponentFlags,
    blend_constant_bits: [u32; 4],
) -> Result<GuestColorBlendAttachment, MaxwellBlendStateError> {
    let raw = raw.with_hardware_defaults();
    let separate_alpha = required(raw.separate_alpha, "separate_alpha")?;
    if separate_alpha > 1 {
        return Err(MaxwellBlendStateError::InvalidSeparateAlpha(separate_alpha));
    }

    let color_operation = decode_operation(
        required(raw.color_operation, "color_operation")?,
        "color_operation",
    )?;
    let source_color = decode_factor(
        required(raw.color_source_factor, "color_source_factor")?,
        "color_source_factor",
        true,
    )?;
    let destination_color = decode_factor(
        required(raw.color_destination_factor, "color_destination_factor")?,
        "color_destination_factor",
        false,
    )?;

    let (alpha_operation, source_alpha, destination_alpha) = if separate_alpha == 1 {
        (
            decode_operation(
                required(raw.alpha_operation, "alpha_operation")?,
                "alpha_operation",
            )?,
            decode_factor(
                required(raw.alpha_source_factor, "alpha_source_factor")?,
                "alpha_source_factor",
                true,
            )?,
            decode_factor(
                required(raw.alpha_destination_factor, "alpha_destination_factor")?,
                "alpha_destination_factor",
                false,
            )?,
        )
    } else {
        // With separate-alpha disabled, B197 reuses the color equation/factors.
        (color_operation, source_color, destination_color)
    };

    Ok(GuestColorBlendAttachment {
        enabled: true,
        source_color,
        destination_color,
        color_operation,
        source_alpha,
        destination_alpha,
        alpha_operation,
        write_mask,
        blend_constant_bits,
    })
}

/// Translate B197 blending for the live single-attachment RT0 renderer.
///
/// SET_BLEND(0) supplies the enable bit in both modes. With
/// SET_BLEND_STATE_PER_TARGET clear, the common 0x133c..0x1358 equation bank
/// is used. With it set, RT0's 0x1e00..0x1e18 per-target bank is used.
/// Other enabled render targets remain rejected because MRT is not implemented.
pub fn decode_guest_blend_attachment(
    snapshot: &MaxwellRenderStateSnapshot,
) -> Result<GuestColorBlendAttachment, MaxwellBlendStateError> {
    let write_mask = decode_color_write_mask(snapshot.color_write_masks[0])?;
    let blend_constant_bits = snapshot.blend_color.map(|component| {
        if component.valid == 0 { 0 } else { component.raw }
    });

    for (index, target) in snapshot.blend_targets.iter().enumerate() {
        if target.enable.valid == 0 {
            continue;
        }
        if target.enable.raw > 1 {
            return Err(MaxwellBlendStateError::InvalidBlendEnable {
                target: index as u8,
                raw: target.enable.raw,
            });
        }
        if index != 0 && target.enable.raw == 1 {
            return Err(MaxwellBlendStateError::UnsupportedBlendTarget(index as u8));
        }
    }

    let target_zero = &snapshot.blend_targets[0];
    if target_zero.enable.valid == 0 || target_zero.enable.raw == 0 {
        let mut disabled = GuestColorBlendAttachment::disabled();
        disabled.write_mask = write_mask;
        disabled.blend_constant_bits = blend_constant_bits;
        return Ok(disabled);
    }

    // The B197 mode bit is reset to zero (shared/global blending).
    let mode = if snapshot.blend_state_per_target.valid == 0 {
        0
    } else {
        snapshot.blend_state_per_target.raw
    };
    match mode {
        0 => decode_enabled_equation(
            RawBlendEquation::from(&snapshot.global_blend),
            write_mask,
            blend_constant_bits,
        ),
        1 => decode_enabled_equation(
            RawBlendEquation::from(target_zero),
            write_mask,
            blend_constant_bits,
        ),
        raw => Err(MaxwellBlendStateError::InvalidBlendStatePerTargetMode(raw)),
    }
}

pub fn abi_self_check() -> bool {
    GuestColorBlendAttachment::disabled().cache_key_words()[0] == 0
        && GuestColorBlendAttachment::disabled().cache_key_words()[7]
            == vk::ColorComponentFlags::RGBA.as_raw() as u32
        && core::mem::size_of::<GuestColorBlendAttachment>() <= 48
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(raw: u32) -> RawMethodValue {
        RawMethodValue { raw, valid: 1 }
    }

    fn rgba8_blending_snapshot() -> MaxwellRenderStateSnapshot {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.blend_state_per_target = value(1);
        snapshot.blend_targets[0] = RawBlendTargetState {
            enable: value(1),
            separate_alpha: value(1),
            color_operation: value(0x8006),
            color_source_factor: value(0x4302),
            color_destination_factor: value(0x4303),
            alpha_operation: value(0x8006),
            alpha_source_factor: value(0x4001),
            alpha_destination_factor: value(0x4000),
        };
        snapshot
    }

    #[test]
    fn disabled_blending_does_not_require_unused_factor_registers() {
        let snapshot = MaxwellRenderStateSnapshot::default();
        let state = decode_guest_blend_attachment(&snapshot).expect("disabled by default");
        assert!(!state.enabled);
        assert_eq!(state.to_vulkan().blend_enable, 0);
    }

    #[test]
    fn translates_separate_color_and_alpha_equations() {
        let state = decode_guest_blend_attachment(&rgba8_blending_snapshot())
            .expect("known B197 blend values");
        assert!(state.enabled);
        assert_eq!(state.source_color, vk::BlendFactor::SRC_ALPHA);
        assert_eq!(state.destination_color, vk::BlendFactor::ONE_MINUS_SRC_ALPHA);
        assert_eq!(state.color_operation, vk::BlendOp::ADD);
        assert_eq!(state.source_alpha, vk::BlendFactor::ONE);
        assert_eq!(state.destination_alpha, vk::BlendFactor::ZERO);
        assert_eq!(state.alpha_operation, vk::BlendOp::ADD);
        assert_eq!(state.to_vulkan().blend_enable, 1);
    }

    #[test]
    fn reuses_color_equation_when_separate_alpha_is_disabled() {
        let mut snapshot = rgba8_blending_snapshot();
        snapshot.blend_targets[0].separate_alpha = value(0);
        snapshot.blend_targets[0].alpha_operation = RawMethodValue::default();
        snapshot.blend_targets[0].alpha_source_factor = RawMethodValue::default();
        snapshot.blend_targets[0].alpha_destination_factor = RawMethodValue::default();
        let state = decode_guest_blend_attachment(&snapshot).expect("shared color/alpha equation");
        assert_eq!(state.alpha_operation, state.color_operation);
        assert_eq!(state.source_alpha, state.source_color);
        assert_eq!(state.destination_alpha, state.destination_color);
    }

    #[test]
    fn translates_d3d_aliases_and_min_max_operations() {
        let mut snapshot = rgba8_blending_snapshot();
        snapshot.blend_targets[0].color_operation = value(4);
        snapshot.blend_targets[0].color_source_factor = value(5);
        snapshot.blend_targets[0].color_destination_factor = value(1);
        snapshot.blend_targets[0].alpha_operation = value(5);
        snapshot.blend_targets[0].alpha_source_factor = value(2);
        snapshot.blend_targets[0].alpha_destination_factor = value(1);
        let state = decode_guest_blend_attachment(&snapshot).expect("D3D aliases");
        assert_eq!(state.color_operation, vk::BlendOp::MIN);
        assert_eq!(state.source_color, vk::BlendFactor::SRC_ALPHA);
        assert_eq!(state.alpha_operation, vk::BlendOp::MAX);
        assert_eq!(state.source_alpha, vk::BlendFactor::ONE);
    }

    #[test]
    fn translates_gl_and_d3d_dual_source_blend_factors() {
        let mut snapshot = rgba8_blending_snapshot();
        snapshot.blend_targets[0].color_source_factor = value(0xc900);
        snapshot.blend_targets[0].color_destination_factor = value(0xc901);
        snapshot.blend_targets[0].alpha_source_factor = value(0xc902);
        snapshot.blend_targets[0].alpha_destination_factor = value(0xc903);

        let gl = decode_guest_blend_attachment(&snapshot)
            .expect("GL SRC1 blend factors");
        assert_eq!(gl.source_color, vk::BlendFactor::SRC1_COLOR);
        assert_eq!(gl.destination_color, vk::BlendFactor::ONE_MINUS_SRC1_COLOR);
        assert_eq!(gl.source_alpha, vk::BlendFactor::SRC1_ALPHA);
        assert_eq!(gl.destination_alpha, vk::BlendFactor::ONE_MINUS_SRC1_ALPHA);
        assert!(gl.uses_dual_source());

        snapshot.blend_targets[0].color_source_factor = value(0x10);
        snapshot.blend_targets[0].color_destination_factor = value(0x11);
        snapshot.blend_targets[0].alpha_source_factor = value(0x12);
        snapshot.blend_targets[0].alpha_destination_factor = value(0x13);
        let d3d = decode_guest_blend_attachment(&snapshot)
            .expect("D3D SRC1 blend factors");
        assert_eq!(d3d.source_color, vk::BlendFactor::SRC1_COLOR);
        assert_eq!(d3d.destination_color, vk::BlendFactor::ONE_MINUS_SRC1_COLOR);
        assert_eq!(d3d.source_alpha, vk::BlendFactor::SRC1_ALPHA);
        assert_eq!(d3d.destination_alpha, vk::BlendFactor::ONE_MINUS_SRC1_ALPHA);
        assert!(d3d.uses_dual_source());
    }

    #[test]
    fn non_dual_source_factors_do_not_enable_the_secondary_shader_output() {
        let state = decode_guest_blend_attachment(&rgba8_blending_snapshot())
            .expect("ordinary blend factors");
        assert!(!state.uses_dual_source());
    }

    #[test]
    fn translates_gl_constant_color_and_alpha_factors_with_exact_guest_rgba() {
        let mut snapshot = rgba8_blending_snapshot();
        let expected = [0.125_f32, 0.25_f32, 0.5_f32, 0.75_f32];
        snapshot.blend_color = expected.map(|component| value(component.to_bits()));
        snapshot.blend_targets[0].color_source_factor = value(0xc001);
        snapshot.blend_targets[0].color_destination_factor = value(0xc002);
        snapshot.blend_targets[0].alpha_source_factor = value(0xc003);
        snapshot.blend_targets[0].alpha_destination_factor = value(0xc004);

        let state = decode_guest_blend_attachment(&snapshot)
            .expect("GL constant color/alpha blend factors");
        assert_eq!(state.source_color, vk::BlendFactor::CONSTANT_COLOR);
        assert_eq!(state.destination_color, vk::BlendFactor::ONE_MINUS_CONSTANT_COLOR);
        assert_eq!(state.source_alpha, vk::BlendFactor::CONSTANT_ALPHA);
        assert_eq!(state.destination_alpha, vk::BlendFactor::ONE_MINUS_CONSTANT_ALPHA);
        assert_eq!(state.blend_constants(), expected);
    }

    #[test]
    fn translates_d3d_blend_factor_aliases_to_constant_color() {
        let mut snapshot = rgba8_blending_snapshot();
        snapshot.blend_targets[0].color_source_factor = value(0x0e);
        snapshot.blend_targets[0].color_destination_factor = value(0x0f);
        let state = decode_guest_blend_attachment(&snapshot)
            .expect("D3D blend-factor aliases");
        assert_eq!(state.source_color, vk::BlendFactor::CONSTANT_COLOR);
        assert_eq!(state.destination_color, vk::BlendFactor::ONE_MINUS_CONSTANT_COLOR);
    }

    #[test]
    fn dynamic_blend_constants_do_not_fragment_the_pipeline_cache_key() {
        let mut first = rgba8_blending_snapshot();
        let mut second = first;
        first.blend_color = [value(0x3f80_0000); 4];
        second.blend_color = [value(0x3f00_0000); 4];
        let first_state = decode_guest_blend_attachment(&first).expect("first constants");
        let second_state = decode_guest_blend_attachment(&second).expect("second constants");
        assert_ne!(first_state.blend_constant_bits, second_state.blend_constant_bits);
        assert_eq!(first_state.cache_key_words(), second_state.cache_key_words());
    }

    #[test]
    fn rejects_destination_alpha_saturate_and_unknown_operations() {
        let mut snapshot = rgba8_blending_snapshot();
        snapshot.blend_targets[0].color_destination_factor = value(0x4308);
        assert_eq!(
            decode_guest_blend_attachment(&snapshot),
            Err(MaxwellBlendStateError::IllegalBlendFactorUse {
                field: "color_destination_factor",
                raw: 0x4308,
            }),
        );

        snapshot.blend_targets[0].color_destination_factor = value(0x4303);
        snapshot.blend_targets[0].alpha_operation = value(0xdead);
        assert_eq!(
            decode_guest_blend_attachment(&snapshot),
            Err(MaxwellBlendStateError::UnsupportedBlendOperation {
                field: "alpha_operation",
                raw: 0xdead,
            }),
        );
    }

    #[test]
    fn translates_shared_global_blend_equations_and_factors() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.blend_targets[0].enable = value(1);
        snapshot.blend_state_per_target = value(0);
        snapshot.global_blend = RawGlobalBlendState {
            separate_alpha: value(1),
            color_operation: value(0x800a),
            color_source_factor: value(0x4302),
            color_destination_factor: value(0x4303),
            alpha_operation: value(0x8008),
            alpha_source_factor: value(0x4001),
            alpha_destination_factor: value(0x4000),
        };

        let state = decode_guest_blend_attachment(&snapshot)
            .expect("shared/global B197 blend bank");
        assert!(state.enabled);
        assert_eq!(state.color_operation, vk::BlendOp::SUBTRACT);
        assert_eq!(state.source_color, vk::BlendFactor::SRC_ALPHA);
        assert_eq!(state.destination_color, vk::BlendFactor::ONE_MINUS_SRC_ALPHA);
        assert_eq!(state.alpha_operation, vk::BlendOp::MAX);
        assert_eq!(state.source_alpha, vk::BlendFactor::ONE);
        assert_eq!(state.destination_alpha, vk::BlendFactor::ZERO);
    }

    #[test]
    fn shared_mode_reuses_color_equation_when_global_separate_alpha_is_disabled() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.blend_targets[0].enable = value(1);
        snapshot.blend_state_per_target = value(0);
        snapshot.global_blend = RawGlobalBlendState {
            separate_alpha: value(0),
            color_operation: value(0x8006),
            color_source_factor: value(0x4302),
            color_destination_factor: value(0x4303),
            ..RawGlobalBlendState::default()
        };
        let state = decode_guest_blend_attachment(&snapshot)
            .expect("shared color/alpha blend equation");
        assert_eq!(state.alpha_operation, state.color_operation);
        assert_eq!(state.source_alpha, state.source_color);
        assert_eq!(state.destination_alpha, state.destination_color);
    }

    #[test]
    fn shared_mode_uses_maxwell_reset_defaults_when_registers_are_unwritten() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.blend_targets[0].enable = value(1);

        let state = decode_guest_blend_attachment(&snapshot)
            .expect("shared mode and blend equation use Maxwell reset defaults");
        assert!(state.enabled);
        assert_eq!(state.color_operation, vk::BlendOp::ADD);
        assert_eq!(state.source_color, vk::BlendFactor::ONE);
        assert_eq!(state.destination_color, vk::BlendFactor::ZERO);
        assert_eq!(state.alpha_operation, vk::BlendOp::ADD);
        assert_eq!(state.source_alpha, vk::BlendFactor::ONE);
        assert_eq!(state.destination_alpha, vk::BlendFactor::ZERO);
    }

    #[test]
    fn independent_mode_uses_maxwell_reset_defaults_for_unwritten_rt0_equation() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.blend_targets[0].enable = value(1);
        snapshot.blend_state_per_target = value(1);

        let state = decode_guest_blend_attachment(&snapshot)
            .expect("independent mode's RT0 equation has Maxwell reset defaults");
        assert!(state.enabled);
        assert_eq!(state.color_operation, vk::BlendOp::ADD);
        assert_eq!(state.source_color, vk::BlendFactor::ONE);
        assert_eq!(state.destination_color, vk::BlendFactor::ZERO);
    }

    #[test]
    fn rejects_invalid_blend_mode_selector_values() {
        let mut snapshot = MaxwellRenderStateSnapshot::default();
        snapshot.blend_targets[0].enable = value(1);
        snapshot.blend_state_per_target = value(2);
        assert_eq!(
            decode_guest_blend_attachment(&snapshot),
            Err(MaxwellBlendStateError::InvalidBlendStatePerTargetMode(2)),
        );
    }

    #[test]
    fn translates_component_write_masks_and_rejects_reserved_bits() {
        let mut snapshot = rgba8_blending_snapshot();
        snapshot.color_write_masks[0] = value(0x0101);
        let state = decode_guest_blend_attachment(&snapshot).expect("R and B writes");
        assert_eq!(
            state.write_mask,
            vk::ColorComponentFlags::R | vk::ColorComponentFlags::B,
        );

        snapshot.color_write_masks[0] = value(0x0002);
        assert_eq!(
            decode_guest_blend_attachment(&snapshot),
            Err(MaxwellBlendStateError::InvalidColorWriteMask(0x0002)),
        );
    }

    #[test]
    fn applies_reset_default_separate_alpha_and_rejects_malformed_flags_or_other_targets() {
        let mut snapshot = rgba8_blending_snapshot();
        snapshot.blend_targets[0].separate_alpha.valid = 0;
        let defaulted = decode_guest_blend_attachment(&snapshot)
            .expect("unwritten separate-alpha selector uses reset-disabled state");
        assert_eq!(defaulted.alpha_operation, defaulted.color_operation);
        assert_eq!(defaulted.source_alpha, defaulted.source_color);
        assert_eq!(defaulted.destination_alpha, defaulted.destination_color);

        snapshot = rgba8_blending_snapshot();
        snapshot.blend_targets[0].separate_alpha = value(2);
        assert_eq!(
            decode_guest_blend_attachment(&snapshot),
            Err(MaxwellBlendStateError::InvalidSeparateAlpha(2)),
        );

        snapshot = rgba8_blending_snapshot();
        snapshot.blend_targets[0].enable = value(2);
        assert_eq!(
            decode_guest_blend_attachment(&snapshot),
            Err(MaxwellBlendStateError::InvalidBlendEnable { target: 0, raw: 2 }),
        );

        snapshot = rgba8_blending_snapshot();
        snapshot.blend_targets[1].enable = value(1);
        assert_eq!(
            decode_guest_blend_attachment(&snapshot),
            Err(MaxwellBlendStateError::UnsupportedBlendTarget(1)),
        );
    }
}
