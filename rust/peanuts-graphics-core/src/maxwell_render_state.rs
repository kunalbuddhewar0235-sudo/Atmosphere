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

/// ZETA (depth/stencil attachment) registers documented by
/// envytools/envytools rnndb/graph/gf100_3d.xml.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawDepthTargetState {
    pub address_upper: RawMethodValue,
    pub address_lower: RawMethodValue,
    pub format: RawMethodValue,
    pub block_dimensions: RawMethodValue,
    pub layer_stride: RawMethodValue,
    pub horizontal: RawMethodValue,
    pub vertical: RawMethodValue,
    pub array_mode: RawMethodValue,
    pub enable: RawMethodValue,
}

/// Fixed-function depth and front/back stencil registers. Values remain raw
/// until the renderer validates each guest enum and attachment capability.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawDepthStencilState {
    pub depth_test_enable: RawMethodValue,
    pub depth_write_enable: RawMethodValue,
    pub depth_test_function: RawMethodValue,
    pub depth_bounds_min: RawMethodValue,
    pub depth_bounds_max: RawMethodValue,
    pub stencil_enable: RawMethodValue,
    pub stencil_front_op_fail: RawMethodValue,
    pub stencil_front_op_depth_fail: RawMethodValue,
    pub stencil_front_op_depth_pass: RawMethodValue,
    pub stencil_front_function: RawMethodValue,
    pub stencil_front_reference: RawMethodValue,
    pub stencil_front_function_mask: RawMethodValue,
    pub stencil_front_write_mask: RawMethodValue,
    pub stencil_two_side_enable: RawMethodValue,
    pub stencil_back_op_fail: RawMethodValue,
    pub stencil_back_op_depth_fail: RawMethodValue,
    pub stencil_back_op_depth_pass: RawMethodValue,
    pub stencil_back_function: RawMethodValue,
    pub stencil_back_reference: RawMethodValue,
    pub stencil_back_function_mask: RawMethodValue,
    pub stencil_back_write_mask: RawMethodValue,
}

/// Blend state common to the eight Maxwell render-target slots.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawBlendState {
    pub independent: RawMethodValue,
    pub color: [RawMethodValue; 4],
    pub separate_alpha: RawMethodValue,
    pub equation_rgb: RawMethodValue,
    pub source_rgb: RawMethodValue,
    pub destination_rgb: RawMethodValue,
    pub equation_alpha: RawMethodValue,
    pub source_alpha: RawMethodValue,
    pub destination_alpha: RawMethodValue,
    pub common_enable: RawMethodValue,
    pub target_enable: [RawMethodValue; 8],
    pub color_mask_common: RawMethodValue,
}

/// Per-target IBLEND register bank (0x20-byte stride, eight targets).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawIndependentBlendState {
    pub separate_alpha: RawMethodValue,
    pub equation_rgb: RawMethodValue,
    pub source_rgb: RawMethodValue,
    pub destination_rgb: RawMethodValue,
    pub equation_alpha: RawMethodValue,
    pub source_alpha: RawMethodValue,
    pub destination_alpha: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellRenderStateSnapshot {
    pub object_class: u16,
    pub reserved: u16,
    pub color_targets: [RawColorTargetState; 8],
    pub viewport_transforms: [RawViewportTransformState; 16],
    pub viewport_clips: [RawViewportClipState; 16],
    pub window_clips: [RawWindowClipState; 8],
    pub scissors: [RawScissorState; 16],
    pub viewport_z_clip: RawMethodValue,
    pub viewport_pixel: RawMethodValue,
    pub viewport_scale_offset: RawMethodValue,
    pub viewport_clip_control: RawMethodValue,
    pub depth_target: RawDepthTargetState,
    pub depth_stencil: RawDepthStencilState,
    pub blend: RawBlendState,
    pub independent_blend: [RawIndependentBlendState; 8],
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

    // Blend constant is a four-word float register bank.
    if (0x131c..0x132c).contains(&method) {
        let index = usize::from(method - 0x131c) / 4;
        let Some(field) = state.blend.color.get_mut(index) else { return false; };
        assign(field, value);
        return true;
    }
    // Eight common blend-enable booleans.
    if (0x1360..0x1380).contains(&method) {
        let index = usize::from(method - 0x1360) / 4;
        let Some(field) = state.blend.target_enable.get_mut(index) else { return false; };
        assign(field, value);
        return true;
    }
    // Eight independent IBLEND banks, each with a 0x20-byte stride.
    if (0x1e00..0x1f00).contains(&method) {
        let relative = usize::from(method - 0x1e00);
        let index = relative / 0x20;
        let slot = relative % 0x20;
        let Some(blend) = state.independent_blend.get_mut(index) else { return false; };
        let field = match slot {
            0x00 => &mut blend.separate_alpha,
            0x04 => &mut blend.equation_rgb,
            0x08 => &mut blend.source_rgb,
            0x0c => &mut blend.destination_rgb,
            0x10 => &mut blend.equation_alpha,
            0x14 => &mut blend.source_alpha,
            0x18 => &mut blend.destination_alpha,
            _ => return false,
        };
        assign(field, value);
        return true;
    }

    // Special viewport controls.
    let field = match method {
        0x0d7c => &mut state.viewport_z_clip,
        0x1924 => &mut state.viewport_pixel,
        0x192c => &mut state.viewport_scale_offset,
        0x193c => &mut state.viewport_clip_control,
        // ZETA target address/format/layout and enable.
        0x0fe0 => &mut state.depth_target.address_upper,
        0x0fe4 => &mut state.depth_target.address_lower,
        0x0fe8 => &mut state.depth_target.format,
        0x0fec => &mut state.depth_target.block_dimensions,
        0x0ff0 => &mut state.depth_target.layer_stride,
        0x1228 => &mut state.depth_target.horizontal,
        0x122c => &mut state.depth_target.vertical,
        0x1230 => &mut state.depth_target.array_mode,
        0x1538 => &mut state.depth_target.enable,
        // Depth test and write controls.
        0x12cc => &mut state.depth_stencil.depth_test_enable,
        0x12e8 => &mut state.depth_stencil.depth_write_enable,
        0x130c => &mut state.depth_stencil.depth_test_function,
        0x0f9c => &mut state.depth_stencil.depth_bounds_min,
        0x0fa0 => &mut state.depth_stencil.depth_bounds_max,
        // Front stencil test and operations.
        0x1380 => &mut state.depth_stencil.stencil_enable,
        0x1384 => &mut state.depth_stencil.stencil_front_op_fail,
        0x1388 => &mut state.depth_stencil.stencil_front_op_depth_fail,
        0x138c => &mut state.depth_stencil.stencil_front_op_depth_pass,
        0x1390 => &mut state.depth_stencil.stencil_front_function,
        0x1394 => &mut state.depth_stencil.stencil_front_reference,
        0x1398 => &mut state.depth_stencil.stencil_front_function_mask,
        0x139c => &mut state.depth_stencil.stencil_front_write_mask,
        // Back stencil reference/masks and two-sided operation bank.
        0x0f54 => &mut state.depth_stencil.stencil_back_reference,
        0x0f58 => &mut state.depth_stencil.stencil_back_write_mask,
        0x0f5c => &mut state.depth_stencil.stencil_back_function_mask,
        0x1594 => &mut state.depth_stencil.stencil_two_side_enable,
        0x1598 => &mut state.depth_stencil.stencil_back_op_fail,
        0x159c => &mut state.depth_stencil.stencil_back_op_depth_fail,
        0x15a0 => &mut state.depth_stencil.stencil_back_op_depth_pass,
        0x15a4 => &mut state.depth_stencil.stencil_back_function,
        // Common blend registers.
        0x12e4 => &mut state.blend.independent,
        0x133c => &mut state.blend.separate_alpha,
        0x1340 => &mut state.blend.equation_rgb,
        0x1344 => &mut state.blend.source_rgb,
        0x1348 => &mut state.blend.destination_rgb,
        0x134c => &mut state.blend.equation_alpha,
        0x1350 => &mut state.blend.source_alpha,
        0x1358 => &mut state.blend.destination_alpha,
        0x135c => &mut state.blend.common_enable,
        0x0f90 => &mut state.blend.color_mask_common,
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
    apply_one(&mut state, class).is_ok()
        && apply_one(&mut state, color).is_ok()
        && state.write_count == 2
        && state.subchannels[0].color_targets[0].width
            == RawMethodValue { raw: 0x7fc0_1234, valid: 1 }
        && core::mem::size_of::<RawMethodValue>() == 8
        && core::mem::offset_of!(MaxwellRenderStateSnapshot, color_targets) == 4
        && core::mem::size_of::<MaxwellRenderStateSnapshot>() == 3524
        && core::mem::offset_of!(MaxwellRenderStateCaptureState, write_count) == 28_192
        && core::mem::size_of::<MaxwellRenderStateCaptureState>() == 28_200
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
    fn captures_zeta_target_depth_and_stencil_registers() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 0);
        let writes = [
            write(0, 0x0fe0, 0x11),
            write(0, 0x0fe4, 0x22),
            write(0, 0x0fe8, 0x33),
            write(0, 0x0fec, 0x44),
            write(0, 0x0ff0, 0x55),
            write(0, 0x1228, 640),
            write(0, 0x122c, 480),
            write(0, 0x1230, 0x1234),
            write(0, 0x1538, 1),
            write(0, 0x12cc, 1),
            write(0, 0x12e8, 1),
            write(0, 0x130c, 3),
            write(0, 0x1380, 1),
            write(0, 0x1384, 0x1e),
            write(0, 0x1388, 0x1f),
            write(0, 0x138c, 0x1a),
            write(0, 0x1390, 0x0203),
            write(0, 0x1394, 7),
            write(0, 0x1398, 0xff),
            write(0, 0x139c, 0x7f),
            write(0, 0x0f54, 8),
            write(0, 0x0f58, 0xaa),
            write(0, 0x0f5c, 0x55),
            write(0, 0x1594, 1),
            write(0, 0x1598, 0x1e),
            write(0, 0x159c, 0x1f),
            write(0, 0x15a0, 0x1a),
            write(0, 0x15a4, 0x0203),
        ];
        for item in writes {
            assert_eq!(apply_one(&mut state, item).unwrap().recognized_render_writes, 1);
        }
        let snapshot = state.subchannels[0];
        assert_eq!(snapshot.depth_target.address_upper.raw, 0x11);
        assert_eq!(snapshot.depth_target.address_lower.raw, 0x22);
        assert_eq!(snapshot.depth_target.format.raw, 0x33);
        assert_eq!(snapshot.depth_target.horizontal.raw, 640);
        assert_eq!(snapshot.depth_target.vertical.raw, 480);
        assert_eq!(snapshot.depth_target.enable.raw, 1);
        assert_eq!(snapshot.depth_stencil.depth_test_enable.raw, 1);
        assert_eq!(snapshot.depth_stencil.depth_write_enable.raw, 1);
        assert_eq!(snapshot.depth_stencil.depth_test_function.raw, 3);
        assert_eq!(snapshot.depth_stencil.stencil_front_op_fail.raw, 0x1e);
        assert_eq!(snapshot.depth_stencil.stencil_back_reference.raw, 8);
        assert_eq!(snapshot.depth_stencil.stencil_back_write_mask.raw, 0xaa);
        assert_eq!(snapshot.depth_stencil.stencil_back_function_mask.raw, 0x55);
        assert_eq!(snapshot.depth_stencil.stencil_back_function.raw, 0x0203);
    }

    #[test]
    fn captures_common_and_independent_blend_register_banks() {
        let mut state = MaxwellRenderStateCaptureState::default();
        bind_class(&mut state, 0);
        for item in [
            write(0, 0x12e4, 1),
            write(0, 0x131c, 0x3f80_0000),
            write(0, 0x1320, 0x4000_0000),
            write(0, 0x1324, 0x4040_0000),
            write(0, 0x1328, 0x4080_0000),
            write(0, 0x133c, 1),
            write(0, 0x1340, 0x8006),
            write(0, 0x1344, 1),
            write(0, 0x1348, 0),
            write(0, 0x134c, 0x8006),
            write(0, 0x1350, 1),
            write(0, 0x1358, 0),
            write(0, 0x135c, 1),
            write(0, 0x1360, 1),
            write(0, 0x137c, 0),
            write(0, 0x0f90, 1),
            write(0, 0x1e00, 1),
            write(0, 0x1e04, 0x8006),
            write(0, 0x1e08, 1),
            write(0, 0x1e0c, 0),
            write(0, 0x1e10, 0x8006),
            write(0, 0x1e14, 1),
            write(0, 0x1e18, 0),
            write(0, 0x1ee0, 0),
        ] {
            assert_eq!(apply_one(&mut state, item).unwrap().recognized_render_writes, 1);
        }

        let snapshot = state.subchannels[0];
        assert_eq!(snapshot.blend.independent.raw, 1);
        assert_eq!(snapshot.blend.color[0].raw, 0x3f80_0000);
        assert_eq!(snapshot.blend.color[3].raw, 0x4080_0000);
        assert_eq!(snapshot.blend.common_enable.raw, 1);
        assert_eq!(snapshot.blend.target_enable[0].raw, 1);
        assert_eq!(snapshot.blend.target_enable[7].raw, 0);
        assert_eq!(snapshot.blend.color_mask_common.raw, 1);
        assert_eq!(snapshot.independent_blend[0].separate_alpha.raw, 1);
        assert_eq!(snapshot.independent_blend[0].equation_rgb.raw, 0x8006);
        assert_eq!(snapshot.independent_blend[7].destination_alpha.raw, 0);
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
    fn abi_layout_matches_cpp_storage_contract() {
        assert_eq!(core::mem::size_of::<RawMethodValue>(), 8);
        assert_eq!(core::mem::size_of::<RawColorTargetState>(), 72);
        assert_eq!(core::mem::size_of::<RawViewportTransformState>(), 64);
        assert_eq!(core::mem::size_of::<RawViewportClipState>(), 32);
        assert_eq!(core::mem::size_of::<RawWindowClipState>(), 16);
        assert_eq!(core::mem::size_of::<RawScissorState>(), 24);
        assert_eq!(core::mem::size_of::<MaxwellRenderStateSnapshot>(), 3524);
        assert_eq!(core::mem::offset_of!(MaxwellRenderStateSnapshot, color_targets), 4);
        assert_eq!(core::mem::size_of::<MaxwellRenderStateCaptureState>(), 28200);
        assert_eq!(
            core::mem::offset_of!(MaxwellRenderStateCaptureState, write_count),
            28_192
        );
        assert!(abi_self_check());
    }
}
