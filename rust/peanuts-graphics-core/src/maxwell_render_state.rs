//! Rust-owned raw Maxwell B197 render-state capture.
//!
//! Records raw method payloads in guest command order. This module does not
//! normalize formats, reinterpret viewport bit patterns, or create Vulkan state.

use crate::maxwell_pushbuffer::MaxwellMethodWrite;

pub const MAX_RENDER_STATE_WRITES: usize = 1_048_576;
pub const MAXWELL_B197_CLASS_ID: u16 = 0xb197;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawMethodValue {
    pub raw: u32,
    /// C++ stores this as bool plus padding. A u32 preserves the same eight-byte
    /// layout while keeping the Rust/C ABI explicit and independently testable.
    pub valid: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawColorTargetState {
    pub address_upper: RawMethodValue,
    pub address_lower: RawMethodValue,
    pub width: RawMethodValue,
    pub height: RawMethodValue,
    pub format: RawMethodValue,
    pub memory_layout: RawMethodValue,
    pub third_dimension: RawMethodValue,
    pub array_pitch: RawMethodValue,
    pub layer_offset: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawViewportTransformState {
    pub scale_x: RawMethodValue,
    pub scale_y: RawMethodValue,
    pub scale_z: RawMethodValue,
    pub offset_x: RawMethodValue,
    pub offset_y: RawMethodValue,
    pub offset_z: RawMethodValue,
    pub coordinate_swizzle: RawMethodValue,
    pub snap_grid_precision: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawViewportClipState {
    pub horizontal: RawMethodValue,
    pub vertical: RawMethodValue,
    pub min_z: RawMethodValue,
    pub max_z: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawWindowClipState {
    pub horizontal: RawMethodValue,
    pub vertical: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawScissorState {
    pub enable: RawMethodValue,
    pub horizontal: RawMethodValue,
    pub vertical: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawTextureDescriptorPoolState {
    pub address_upper: RawMethodValue,
    pub address_lower: RawMethodValue,
    pub maximum_index: RawMethodValue,
}

/// Raw B197 per-render-target blend state. Values remain unnormalized until
/// a dedicated factor/operation translator validates their exact enum domain.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawBlendTargetState {
    /// B197 SET_BLEND(i) at 0x1360 + i*4.
    pub enable: RawMethodValue,
    /// B197 per-target blend bank at 0x1e00 + i*0x20.
    pub separate_alpha: RawMethodValue,
    pub color_operation: RawMethodValue,
    pub color_source_factor: RawMethodValue,
    pub color_destination_factor: RawMethodValue,
    pub alpha_operation: RawMethodValue,
    pub alpha_source_factor: RawMethodValue,
    pub alpha_destination_factor: RawMethodValue,
}

/// Raw B197 shared/global blend equation bank.
///
/// B197 uses this bank when SET_BLEND_STATE_PER_TARGET (0x12e4) is zero.
/// Per-target SET_BLEND(i) registers still supply the render-target enable bits.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawGlobalBlendState {
    pub separate_alpha: RawMethodValue,
    pub color_operation: RawMethodValue,
    pub color_source_factor: RawMethodValue,
    pub color_destination_factor: RawMethodValue,
    pub alpha_operation: RawMethodValue,
    pub alpha_source_factor: RawMethodValue,
    pub alpha_destination_factor: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawLogicOpState {
    /// B197 SET_LOGIC_OP (0x19C4): zero disables framebuffer logic operations.
    pub enable: RawMethodValue,
    /// B197 SET_LOGIC_OP_OP (0x19C8): Maxwell enum value 0x1500..0x150F.
    pub operation: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellRenderStateSnapshot {
    pub object_class: u16,
    pub reserved: u16,
    pub color_targets: [RawColorTargetState; 8],
    pub blend_targets: [RawBlendTargetState; 8],
    pub viewport_transforms: [RawViewportTransformState; 16],
    pub viewport_clips: [RawViewportClipState; 16],
    pub window_clips: [RawWindowClipState; 8],
    pub scissors: [RawScissorState; 16],
    /// B197 SET_TEX_SAMPLER_POOL_A/B/C (0x155c/0x1560/0x1564).
    pub texture_sampler_pool: RawTextureDescriptorPoolState,
    /// B197 SET_TEX_HEADER_POOL_A/B/C (0x1574/0x1578/0x157c).
    pub texture_header_pool: RawTextureDescriptorPoolState,
    pub viewport_z_clip: RawMethodValue,
    pub viewport_pixel: RawMethodValue,
    pub viewport_scale_offset: RawMethodValue,
    pub viewport_clip_control: RawMethodValue,
    /// B197 SET_CT_WRITE(i) at 0x1a00 + i*4; one enable bit per component
    /// at bit positions 0, 4, 8 and 12.
    pub color_write_masks: [RawMethodValue; 8],
    /// B197 SET_BLEND_STATE_PER_TARGET at 0x12e4 selects independent
    /// per-render-target equations instead of shared global blend state.
    pub blend_state_per_target: RawMethodValue,
    /// Shared B197 blend equations/factors (methods 0x133c..0x1358).
    pub global_blend: RawGlobalBlendState,
    /// B197 BLEND_COLOR RGBA float bit patterns at 0x131c/0x1320/0x1324/0x1328.
    /// These are the standard Vulkan blend constants, not iterated-blend inputs.
    pub blend_color: [RawMethodValue; 4],
    /// B197 SET_LOGIC_OP enable/op state at methods 0x19C4 and 0x19C8.
    /// Appended to preserve offsets of previously published render-state fields.
    pub logic_op: RawLogicOpState,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellRenderStateCaptureState {
    pub subchannels: [MaxwellRenderStateSnapshot; 8],
    pub write_count: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellRenderStateCaptureReport {
    pub ok: u32,
    pub reserved: u32,
    pub writes: u64,
    pub class_bindings: u64,
    pub recognized_render_writes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum CaptureError {
    InvalidPointer = -1,
    InvalidMethodWrite = -2,
    WriteCountOverflow = -3,
    WriteLimitExceeded = -4,
}

fn assign(field: &mut RawMethodValue, value: u32) {
    field.raw = value;
    field.valid = 1;
}

fn capture_method(state: &mut MaxwellRenderStateSnapshot, method: u16, value: u32) -> bool {
    // Eight color-target groups, each 0x40 bytes.
    if (0x0800..0x0a00).contains(&method) {
        let relative = usize::from(method - 0x0800);
        let index = relative / 0x40;
        let slot = relative % 0x40;
        let Some(target) = state.color_targets.get_mut(index) else {
            return false;
        };
        let field = match slot {
            0x00 => &mut target.address_upper,
            0x04 => &mut target.address_lower,
            0x08 => &mut target.width,
            0x0c => &mut target.height,
            0x10 => &mut target.format,
            0x14 => &mut target.memory_layout,
            0x18 => &mut target.third_dimension,
            0x1c => &mut target.array_pitch,
            0x20 => &mut target.layer_offset,
            _ => return false,
        };
        assign(field, value);
        return true;
    }

    // Sixteen viewport transform groups, each 0x20 bytes.
    if (0x0a00..0x0c00).contains(&method) {
        let relative = usize::from(method - 0x0a00);
        let index = relative / 0x20;
        let slot = relative % 0x20;
        let Some(viewport) = state.viewport_transforms.get_mut(index) else {
            return false;
        };
        let field = match slot {
            0x00 => &mut viewport.scale_x,
            0x04 => &mut viewport.scale_y,
            0x08 => &mut viewport.scale_z,
            0x0c => &mut viewport.offset_x,
            0x10 => &mut viewport.offset_y,
            0x14 => &mut viewport.offset_z,
            0x18 => &mut viewport.coordinate_swizzle,
            0x1c => &mut viewport.snap_grid_precision,
            _ => return false,
        };
        assign(field, value);
        return true;
    }

    // Viewport clip boxes are separate from viewport transforms.
    if (0x0c00..0x0d00).contains(&method) {
        let relative = usize::from(method - 0x0c00);
        let index = relative / 0x10;
        let slot = relative % 0x10;
        let Some(clip) = state.viewport_clips.get_mut(index) else {
            return false;
        };
        let field = match slot {
            0x00 => &mut clip.horizontal,
            0x04 => &mut clip.vertical,
            0x08 => &mut clip.min_z,
            0x0c => &mut clip.max_z,
            _ => return false,
        };
        assign(field, value);
        return true;
    }

    // Window clip is a two-method bank with a 0x08-byte stride.
    if (0x0d00..0x0d40).contains(&method) {
        let relative = usize::from(method - 0x0d00);
        let index = relative / 0x08;
        let slot = relative % 0x08;
        let Some(clip) = state.window_clips.get_mut(index) else {
            return false;
        };
        let field = match slot {
            0x00 => &mut clip.horizontal,
            0x04 => &mut clip.vertical,
            _ => return false,
        };
        assign(field, value);
        return true;
    }

    // Scissor methods remain separate from viewport/window clipping.
    if (0x0e00..0x0f00).contains(&method) {
        let relative = usize::from(method - 0x0e00);
        let index = relative / 0x10;
        let slot = relative % 0x10;
        let Some(scissor) = state.scissors.get_mut(index) else {
            return false;
        };
        let field = match slot {
            0x00 => &mut scissor.enable,
            0x04 => &mut scissor.horizontal,
            0x08 => &mut scissor.vertical,
            _ => return false,
        };
        assign(field, value);
        return true;
    }

    // Eight per-target blend-enable methods, one word per render target.
    if (0x1360..0x1380).contains(&method) {
        let index = usize::from(method - 0x1360) / 4;
        let Some(target) = state.blend_targets.get_mut(index) else {
            return false;
        };
        assign(&mut target.enable, value);
        return true;
    }

    // Eight per-target component write masks, R/G/B/A at bits 0/4/8/12.
    if (0x1a00..0x1a20).contains(&method) {
        let index = usize::from(method - 0x1a00) / 4;
        let Some(mask) = state.color_write_masks.get_mut(index) else {
            return false;
        };
        assign(mask, value);
        return true;
    }

    // Eight per-target blend-state groups, each 0x20 bytes:
    // separate-alpha, color op/src/dst, alpha op/src/dst.
    if (0x1e00..0x1f00).contains(&method) {
        let relative = usize::from(method - 0x1e00);
        let index = relative / 0x20;
        let slot = relative % 0x20;
        let Some(target) = state.blend_targets.get_mut(index) else {
            return false;
        };
        let field = match slot {
            0x00 => &mut target.separate_alpha,
            0x04 => &mut target.color_operation,
            0x08 => &mut target.color_source_factor,
            0x0c => &mut target.color_destination_factor,
            0x10 => &mut target.alpha_operation,
            0x14 => &mut target.alpha_source_factor,
            0x18 => &mut target.alpha_destination_factor,
            _ => return false,
        };
        assign(field, value);
        return true;
    }

    // B197 BLEND_COLOR is four IEEE-754 float words (R/G/B/A).
    if (0x131c..=0x1328).contains(&method) && (method - 0x131c) % 4 == 0 {
        let index = usize::from(method - 0x131c) / 4;
        let Some(component) = state.blend_color.get_mut(index) else {
            return false;
        };
        assign(component, value);
        return true;
    }

    if method == 0x19c4 {
        assign(&mut state.logic_op.enable, value);
        return true;
    }
    if method == 0x19c8 {
        assign(&mut state.logic_op.operation, value);
        return true;
    }

    if method == 0x12e4 {
        assign(&mut state.blend_state_per_target, value);
        return true;
    }

    // Shared/global B197 blend bank. 0x1354 is SET_GLOBAL_COLOR_KEY, not a
    // blend factor; the global alpha destination coefficient is at 0x1358.
    let global_blend_field = match method {
        0x133c => Some(&mut state.global_blend.separate_alpha),
        0x1340 => Some(&mut state.global_blend.color_operation),
        0x1344 => Some(&mut state.global_blend.color_source_factor),
        0x1348 => Some(&mut state.global_blend.color_destination_factor),
        0x134c => Some(&mut state.global_blend.alpha_operation),
        0x1350 => Some(&mut state.global_blend.alpha_source_factor),
        0x1358 => Some(&mut state.global_blend.alpha_destination_factor),
        _ => None,
    };
    if let Some(field) = global_blend_field {
        assign(field, value);
        return true;
    }

    let pool_field = match method {
        0x155c => Some(&mut state.texture_sampler_pool.address_upper),
        0x1560 => Some(&mut state.texture_sampler_pool.address_lower),
        0x1564 => Some(&mut state.texture_sampler_pool.maximum_index),
        0x1574 => Some(&mut state.texture_header_pool.address_upper),
        0x1578 => Some(&mut state.texture_header_pool.address_lower),
        0x157c => Some(&mut state.texture_header_pool.maximum_index),
        _ => None,
    };
    if let Some(field) = pool_field {
        assign(field, value);
        return true;
    }

    let field = match method {
        0x0d7c => &mut state.viewport_z_clip,
        0x1924 => &mut state.viewport_pixel,
        0x192c => &mut state.viewport_scale_offset,
        0x193c => &mut state.viewport_clip_control,
        _ => return false,
    };
    assign(field, value);
    true
}

pub(crate) fn apply_one(
    state: &mut MaxwellRenderStateCaptureState,
    write: MaxwellMethodWrite,
) -> Result<MaxwellRenderStateCaptureReport, CaptureError> {
    if usize::from(write.subchannel) >= state.subchannels.len()
        || write.method > 0x7ffc
        || write.method & 3 != 0
    {
        return Err(CaptureError::InvalidMethodWrite);
    }
    if state.write_count == u64::MAX {
        return Err(CaptureError::WriteCountOverflow);
    }

    let subchannel = &mut state.subchannels[usize::from(write.subchannel)];
    let mut report = MaxwellRenderStateCaptureReport {
        writes: 1,
        ..MaxwellRenderStateCaptureReport::default()
    };
    if write.method == 0 {
        subchannel.object_class = (write.value & 0xffff) as u16;
        report.class_bindings = 1;
    } else if subchannel.object_class == MAXWELL_B197_CLASS_ID
        && capture_method(subchannel, write.method, write.value)
    {
        report.recognized_render_writes = 1;
    }
    state.write_count += 1;
    report.ok = 1;
    Ok(report)
}

fn add_report(
    target: &mut MaxwellRenderStateCaptureReport,
    next: MaxwellRenderStateCaptureReport,
) {
    target.writes += next.writes;
    target.class_bindings += next.class_bindings;
    target.recognized_render_writes += next.recognized_render_writes;
}

pub(crate) fn apply_batch(
    state: &mut MaxwellRenderStateCaptureState,
    writes: &[MaxwellMethodWrite],
    max_writes: usize,
) -> Result<MaxwellRenderStateCaptureReport, (CaptureError, MaxwellRenderStateCaptureReport)> {
    let mut report = MaxwellRenderStateCaptureReport::default();
    if writes.len() > max_writes || writes.len() > MAX_RENDER_STATE_WRITES {
        return Err((CaptureError::WriteLimitExceeded, report));
    }

    let mut candidate = *state;
    for &write in writes {
        match apply_one(&mut candidate, write) {
            Ok(one) => add_report(&mut report, one),
            Err(error) => return Err((error, report)),
        }
    }
    *state = candidate;
    report.ok = 1;
    Ok(report)
}

/// Applies one decoded method write to the Rust-owned capture state.
///
/// # Safety
/// The state, write and output pointers must be non-null, aligned and valid for
/// the duration of this call. Their memory ranges must not overlap.
pub unsafe fn peanuts_maxwell_render_state_apply_write(
    state: *mut MaxwellRenderStateCaptureState,
    write: *const MaxwellMethodWrite,
    output: *mut MaxwellRenderStateCaptureReport,
) -> i32 {
    if state.is_null() || write.is_null() || output.is_null() {
        return CaptureError::InvalidPointer as i32;
    }
    let state = unsafe { &mut *state };
    let write = unsafe { *write };
    let output = unsafe { &mut *output };
    *output = MaxwellRenderStateCaptureReport::default();
    match apply_one(state, write) {
        Ok(report) => {
            *output = report;
            0
        }
        Err(error) => error as i32,
    }
}

/// Applies a complete batch transactionally; on failure the original state
/// remains unchanged and the report includes the valid prefix counters.
///
/// # Safety
/// State and output must be non-null, aligned and valid. For non-zero
/// write_count, writes must reference a readable, aligned array. All ranges
/// must be disjoint and remain valid for the duration of the call.
pub unsafe fn peanuts_maxwell_render_state_apply_batch(
    state: *mut MaxwellRenderStateCaptureState,
    writes: *const MaxwellMethodWrite,
    write_count: usize,
    max_writes: usize,
    output: *mut MaxwellRenderStateCaptureReport,
) -> i32 {
    if state.is_null() || output.is_null() || (write_count != 0 && writes.is_null()) {
        return CaptureError::InvalidPointer as i32;
    }
    if write_count > MAX_RENDER_STATE_WRITES {
        return CaptureError::WriteLimitExceeded as i32;
    }

    let state = unsafe { &mut *state };
    let output = unsafe { &mut *output };
    *output = MaxwellRenderStateCaptureReport::default();

    let writes = if write_count == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(writes, write_count) }
    };
    match apply_batch(state, writes, max_writes) {
        Ok(report) => {
            *output = report;
            0
        }
        Err((error, report)) => {
            *output = report;
            error as i32
        }
    }
}

/// Clears all subchannel state and the write counter.
///
/// # Safety
/// state must be non-null, aligned and valid for one writable state object.
pub unsafe fn peanuts_maxwell_render_state_clear(
    state: *mut MaxwellRenderStateCaptureState,
) -> i32 {
    if state.is_null() {
        return CaptureError::InvalidPointer as i32;
    }
    unsafe { *state = MaxwellRenderStateCaptureState::default(); }
    0
}

pub fn abi_self_check() -> bool {
    let mut state = MaxwellRenderStateCaptureState::default();
    let class = MaxwellMethodWrite {
        subchannel: 0,
        method: 0,
        value: u32::from(MAXWELL_B197_CLASS_ID),
    };
    let color = MaxwellMethodWrite {
        subchannel: 0,
        method: 0x0808,
        value: 0x7fc0_1234,
    };
    let logic_enable = MaxwellMethodWrite {
        subchannel: 0,
        method: 0x19c4,
        value: 1,
    };
    let logic_operation = MaxwellMethodWrite {
        subchannel: 0,
        method: 0x19c8,
        value: 0x1506,
    };
    apply_one(&mut state, class).is_ok()
        && apply_one(&mut state, color).is_ok()
        && apply_one(&mut state, logic_enable).is_ok()
        && apply_one(&mut state, logic_operation).is_ok()
        && state.write_count == 4
        && state.subchannels[0].color_targets[0].width
            == RawMethodValue { raw: 0x7fc0_1234, valid: 1 }
        && state.subchannels[0].logic_op.enable == RawMethodValue { raw: 1, valid: 1 }
        && state.subchannels[0].logic_op.operation == RawMethodValue { raw: 0x1506, valid: 1 }
        && core::mem::size_of::<RawMethodValue>() == 8
        && core::mem::offset_of!(MaxwellRenderStateSnapshot, color_targets) == 4
        && core::mem::size_of::<RawBlendTargetState>() == 64
        && core::mem::size_of::<RawGlobalBlendState>() == 56
        && core::mem::offset_of!(MaxwellRenderStateSnapshot, blend_targets) == 580
        && core::mem::offset_of!(MaxwellRenderStateSnapshot, global_blend) == 3292
        && core::mem::offset_of!(MaxwellRenderStateSnapshot, blend_color) == 3348
        && core::mem::offset_of!(MaxwellRenderStateSnapshot, logic_op) == 3380
        && core::mem::size_of::<RawLogicOpState>() == 16
        && core::mem::size_of::<MaxwellRenderStateSnapshot>() == 3396
        && core::mem::offset_of!(MaxwellRenderStateCaptureState, write_count) == 27_168
        && core::mem::size_of::<MaxwellRenderStateCaptureState>() == 27_176
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(subchannel: u8, method: u16, value: u32) -> MaxwellMethodWrite {
        MaxwellMethodWrite { subchannel, method, value }
    }

    fn bind_class(state: &mut MaxwellRenderStateCaptureState, subchannel: u8) {
        apply_one(
            state,
            write(subchannel, 0, u32::from(MAXWELL_B197_CLASS_ID)),
        )
        .unwrap();
    }

    #[test]
    fn captures_color_target_raw_values_without_interpretation() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 2);
        let raw = 0xff80_1234;
        let report = apply_one(&mut state, write(2, 0x0810, raw)).unwrap();
        let target = state.subchannels[2].color_targets[0];
        assert_eq!(report.recognized_render_writes, 1);
        assert_eq!(target.format, RawMethodValue { raw, valid: 1 });
        assert_eq!(target.width.valid, 0);
    }

    #[test]
    fn captures_all_supported_banks_and_special_registers() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 0);
        let writes = [
            write(0, 0x0840, 0x11),
            write(0, 0x0a1c, 0x22),
            write(0, 0x0c3c, 0x33),
            write(0, 0x0d24, 0x44),
            write(0, 0x0e58, 0x55),
            write(0, 0x0d7c, 0x66),
            write(0, 0x1924, 0x77),
            write(0, 0x192c, 0x88),
            write(0, 0x193c, 0x99),
        ];
        for item in writes {
            assert_eq!(apply_one(&mut state, item).unwrap().recognized_render_writes, 1);
        }
        let snapshot = state.subchannels[0];
        assert_eq!(snapshot.color_targets[1].address_upper.raw, 0x11);
        assert_eq!(snapshot.viewport_transforms[0].snap_grid_precision.raw, 0x22);
        assert_eq!(snapshot.viewport_clips[3].max_z.raw, 0x33);
        assert_eq!(snapshot.window_clips[4].vertical.raw, 0x44);
        assert_eq!(snapshot.scissors[5].vertical.raw, 0x55);
        assert_eq!(snapshot.viewport_z_clip.raw, 0x66);
        assert_eq!(snapshot.viewport_pixel.raw, 0x77);
        assert_eq!(snapshot.viewport_scale_offset.raw, 0x88);
        assert_eq!(snapshot.viewport_clip_control.raw, 0x99);
    }


    #[test]
    fn captures_b197_blend_enable_and_per_target_factor_operation_banks() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 0);
        let writes = [
            write(0, 0x136c, 1),
            write(0, 0x12e4, 1),
            write(0, 0x1a0c, 0x1111),
            write(0, 0x1e60, 1),
            write(0, 0x1e64, 0x8006),
            write(0, 0x1e68, 0x4302),
            write(0, 0x1e6c, 0x4001),
            write(0, 0x1e70, 0x8006),
            write(0, 0x1e74, 0x4302),
            write(0, 0x1e78, 0x4001),
        ];
        for item in writes {
            assert_eq!(apply_one(&mut state, item).unwrap().recognized_render_writes, 1);
        }
        let target = state.subchannels[0].blend_targets[3];
        assert_eq!(target.enable, RawMethodValue { raw: 1, valid: 1 });
        assert_eq!(target.separate_alpha, RawMethodValue { raw: 1, valid: 1 });
        assert_eq!(target.color_operation, RawMethodValue { raw: 0x8006, valid: 1 });
        assert_eq!(target.color_source_factor, RawMethodValue { raw: 0x4302, valid: 1 });
        assert_eq!(target.color_destination_factor, RawMethodValue { raw: 0x4001, valid: 1 });
        assert_eq!(target.alpha_operation, RawMethodValue { raw: 0x8006, valid: 1 });
        assert_eq!(target.alpha_source_factor, RawMethodValue { raw: 0x4302, valid: 1 });
        assert_eq!(target.alpha_destination_factor, RawMethodValue { raw: 0x4001, valid: 1 });
        assert_eq!(state.subchannels[0].blend_targets[0].enable.valid, 0);
        assert_eq!(
            state.subchannels[0].blend_state_per_target,
            RawMethodValue { raw: 1, valid: 1 },
        );
        assert_eq!(
            state.subchannels[0].color_write_masks[3],
            RawMethodValue { raw: 0x1111, valid: 1 },
        );
    }

    #[test]
    fn captures_b197_standard_blend_color_rgba_float_words() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 0);
        let values = [0.125_f32, 0.25_f32, 0.5_f32, 0.75_f32];
        let writes = [
            write(0, 0x131c, values[0].to_bits()),
            write(0, 0x1320, values[1].to_bits()),
            write(0, 0x1324, values[2].to_bits()),
            write(0, 0x1328, values[3].to_bits()),
        ];
        for item in writes {
            assert_eq!(apply_one(&mut state, item).unwrap().recognized_render_writes, 1);
        }
        for (index, value) in values.iter().enumerate() {
            assert_eq!(
                state.subchannels[0].blend_color[index],
                RawMethodValue { raw: value.to_bits(), valid: 1 },
            );
        }
    }

    #[test]
    fn captures_b197_shared_global_blend_equations_and_factors() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 1);
        let writes = [
            write(1, 0x133c, 1),
            write(1, 0x1340, 0x800a),
            write(1, 0x1344, 0x4302),
            write(1, 0x1348, 0x4303),
            write(1, 0x134c, 0x8008),
            write(1, 0x1350, 0x4001),
            write(1, 0x1354, 0xdead_beef), // Global color key, not a blend factor.
            write(1, 0x1358, 0x4000),
            write(1, 0x12e4, 0),
            write(1, 0x1360, 1),
        ];
        for item in writes {
            let report = apply_one(&mut state, item).unwrap();
            if item.method != 0x1354 {
                assert_eq!(report.recognized_render_writes, 1);
            }
        }
        let snapshot = state.subchannels[1];
        assert_eq!(snapshot.blend_state_per_target, RawMethodValue { raw: 0, valid: 1 });
        assert_eq!(snapshot.blend_targets[0].enable, RawMethodValue { raw: 1, valid: 1 });
        assert_eq!(snapshot.global_blend.separate_alpha, RawMethodValue { raw: 1, valid: 1 });
        assert_eq!(snapshot.global_blend.color_operation, RawMethodValue { raw: 0x800a, valid: 1 });
        assert_eq!(snapshot.global_blend.color_source_factor, RawMethodValue { raw: 0x4302, valid: 1 });
        assert_eq!(snapshot.global_blend.color_destination_factor, RawMethodValue { raw: 0x4303, valid: 1 });
        assert_eq!(snapshot.global_blend.alpha_operation, RawMethodValue { raw: 0x8008, valid: 1 });
        assert_eq!(snapshot.global_blend.alpha_source_factor, RawMethodValue { raw: 0x4001, valid: 1 });
        assert_eq!(snapshot.global_blend.alpha_destination_factor, RawMethodValue { raw: 0x4000, valid: 1 });
    }

    #[test]
    fn captures_b197_texture_header_and_sampler_pool_registers() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 3);
        let writes = [
            write(3, 0x155c, 0x12),
            write(3, 0x1560, 0x3456_7890),
            write(3, 0x1564, 0x000a_bcde),
            write(3, 0x1574, 0x34),
            write(3, 0x1578, 0x5678_9abc),
            write(3, 0x157c, 0x002a_bcde),
        ];
        for item in writes {
            assert_eq!(apply_one(&mut state, item).unwrap().recognized_render_writes, 1);
        }
        let snapshot = state.subchannels[3];
        assert_eq!(snapshot.texture_sampler_pool.address_upper.raw, 0x12);
        assert_eq!(snapshot.texture_sampler_pool.address_lower.raw, 0x3456_7890);
        assert_eq!(snapshot.texture_sampler_pool.maximum_index.raw, 0x000a_bcde);
        assert_eq!(snapshot.texture_header_pool.address_upper.raw, 0x34);
        assert_eq!(snapshot.texture_header_pool.address_lower.raw, 0x5678_9abc);
        assert_eq!(snapshot.texture_header_pool.maximum_index.raw, 0x002a_bcde);
        assert_eq!(snapshot.texture_header_pool.address_upper.valid, 1);
        assert_eq!(snapshot.texture_sampler_pool.maximum_index.valid, 1);
    }

    #[test]
    fn does_not_capture_render_methods_for_non_b197_classes() {
        let mut state = MaxwellRenderStateCaptureState::default();
        apply_one(&mut state, write(0, 0, 0x1234)).unwrap();
        let report = apply_one(&mut state, write(0, 0x0808, 0x1234_5678)).unwrap();
        assert_eq!(report.class_bindings, 0);
        assert_eq!(report.recognized_render_writes, 0);
        assert_eq!(state.subchannels[0].color_targets[0].width.valid, 0);
    }

    #[test]
    fn reserved_method_gaps_remain_unrecognized() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 0);
        for method in [0x0824, 0x0e0c, 0x0f00] {
            let report = apply_one(&mut state, write(0, method, 0xdead_beef)).unwrap();
            assert_eq!(report.recognized_render_writes, 0);
        }
        assert_eq!(state.subchannels[0].color_targets[0].layer_offset.valid, 0);
        assert_eq!(state.subchannels[0].scissors[0].enable.valid, 0);
    }

    #[test]
    fn invalid_methods_do_not_mutate_state_or_increment_write_count() {
        let mut state = MaxwellRenderStateCaptureState::default();
        for item in [write(8, 0, 0xb197), write(0, 0x8000, 1), write(0, 3, 1)] {
            assert_eq!(apply_one(&mut state, item), Err(CaptureError::InvalidMethodWrite));
            assert_eq!(state.write_count, 0);
        }
    }

    #[test]
    fn batch_failure_is_transactional_but_reports_valid_prefix_counters() {
        let mut state = MaxwellRenderStateCaptureState::default();
        let writes = [
            write(0, 0, 0xb197),
            write(0, 0x0808, 0x55),
            write(8, 0x0808, 1),
        ];
        let failure = apply_batch(&mut state, &writes, 10).unwrap_err();
        assert_eq!(failure.0, CaptureError::InvalidMethodWrite);
        assert_eq!(failure.1.writes, 2);
        assert_eq!(state.write_count, 0);
        assert_eq!(state.subchannels[0].object_class, 0);
        assert_eq!(state.subchannels[0].color_targets[0].width.valid, 0);
    }

    #[test]
    fn batch_limit_and_counter_overflow_are_rejected() {
        let mut state = MaxwellRenderStateCaptureState::default();
        let writes = [write(0, 0, 0xb197), write(0, 0x0808, 1)];
        assert_eq!(
            apply_batch(&mut state, &writes, 1).unwrap_err().0,
            CaptureError::WriteLimitExceeded
        );
        state.write_count = u64::MAX;
        assert_eq!(
            apply_one(&mut state, write(0, 0, 0xb197)),
            Err(CaptureError::WriteCountOverflow)
        );
    }

    #[test]
    fn subchannels_keep_independent_raw_state() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 1);
        bind_class(&mut state, 2);
        apply_one(&mut state, write(1, 0x0808, 0x111)).unwrap();
        apply_one(&mut state, write(2, 0x0808, 0x222)).unwrap();
        assert_eq!(state.subchannels[1].color_targets[0].width.raw, 0x111);
        assert_eq!(state.subchannels[2].color_targets[0].width.raw, 0x222);
    }

    #[test]
    fn ffi_batch_success_preserves_raw_values_and_report_counts() {
        let mut state = MaxwellRenderStateCaptureState::default();
        let writes = [
            write(0, 0, u32::from(MAXWELL_B197_CLASS_ID)),
            write(0, 0x0810, 0xff80_1234),
            write(0, 0x0a1c, 0x7fc0_5678),
        ];
        let mut report = MaxwellRenderStateCaptureReport::default();
        let status = unsafe {
            peanuts_maxwell_render_state_apply_batch(
                &mut state,
                writes.as_ptr(),
                writes.len(),
                16,
                &mut report,
            )
        };

        assert_eq!(status, 0);
        assert_eq!(report.ok, 1);
        assert_eq!(report.writes, 3);
        assert_eq!(report.class_bindings, 1);
        assert_eq!(report.recognized_render_writes, 2);
        assert_eq!(state.write_count, 3);
        assert_eq!(
            state.subchannels[0].color_targets[0].format,
            RawMethodValue { raw: 0xff80_1234, valid: 1 }
        );
        assert_eq!(
            state.subchannels[0].viewport_transforms[0].snap_grid_precision,
            RawMethodValue { raw: 0x7fc0_5678, valid: 1 }
        );
    }

    #[test]
    fn ffi_batch_failure_rolls_back_state_and_returns_prefix_report() {
        let mut state = MaxwellRenderStateCaptureState::default();
        let writes = [
            write(0, 0, u32::from(MAXWELL_B197_CLASS_ID)),
            write(0, 0x0808, 0x1234),
            write(8, 0x0808, 0x5678),
        ];
        let before = state;
        let mut report = MaxwellRenderStateCaptureReport::default();
        let status = unsafe {
            peanuts_maxwell_render_state_apply_batch(
                &mut state,
                writes.as_ptr(),
                writes.len(),
                16,
                &mut report,
            )
        };

        assert_eq!(status, CaptureError::InvalidMethodWrite as i32);
        assert_eq!(report.ok, 0);
        assert_eq!(report.writes, 2);
        assert_eq!(report.class_bindings, 1);
        assert_eq!(report.recognized_render_writes, 1);
        assert_eq!(state, before);
    }

    #[test]
    fn ffi_single_write_and_clear_use_the_same_c_layout_state() {
        let mut state = MaxwellRenderStateCaptureState::default();
        let mut report = MaxwellRenderStateCaptureReport::default();
        let class = write(3, 0, u32::from(MAXWELL_B197_CLASS_ID));
        let status = unsafe {
            peanuts_maxwell_render_state_apply_write(&mut state, &class, &mut report)
        };
        assert_eq!(status, 0);
        assert_eq!(report.class_bindings, 1);
        assert_eq!(state.subchannels[3].object_class, MAXWELL_B197_CLASS_ID);

        assert_eq!(unsafe { peanuts_maxwell_render_state_clear(&mut state) }, 0);
        assert_eq!(state, MaxwellRenderStateCaptureState::default());
    }

    #[test]
    fn captures_b197_logic_op_enable_and_operation_registers() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 0);
        let writes = [
            write(0, 0x19c4, 1),
            write(0, 0x19c8, 0x1506),
        ];
        for item in writes {
            assert_eq!(apply_one(&mut state, item).unwrap().recognized_render_writes, 1);
        }
        assert_eq!(
            state.subchannels[0].logic_op,
            RawLogicOpState {
                enable: RawMethodValue { raw: 1, valid: 1 },
                operation: RawMethodValue { raw: 0x1506, valid: 1 },
            },
        );
    }

    #[test]
    fn abi_layout_matches_cpp_storage_contract() {
        assert_eq!(core::mem::size_of::<RawMethodValue>(), 8);
        assert_eq!(core::mem::size_of::<RawColorTargetState>(), 72);
        assert_eq!(core::mem::size_of::<RawViewportTransformState>(), 64);
        assert_eq!(core::mem::size_of::<RawViewportClipState>(), 32);
        assert_eq!(core::mem::size_of::<RawWindowClipState>(), 16);
        assert_eq!(core::mem::size_of::<RawScissorState>(), 24);
        assert_eq!(core::mem::size_of::<RawBlendTargetState>(), 64);
        assert_eq!(core::mem::size_of::<RawGlobalBlendState>(), 56);
        assert_eq!(core::mem::size_of::<RawLogicOpState>(), 16);
        assert_eq!(core::mem::size_of::<MaxwellRenderStateSnapshot>(), 3396);
        assert_eq!(core::mem::offset_of!(MaxwellRenderStateSnapshot, color_targets), 4);
        assert_eq!(core::mem::offset_of!(MaxwellRenderStateSnapshot, blend_targets), 580);
        assert_eq!(core::mem::offset_of!(MaxwellRenderStateSnapshot, global_blend), 3292);
        assert_eq!(core::mem::offset_of!(MaxwellRenderStateSnapshot, blend_color), 3348);
        assert_eq!(core::mem::offset_of!(MaxwellRenderStateSnapshot, logic_op), 3380);
        assert_eq!(core::mem::size_of::<MaxwellRenderStateCaptureState>(), 27176);
        assert_eq!(
            core::mem::offset_of!(MaxwellRenderStateCaptureState, write_count),
            27_168
        );
        assert!(abi_self_check());
    }
}
