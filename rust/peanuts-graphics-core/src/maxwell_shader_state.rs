//! Guest Maxwell B197 shader-program and constant-buffer binding capture.
//!
//! Register addresses and array layouts follow the B197 3D-engine register
//! map. This module only preserves guest state; it does not infer shader code
//! extents from the register count or fabricate shader execution semantics.
//! Program-region IOVAs are captured in the high-then-low order used by
//! Maxwell's IOVA command helpers.

pub const MAXWELL_SHADER_STAGE_SLOTS: usize = 6;
pub const MAXWELL_SHADER_CONSTANT_BUFFER_STAGES: usize = 5;
pub const MAXWELL_SHADER_CONSTANT_BUFFER_BANKS: usize = 18;
pub const MAXWELL_SHADER_CONSTANT_BUFFER_DATA_WORDS: usize = 16;

pub const APPLY_UNHANDLED: i32 = 0;
pub const APPLY_RECOGNIZED: i32 = 1;
pub const APPLY_INVALID_POINTER: i32 = -1;
pub const APPLY_INVALID_METHOD_WRITE: i32 = -2;
pub const APPLY_INVALID_ADDRESS: i32 = -3;
pub const APPLY_INVALID_STAGE_ID: i32 = -4;
pub const APPLY_INVALID_CONSTANT_BUFFER_SLOT: i32 = -5;

const SET_PROGRAM_REGION: u16 = 0x1608;
const SET_PROGRAM: u16 = 0x2000;
const SET_PROGRAM_STRIDE: u16 = 0x40;
const BIND: u16 = 0x2400;
const BIND_STRIDE: u16 = 0x20;
const CONSTBUF_SELECTOR_SIZE: u16 = 0x2380;
const CONSTBUF_SELECTOR_ADDRESS: u16 = 0x2384;
const LOAD_CONSTBUF_OFFSET: u16 = 0x238c;
const LOAD_CONSTBUF_DATA: u16 = 0x2390;
const MAX_GUEST_GPU_VA: u64 = (1u64 << 40) - 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellShaderProgramRegion {
    pub address: u64,
    pub upper_valid: bool,
    pub lower_valid: bool,
}

impl MaxwellShaderProgramRegion {
    pub const fn valid(&self) -> bool {
        self.upper_valid && self.lower_valid && self.address != 0
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellShaderStageBinding {
    pub config: u32,
    pub offset: u32,
    pub num_registers: u32,
    pub config_valid: bool,
    pub offset_valid: bool,
    pub num_registers_valid: bool,
}

impl MaxwellShaderStageBinding {
    pub const fn enabled(&self) -> bool {
        self.config_valid && (self.config & 1) != 0
    }

    pub const fn stage_id(&self) -> u8 {
        ((self.config >> 4) & 0x0f) as u8
    }

    /// Returns the exact guest program base plus the source-defined stage
    /// offset. It intentionally does not derive a byte length from num_registers.
    pub fn program_gpu_va(&self, region: MaxwellShaderProgramRegion) -> Option<u64> {
        if !self.enabled() || !self.offset_valid || !region.valid() {
            return None;
        }
        let address = region.address.checked_add(u64::from(self.offset))?;
        if address > MAX_GUEST_GPU_VA { return None; }
        Some(address)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellConstantBufferBinding {
    pub raw_config: u32,
    pub valid: bool,
}

impl MaxwellConstantBufferBinding {
    pub const fn enabled(&self) -> bool {
        self.valid && (self.raw_config & 1) != 0
    }

    /// Shader constant-buffer slot selected by the B197 bind-group method.
    ///
    /// The method-array position identifies the bind group; bits 8:4 in its
    /// value identify the shader slot. These are distinct namespaces and must
    /// not be treated as the guest memory bank or GPU virtual address.
    pub const fn shader_slot(&self) -> u8 {
        ((self.raw_config >> 4) & 0x1f) as u8
    }

    /// Compatibility alias for the historical accessor name.
    ///
    /// Prefer shader_slot because this value is not a guest bank index and
    /// does not identify the bind-group method-array position.
    pub const fn index(&self) -> u8 {
        self.shader_slot()
    }
}

/// Guest memory selected for one B197 bind-group and shader constant-buffer bank.
///
/// Selector registers are global scratch state: this snapshot is taken when
/// the corresponding bind-group method is written, before later selector
/// writes can change the address or size.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellConstantBufferDescriptor {
    pub raw_config: u32,
    pub gpu_va: u64,
    pub byte_len: u32,
    pub valid: bool,
    pub selector_valid: bool,
}

impl MaxwellConstantBufferDescriptor {
    pub const fn shader_slot(&self) -> u8 {
        ((self.raw_config >> 4) & 0x1f) as u8
    }

    pub const fn enabled(&self) -> bool {
        self.valid && (self.raw_config & 1) != 0
            && self.selector_valid && self.byte_len != 0
    }

    /// Returns the checked guest GPU-VA range as (base, byte length).
    pub fn guest_range(&self) -> Option<(u64, u32)> {
        if !self.enabled() {
            return None;
        }
        let end = self.gpu_va.checked_add(u64::from(self.byte_len))?;
        if self.gpu_va == 0 || end == 0 || end - 1 > MAX_GUEST_GPU_VA {
            return None;
        }
        Some((self.gpu_va, self.byte_len))
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellConstbufUploadState {
    pub selector_size: u32,
    pub selector_size_valid: bool,
    pub selector_address: u64,
    pub selector_upper_valid: bool,
    pub selector_lower_valid: bool,
    pub load_offset: u32,
    pub load_offset_valid: bool,
    pub data: [u32; MAXWELL_SHADER_CONSTANT_BUFFER_DATA_WORDS],
    pub data_valid_mask: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellShaderSubchannelState {
    pub program_region: MaxwellShaderProgramRegion,
    pub stages: [MaxwellShaderStageBinding; MAXWELL_SHADER_STAGE_SLOTS],
    pub constant_buffers: [MaxwellConstantBufferBinding; MAXWELL_SHADER_CONSTANT_BUFFER_STAGES],
    pub constant_buffer_descriptors: [[MaxwellConstantBufferDescriptor; MAXWELL_SHADER_CONSTANT_BUFFER_BANKS]; MAXWELL_SHADER_CONSTANT_BUFFER_STAGES],
    pub constbuf_upload: MaxwellConstbufUploadState,
}

impl MaxwellShaderSubchannelState {
    /// Checks whether one stage-specific B197 bind group targets a shader slot.
    ///
    /// The caller selects the bind-group method-array position for the active
    /// shader stage. The same shader slot may validly appear in different
    /// stage groups, so this method never searches globally or treats such
    /// cross-stage reuse as ambiguous.
    pub fn constant_buffer_group_targets_shader_slot(
        &self,
        group_index: usize,
        shader_slot: u8,
    ) -> bool {
        self.constant_buffer_descriptors
            .get(group_index)
            .and_then(|group| group.get(usize::from(shader_slot)))
            .is_some_and(|descriptor| descriptor.enabled() && descriptor.shader_slot() == shader_slot)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellShaderStateCapture {
    pub subchannels: [MaxwellShaderSubchannelState; 8],
}

fn capture_iova_half(
    address: &mut u64,
    upper_valid: &mut bool,
    lower_valid: &mut bool,
    upper: bool,
    value: u32,
) -> i32 {
    if upper {
        if value > 0xff { return APPLY_INVALID_ADDRESS; }
        *address = (*address & 0xffff_ffff) | (u64::from(value) << 32);
        *upper_valid = true;
    } else {
        *address = (*address & 0xffff_ffff_0000_0000) | u64::from(value);
        *lower_valid = true;
    }
    if *address > MAX_GUEST_GPU_VA { return APPLY_INVALID_ADDRESS; }
    APPLY_RECOGNIZED
}

/// Apply one B197 shader/constant-buffer method to its own transaction
/// candidate. The caller ensures the subchannel is currently bound to class
/// 0xB197 and commits this candidate only if every method in the batch succeeds.
pub(crate) fn apply_one(
    state: &mut MaxwellShaderStateCapture,
    subchannel: u8,
    method: u16,
    value: u32,
) -> i32 {
    if subchannel >= 8 || method > 0x7ffc || method & 3 != 0 {
        return APPLY_INVALID_METHOD_WRITE;
    }
    let s = &mut state.subchannels[usize::from(subchannel)];

    if method == SET_PROGRAM_REGION {
        return capture_iova_half(
            &mut s.program_region.address,
            &mut s.program_region.upper_valid,
            &mut s.program_region.lower_valid,
            true,
            value,
        );
    }
    if method == SET_PROGRAM_REGION + 4 {
        return capture_iova_half(
            &mut s.program_region.address,
            &mut s.program_region.upper_valid,
            &mut s.program_region.lower_valid,
            false,
            value,
        );
    }

    if (SET_PROGRAM..SET_PROGRAM + SET_PROGRAM_STRIDE * MAXWELL_SHADER_STAGE_SLOTS as u16)
        .contains(&method)
    {
        let relative = method - SET_PROGRAM;
        let slot = usize::from(relative / SET_PROGRAM_STRIDE);
        let field = relative % SET_PROGRAM_STRIDE;
        let Some(stage) = s.stages.get_mut(slot) else { return APPLY_INVALID_STAGE_ID; };
        match field {
            0x00 => {
                let stage_id = ((value >> 4) & 0x0f) as u8;
                if value & 1 != 0 && usize::from(stage_id) >= MAXWELL_SHADER_STAGE_SLOTS {
                    return APPLY_INVALID_STAGE_ID;
                }
                stage.config = value;
                stage.config_valid = true;
            }
            0x04 => {
                stage.offset = value;
                stage.offset_valid = true;
            }
            0x0c => {
                stage.num_registers = value;
                stage.num_registers_valid = true;
            }
            _ => return APPLY_UNHANDLED,
        }
        return APPLY_RECOGNIZED;
    }

    if (BIND..BIND + BIND_STRIDE * MAXWELL_SHADER_CONSTANT_BUFFER_STAGES as u16)
        .contains(&method)
    {
        let relative = method - BIND;
        let slot = usize::from(relative / BIND_STRIDE);
        let field = relative % BIND_STRIDE;
        if field != 0x10 { return APPLY_UNHANDLED; }
        let Some(binding) = s.constant_buffers.get_mut(slot) else { return APPLY_UNHANDLED; };
        binding.raw_config = value;
        binding.valid = true;

        let shader_slot = usize::from((value >> 4) & 0x1f);
        let Some(descriptor_slot) = s.constant_buffer_descriptors
            .get_mut(slot)
            .and_then(|group| group.get_mut(shader_slot))
        else {
            return APPLY_INVALID_CONSTANT_BUFFER_SLOT;
        };
        let selector_valid = (value & 1) != 0
            && s.constbuf_upload.selector_size_valid
            && s.constbuf_upload.selector_size != 0
            && s.constbuf_upload.selector_upper_valid
            && s.constbuf_upload.selector_lower_valid;
        let descriptor = MaxwellConstantBufferDescriptor {
            raw_config: value,
            gpu_va: s.constbuf_upload.selector_address,
            byte_len: s.constbuf_upload.selector_size,
            valid: true,
            selector_valid,
        };
        if descriptor.guest_range().is_none() && selector_valid {
            return APPLY_INVALID_ADDRESS;
        }
        *descriptor_slot = descriptor;
        return APPLY_RECOGNIZED;
    }

    match method {
        CONSTBUF_SELECTOR_SIZE => {
            s.constbuf_upload.selector_size = value & 0x1ffff;
            s.constbuf_upload.selector_size_valid = true;
            APPLY_RECOGNIZED
        }
        CONSTBUF_SELECTOR_ADDRESS => capture_iova_half(
            &mut s.constbuf_upload.selector_address,
            &mut s.constbuf_upload.selector_upper_valid,
            &mut s.constbuf_upload.selector_lower_valid,
            true,
            value,
        ),
        x if x == CONSTBUF_SELECTOR_ADDRESS + 4 => capture_iova_half(
            &mut s.constbuf_upload.selector_address,
            &mut s.constbuf_upload.selector_upper_valid,
            &mut s.constbuf_upload.selector_lower_valid,
            false,
            value,
        ),
        LOAD_CONSTBUF_OFFSET => {
            s.constbuf_upload.load_offset = value & 0xffff;
            s.constbuf_upload.load_offset_valid = true;
            APPLY_RECOGNIZED
        }
        x if (LOAD_CONSTBUF_DATA..LOAD_CONSTBUF_DATA + 4 * MAXWELL_SHADER_CONSTANT_BUFFER_DATA_WORDS as u16)
            .contains(&x) =>
        {
            let index = usize::from((x - LOAD_CONSTBUF_DATA) / 4);
            s.constbuf_upload.data[index] = value;
            s.constbuf_upload.data_valid_mask |= 1u16 << index;
            APPLY_RECOGNIZED
        }
        _ => APPLY_UNHANDLED,
    }
}

pub const fn abi_self_check() -> bool {
    MAXWELL_SHADER_STAGE_SLOTS == 6
        && MAXWELL_SHADER_CONSTANT_BUFFER_STAGES == 5
        && MAXWELL_SHADER_CONSTANT_BUFFER_BANKS == 18
        && MAXWELL_SHADER_CONSTANT_BUFFER_DATA_WORDS == 16
        && core::mem::size_of::<MaxwellShaderProgramRegion>() == 16
        && core::mem::size_of::<MaxwellShaderStageBinding>() == 16
        && core::mem::size_of::<MaxwellConstantBufferBinding>() == 8
        && core::mem::size_of::<MaxwellConstbufUploadState>() == 96
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_program_region_in_high_then_low_iova_order() {
        let mut state = MaxwellShaderStateCapture::default();
        assert_eq!(apply_one(&mut state, 0, SET_PROGRAM_REGION, 0x12), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut state, 0, SET_PROGRAM_REGION + 4, 0x0345_6789), APPLY_RECOGNIZED);
        let region = state.subchannels[0].program_region;
        assert!(region.valid());
        assert_eq!(region.address, 0x12_0345_6789);
    }

    #[test]
    fn captures_enabled_fragment_program_and_checked_gpu_address() {
        let mut state = MaxwellShaderStateCapture::default();
        apply_one(&mut state, 0, SET_PROGRAM_REGION, 0x12);
        apply_one(&mut state, 0, SET_PROGRAM_REGION + 4, 0x0345_6789);
        let base = SET_PROGRAM + 5 * SET_PROGRAM_STRIDE;
        assert_eq!(apply_one(&mut state, 0, base, 1 | (5 << 4)), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut state, 0, base + 4, 0x1000), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut state, 0, base + 12, 32), APPLY_RECOGNIZED);
        let stage = state.subchannels[0].stages[5];
        assert!(stage.enabled());
        assert_eq!(stage.stage_id(), 5);
        assert_eq!(stage.num_registers, 32);
        assert_eq!(stage.program_gpu_va(state.subchannels[0].program_region), Some(0x12_0345_7789));
    }

    #[test]
    fn rejects_out_of_range_program_region_and_stage_ids() {
        let mut state = MaxwellShaderStateCapture::default();
        assert_eq!(apply_one(&mut state, 0, SET_PROGRAM_REGION, 0x100), APPLY_INVALID_ADDRESS);
        assert_eq!(apply_one(&mut state, 0, SET_PROGRAM, 1 | (7 << 4)), APPLY_INVALID_STAGE_ID);
        assert_eq!(state.subchannels[0].program_region.address, 0);
        assert!(!state.subchannels[0].stages[0].config_valid);
    }

    #[test]
    fn snapshots_selector_range_per_stage_group_and_shader_bank() {
        let group_one = BIND + BIND_STRIDE + 0x10;
        let group_three = BIND + 3 * BIND_STRIDE + 0x10;
        let mut capture = MaxwellShaderStateCapture::default();

        // Selector A/B/C precede each bind method. Each bind retains its own
        // range even when the global selector changes for the next bank.
        apply_one(&mut capture, 0, CONSTBUF_SELECTOR_SIZE, 64);
        apply_one(&mut capture, 0, CONSTBUF_SELECTOR_ADDRESS, 0x1);
        apply_one(&mut capture, 0, CONSTBUF_SELECTOR_ADDRESS + 4, 0x2000);
        assert_eq!(apply_one(&mut capture, 0, group_one, 1 | (2 << 4)), APPLY_RECOGNIZED);

        apply_one(&mut capture, 0, CONSTBUF_SELECTOR_SIZE, 128);
        apply_one(&mut capture, 0, CONSTBUF_SELECTOR_ADDRESS, 0x2);
        apply_one(&mut capture, 0, CONSTBUF_SELECTOR_ADDRESS + 4, 0x4000);
        assert_eq!(apply_one(&mut capture, 0, group_one, 1 | (3 << 4)), APPLY_RECOGNIZED);

        // The same bank may be bound independently in another shader group.
        assert_eq!(apply_one(&mut capture, 0, group_three, 1 | (2 << 4)), APPLY_RECOGNIZED);
        let subchannel = capture.subchannels[0];
        assert!(subchannel.constant_buffer_group_targets_shader_slot(1, 2));
        assert!(subchannel.constant_buffer_group_targets_shader_slot(1, 3));
        assert!(subchannel.constant_buffer_group_targets_shader_slot(3, 2));
        assert!(!subchannel.constant_buffer_group_targets_shader_slot(1, 4));
        assert!(!subchannel.constant_buffer_group_targets_shader_slot(5, 2));

        let first = subchannel.constant_buffer_descriptors[1][2];
        let second = subchannel.constant_buffer_descriptors[1][3];
        assert_eq!(first.guest_range(), Some((0x1_0000_2000, 64)));
        assert_eq!(second.guest_range(), Some((0x2_0000_4000, 128)));

        // Disabling a bank invalidates only that group/bank pair.
        assert_eq!(apply_one(&mut capture, 0, group_one, 3 << 4), APPLY_RECOGNIZED);
        assert!(!capture.subchannels[0].constant_buffer_group_targets_shader_slot(1, 3));
        assert!(capture.subchannels[0].constant_buffer_group_targets_shader_slot(1, 2));
    }

    #[test]
    fn rejects_invalid_constant_buffer_slot_and_unresolved_enabled_selector() {
        let mut capture = MaxwellShaderStateCapture::default();
        let group = BIND + 0x10;
        assert_eq!(
            apply_one(&mut capture, 0, group, 1 | (18 << 4)),
            APPLY_INVALID_CONSTANT_BUFFER_SLOT,
        );
        assert_eq!(
            apply_one(&mut capture, 0, group, 1 | (2 << 4)),
            APPLY_RECOGNIZED,
        );
        assert!(!capture.subchannels[0].constant_buffer_group_targets_shader_slot(0, 2));
    }

    #[test]
    fn captures_constant_buffer_stage_binding_and_upload_words() {
        let mut state = MaxwellShaderStateCapture::default();
        let binding_method = BIND + 4 * BIND_STRIDE + 0x10;
        apply_one(&mut state, 0, CONSTBUF_SELECTOR_SIZE, 64);
        apply_one(&mut state, 0, CONSTBUF_SELECTOR_ADDRESS, 0x1);
        apply_one(&mut state, 0, CONSTBUF_SELECTOR_ADDRESS + 4, 0x2000);
        assert_eq!(apply_one(&mut state, 0, binding_method, 1 | (17 << 4)), APPLY_RECOGNIZED);
        assert!(state.subchannels[0].constant_buffers[4].enabled());
        assert_eq!(state.subchannels[0].constant_buffers[4].shader_slot(), 17);
        assert_eq!(state.subchannels[0].constant_buffers[4].index(), 17);
        let descriptor = state.subchannels[0].constant_buffer_descriptors[4][17];
        assert_eq!(descriptor.guest_range(), Some((0x1_0000_2000, 64)));
        apply_one(&mut state, 0, LOAD_CONSTBUF_OFFSET, 16);
        apply_one(&mut state, 0, LOAD_CONSTBUF_DATA + 4, 0xdead_beef);
        let upload = state.subchannels[0].constbuf_upload;
        assert_eq!(upload.selector_size, 64);
        assert_eq!(upload.selector_address, 0x1_0000_2000);
        assert_eq!(upload.load_offset, 16);
        assert_eq!(upload.data[1], 0xdead_beef);
        assert_eq!(upload.data_valid_mask, 2);
    }
}
