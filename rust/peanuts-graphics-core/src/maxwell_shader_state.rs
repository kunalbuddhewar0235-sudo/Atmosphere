//! Guest Maxwell B197 shader-program and constant-buffer binding capture.
//!
//! Register addresses and array layouts follow the B197 3D-engine register
//! map. This module only preserves guest state; it does not infer shader code
//! extents from the register count or fabricate shader execution semantics.
//! Program-region IOVAs are captured in the high-then-low order used by
//! Maxwell's IOVA command helpers.

pub const MAXWELL_SHADER_STAGE_SLOTS: usize = 6;
/// B197 exposes five independent graphics shader stages with constant buffers.
pub const MAXWELL_SHADER_CONSTANT_BUFFER_STAGES: usize = 5;
/// GM20B exposes eighteen addressable constant-buffer banks per shader stage.
pub const MAXWELL_CONSTANT_BUFFER_BANKS: usize = 18;
pub const MAXWELL_SHADER_CONSTANT_BUFFER_DATA_WORDS: usize = 16;

pub const APPLY_UNHANDLED: i32 = 0;
pub const APPLY_RECOGNIZED: i32 = 1;
pub const APPLY_INVALID_POINTER: i32 = -1;
pub const APPLY_INVALID_METHOD_WRITE: i32 = -2;
pub const APPLY_INVALID_ADDRESS: i32 = -3;
pub const APPLY_INVALID_STAGE_ID: i32 = -4;
pub const APPLY_INVALID_CONSTANT_BUFFER_INDEX: i32 = -5;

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

    pub const fn index(&self) -> u8 {
        ((self.raw_config >> 4) & 0x1f) as u8
    }
}

/// Snapshot of one shader-stage constant-buffer bank after a BIND_GROUP write.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellShaderConstantBuffer {
    pub address: u64,
    pub size: u32,
    pub enabled: bool,
    pub address_valid: bool,
    pub size_valid: bool,
}

impl MaxwellShaderConstantBuffer {
    /// A bank is usable only when both address halves and its size were written
    /// before the bind and the complete range fits the 40-bit GM20B GPU VA.
    pub fn usable(&self) -> bool {
        if !self.enabled
            || !self.address_valid
            || !self.size_valid
            || self.address == 0
            || self.size == 0
            || self.address > MAX_GUEST_GPU_VA
        {
            return false;
        }
        matches!(
            self.address.checked_add(u64::from(self.size)),
            Some(end) if end <= MAX_GUEST_GPU_VA + 1
        )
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
    /// Current BIND_GROUP selector registers, one per graphics shader stage.
    pub constant_buffers: [MaxwellConstantBufferBinding; MAXWELL_SHADER_CONSTANT_BUFFER_STAGES],
    /// Address/size snapshots indexed by [shader stage][shader c-buffer bank].
    /// Later selector writes do not retroactively alter an existing binding.
    pub bound_constant_buffers: [[MaxwellShaderConstantBuffer; MAXWELL_CONSTANT_BUFFER_BANKS];
        MAXWELL_SHADER_CONSTANT_BUFFER_STAGES],
    pub constbuf_upload: MaxwellConstbufUploadState,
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
        if slot >= MAXWELL_SHADER_CONSTANT_BUFFER_STAGES {
            return APPLY_UNHANDLED;
        }
        let index = ((value >> 4) & 0x1f) as usize;
        if index >= MAXWELL_CONSTANT_BUFFER_BANKS {
            return APPLY_INVALID_CONSTANT_BUFFER_INDEX;
        }
        let Some(binding) = s.constant_buffers.get_mut(slot) else { return APPLY_UNHANDLED; };
        binding.raw_config = value;
        binding.valid = true;
        let enabled = binding.enabled();

        // BIND_GROUP_CONSTANT_BUFFER snapshots the current CB_ADDRESS/CB_SIZE
        // into the specified stage's shader-visible constant-buffer bank.
        let upload = s.constbuf_upload;
        s.bound_constant_buffers[slot][index] = MaxwellShaderConstantBuffer {
            address: upload.selector_address,
            size: upload.selector_size,
            enabled,
            address_valid: upload.selector_upper_valid && upload.selector_lower_valid,
            size_valid: upload.selector_size_valid,
        };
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
        && MAXWELL_CONSTANT_BUFFER_BANKS == 18
        && MAXWELL_SHADER_CONSTANT_BUFFER_DATA_WORDS == 16
        && core::mem::size_of::<MaxwellShaderProgramRegion>() == 16
        && core::mem::size_of::<MaxwellShaderStageBinding>() == 16
        && core::mem::size_of::<MaxwellConstantBufferBinding>() == 8
        && core::mem::size_of::<MaxwellShaderConstantBuffer>() == 16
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
    fn binds_constant_buffer_address_and_size_into_stage_specific_bank() {
        let mut state = MaxwellShaderStateCapture::default();
        // The selector is set first; BIND snapshots it into the bank.
        assert_eq!(apply_one(&mut state, 0, CONSTBUF_SELECTOR_SIZE, 0x100), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut state, 0, CONSTBUF_SELECTOR_ADDRESS, 0x1), APPLY_RECOGNIZED);
        assert_eq!(apply_one(&mut state, 0, CONSTBUF_SELECTOR_ADDRESS + 4, 0x2000), APPLY_RECOGNIZED);

        let fragment_bind_method = BIND + 4 * BIND_STRIDE + 0x10;
        assert_eq!(
            apply_one(&mut state, 0, fragment_bind_method, 1 | (17 << 4)),
            APPLY_RECOGNIZED
        );
        let subchannel = &state.subchannels[0];
        assert!(subchannel.constant_buffers[4].enabled());
        assert_eq!(subchannel.constant_buffers[4].index(), 17);
        let fragment_bank = subchannel.bound_constant_buffers[4][17];
        assert!(fragment_bank.usable());
        assert_eq!(fragment_bank.address, 0x1_0000_2000);
        assert_eq!(fragment_bank.size, 0x100);

        // The same bank index is maintained independently for the vertex stage.
        assert_eq!(
            apply_one(&mut state, 0, BIND + 0x10, 1 | (17 << 4)),
            APPLY_RECOGNIZED
        );
        assert_eq!(state.subchannels[0].bound_constant_buffers[0][17], fragment_bank);

        // Changing the selector later must not alter the already-bound snapshot.
        assert_eq!(
            apply_one(&mut state, 0, CONSTBUF_SELECTOR_ADDRESS + 4, 0x9000),
            APPLY_RECOGNIZED
        );
        assert_eq!(
            state.subchannels[0].bound_constant_buffers[4][17].address,
            0x1_0000_2000
        );

        apply_one(&mut state, 0, LOAD_CONSTBUF_OFFSET, 16);
        apply_one(&mut state, 0, LOAD_CONSTBUF_DATA + 4, 0xdead_beef);
        let upload = state.subchannels[0].constbuf_upload;
        assert_eq!(upload.selector_size, 0x100);
        assert_eq!(upload.selector_address, 0x1_0000_9000);
        assert_eq!(upload.load_offset, 16);
        assert_eq!(upload.data[1], 0xdead_beef);
        assert_eq!(upload.data_valid_mask, 2);
    }

    #[test]
    fn rejects_constant_buffer_bank_out_of_range_without_publishing_binding() {
        let mut state = MaxwellShaderStateCapture::default();
        apply_one(&mut state, 0, CONSTBUF_SELECTOR_SIZE, 64);
        apply_one(&mut state, 0, CONSTBUF_SELECTOR_ADDRESS, 0x1);
        apply_one(&mut state, 0, CONSTBUF_SELECTOR_ADDRESS + 4, 0x2000);

        let method = BIND + 2 * BIND_STRIDE + 0x10;
        assert_eq!(
            apply_one(&mut state, 0, method, 1 | (18 << 4)),
            APPLY_INVALID_CONSTANT_BUFFER_INDEX
        );
        assert!(!state.subchannels[0].constant_buffers[2].valid);
        assert!(!state.subchannels[0].bound_constant_buffers[2][0].enabled);
    }

    #[test]
    fn disabling_constant_buffer_bank_marks_its_snapshot_unusable() {
        let mut state = MaxwellShaderStateCapture::default();
        apply_one(&mut state, 0, CONSTBUF_SELECTOR_SIZE, 64);
        apply_one(&mut state, 0, CONSTBUF_SELECTOR_ADDRESS, 0x1);
        apply_one(&mut state, 0, CONSTBUF_SELECTOR_ADDRESS + 4, 0x2000);

        let method = BIND + BIND_STRIDE + 0x10;
        assert_eq!(apply_one(&mut state, 0, method, 1 | (3 << 4)), APPLY_RECOGNIZED);
        assert!(state.subchannels[0].bound_constant_buffers[1][3].usable());
        assert_eq!(apply_one(&mut state, 0, method, 3 << 4), APPLY_RECOGNIZED);
        let disabled = state.subchannels[0].bound_constant_buffers[1][3];
        assert!(!disabled.enabled);
        assert!(!disabled.usable());
    }
}
