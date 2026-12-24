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
pub struct RawDepthTargetState {
    pub address_upper: RawMethodValue,
    pub address_lower: RawMethodValue,
    pub format: RawMethodValue,
    pub block_size: RawMethodValue,
    pub array_pitch: RawMethodValue,
    pub read_only: RawMethodValue,
    pub depth_test_enable: RawMethodValue,
    pub depth_write_enable: RawMethodValue,
    pub depth_func: RawMethodValue,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawStencilFaceState {
    pub fail_op: RawMethodValue,
    pub depth_fail_op: RawMethodValue,
    pub pass_op: RawMethodValue,
    pub compare_func: RawMethodValue,
    pub reference: RawMethodValue,
    pub compare_mask: RawMethodValue,
    pub write_mask: RawMethodValue,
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
}

/// Rust-only Zeta/stencil sidecar. Kept outside MaxwellRenderStateSnapshot so
/// the existing C ABI storage size and offsets remain unchanged.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellRenderTargetState {
    pub depth_target: RawDepthTargetState,
    pub stencil_test_enable: RawMethodValue,
    pub two_sided_stencil_enable: RawMethodValue,
    pub front_stencil: RawStencilFaceState,
    pub back_stencil: RawStencilFaceState,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellRenderTargetCaptureState {
    pub subchannels: [MaxwellRenderTargetState; 8],
    pub write_count: u64,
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

/// Captures B197 Zeta and stencil methods in a Rust-only sidecar while keeping
/// the stable C render-state ABI unchanged.
pub(crate) fn apply_target_one(
    state: &mut MaxwellRenderTargetCaptureState,
    write: MaxwellMethodWrite,
    object_class: u16,
) -> Result<bool, CaptureError> {
    if usize::from(write.subchannel) >= state.subchannels.len()
        || write.method > 0x7ffc
        || write.method & 3 != 0 {
        return Err(CaptureError::InvalidMethodWrite);
    }
    if state.write_count == u64::MAX { return Err(CaptureError::WriteCountOverflow); }
    state.write_count += 1;
    if object_class != MAXWELL_B197_CLASS_ID { return Ok(false); }
    let target = &mut state.subchannels[usize::from(write.subchannel)];
    let field = match write.method {
        0x07f8 => Some(&mut target.depth_target.read_only),
        0x0fe0 => Some(&mut target.depth_target.address_upper),
        0x0fe4 => Some(&mut target.depth_target.address_lower),
        0x0fe8 => Some(&mut target.depth_target.format),
        0x0fec => Some(&mut target.depth_target.block_size),
        0x0ff0 => Some(&mut target.depth_target.array_pitch),
        0x12cc => Some(&mut target.depth_target.depth_test_enable),
        0x12e8 => Some(&mut target.depth_target.depth_write_enable),
        0x130c => Some(&mut target.depth_target.depth_func),
        0x0f54 => Some(&mut target.back_stencil.reference),
        0x0f58 => Some(&mut target.back_stencil.write_mask),
        0x0f5c => Some(&mut target.back_stencil.compare_mask),
        0x1380 => Some(&mut target.stencil_test_enable),
        0x1384 => Some(&mut target.front_stencil.fail_op),
        0x1388 => Some(&mut target.front_stencil.depth_fail_op),
        0x138c => Some(&mut target.front_stencil.pass_op),
        0x1390 => Some(&mut target.front_stencil.compare_func),
        0x1394 => Some(&mut target.front_stencil.reference),
        0x1398 => Some(&mut target.front_stencil.compare_mask),
        0x139c => Some(&mut target.front_stencil.write_mask),
        0x1594 => Some(&mut target.two_sided_stencil_enable),
        0x1598 => Some(&mut target.back_stencil.fail_op),
        0x159c => Some(&mut target.back_stencil.depth_fail_op),
        0x15a0 => Some(&mut target.back_stencil.pass_op),
        0x15a4 => Some(&mut target.back_stencil.compare_func),
        _ => None,
    };
    if let Some(field) = field { assign(field, write.value); return Ok(true); }
    Ok(false)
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_maxwell_render_state_apply_write(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_maxwell_render_state_apply_batch(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_maxwell_render_state_clear(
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
        && core::mem::size_of::<MaxwellRenderStateSnapshot>() == 2660
        && core::mem::offset_of!(MaxwellRenderStateCaptureState, write_count) == 21_280
        && core::mem::size_of::<MaxwellRenderStateCaptureState>() == 21_288
}

#[cfg(test)]
mod tests {
    #[test]
    fn captures_front_and_back_stencil_state_with_independent_masks() {
        let mut state = MaxwellRenderTargetCaptureState::default();
        let class = MAXWELL_B197_CLASS_ID;
        for (method, value) in [
            (0x1380, 1), (0x1384, 0x1e00), (0x1388, 0x1e02),
            (0x138c, 0x1e01), (0x1390, 0x0202), (0x1394, 7),
            (0x1398, 0xff), (0x139c, 0x7f), (0x0f54, 9),
            (0x0f58, 0x3f), (0x0f5c, 0x1f), (0x1594, 1),
            (0x1598, 0), (0x159c, 4), (0x15a0, 1), (0x15a4, 0x0203),
        ] {
            assert!(apply_target_one(&mut state, MaxwellMethodWrite {
                subchannel: 0, method, value,
            }, class).unwrap());
        }
        let target = state.subchannels[0];
        assert_eq!(target.stencil_test_enable.raw, 1);
        assert_eq!(target.two_sided_stencil_enable.raw, 1);
        assert_eq!(target.front_stencil.fail_op.raw, 0x1e00);
        assert_eq!(target.front_stencil.reference.raw, 7);
        assert_eq!(target.front_stencil.write_mask.raw, 0x7f);
        assert_eq!(target.back_stencil.fail_op.raw, 0);
        assert_eq!(target.back_stencil.compare_func.raw, 0x0203);
        assert_eq!(target.back_stencil.reference.raw, 9);
        assert_eq!(target.back_stencil.write_mask.raw, 0x3f);
    }

    #[test]
    fn captures_zeta_address_format_layout_and_depth_controls() {
        let mut state = MaxwellRenderTargetCaptureState::default();
        let class = MAXWELL_B197_CLASS_ID;
        for (method, value) in [
            (0x0fe0, 0x12), (0x0fe4, 0x3456_7000), (0x0fe8, 0x14),
            (0x0fec, 0x20), (0x0ff0, 0x4000), (0x07f8, 0x11),
            (0x12cc, 1), (0x12e8, 1), (0x130c, 0x0203),
        ] {
            assert!(apply_target_one(&mut state, MaxwellMethodWrite {
                subchannel: 0, method, value,
            }, class).unwrap());
        }
        let z = state.subchannels[0].depth_target;
        assert_eq!(z.address_upper.raw, 0x12);
        assert_eq!(z.address_lower.raw, 0x3456_7000);
        assert_eq!(z.format.raw, 0x14);
        assert_eq!(z.block_size.raw, 0x20);
        assert_eq!(z.array_pitch.raw, 0x4000);
        assert_eq!(z.read_only.raw, 0x11);
        assert_eq!(z.depth_test_enable.raw, 1);
        assert_eq!(z.depth_write_enable.raw, 1);
        assert_eq!(z.depth_func.raw, 0x0203);
        assert_eq!(z.format.valid, 1);
    }

    #[test]
    fn captures_front_and_back_stencil_state_with_independent_masks() {
        let mut state = MaxwellRenderTargetCaptureState::default();
        let class = MAXWELL_B197_CLASS_ID;
        for (method, value) in [
            (0x1380, 1), (0x1384, 0x1e00), (0x1388, 0x1e02),
            (0x138c, 0x1e01), (0x1390, 0x0202), (0x1394, 7),
            (0x1398, 0xff), (0x139c, 0x7f), (0x0f54, 9),
            (0x0f58, 0x3f), (0x0f5c, 0x1f), (0x1594, 1),
            (0x1598, 0), (0x159c, 4), (0x15a0, 1), (0x15a4, 0x0203),
        ] {
            assert!(apply_target_one(&mut state, MaxwellMethodWrite {
                subchannel: 0, method, value,
            }, class).unwrap());
        }
        let t = state.subchannels[0];
        assert_eq!(t.stencil_test_enable.raw, 1);
        assert_eq!(t.two_sided_stencil_enable.raw, 1);
        assert_eq!(t.front_stencil.fail_op.raw, 0x1e00);
        assert_eq!(t.front_stencil.reference.raw, 7);
        assert_eq!(t.front_stencil.write_mask.raw, 0x7f);
        assert_eq!(t.back_stencil.fail_op.raw, 0);
        assert_eq!(t.back_stencil.compare_func.raw, 0x0203);
        assert_eq!(t.back_stencil.reference.raw, 9);
        assert_eq!(t.back_stencil.write_mask.raw, 0x3f);
    }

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
        assert_eq!(core::mem::size_of::<MaxwellRenderStateSnapshot>(), 2660);
        assert_eq!(core::mem::offset_of!(MaxwellRenderStateSnapshot, color_targets), 4);
        assert_eq!(core::mem::size_of::<MaxwellRenderStateCaptureState>(), 21288);
        assert_eq!(
            core::mem::offset_of!(MaxwellRenderStateCaptureState, write_count),
            21_280
        );
        assert!(abi_self_check());
    }
}
