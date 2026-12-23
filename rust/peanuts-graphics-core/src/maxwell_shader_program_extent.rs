//! Exact Switch 1 NVN control-section metadata for Maxwell shader acquisition.
//!
//! NVNshaderData carries separate data and control pointers. For Switch 1
//! graphics programs the control section describes the code block size, the
//! program start within that block, and the executable program length. The
//! program length is measured from the program start (the 0x30-byte NVN file
//! wrapper), so the GPU-visible SPH image length is read directly from this
//! field. No scan for EXIT, NOP padding, or NumRegisters-derived estimate is
//! used.
//!
//! The layout is intentionally Switch 1 only. Switch 2 NVN2 control sections
//! use a different version marker and are rejected.

use crate::maxwell_shader_program::{
    GRAPHICS_SHADER_HEADER_BYTES, MAX_SHADER_PROGRAM_CODE_BYTES,
};

pub const NVN1_CONTROL_MAGIC: u32 = 0x9876_1234;
pub const NVN1_CONTROL_VERSION: u32 = 1;
pub const NVN1_CONTROL_BYTES_OFFSET: usize = 0x20;
pub const NVN1_PROGRAM_LENGTH_OFFSET: usize = 0x6f8;
pub const NVN1_CODE_BLOCK_BYTES_OFFSET: usize = 0x704;
pub const NVN1_PROGRAM_START_OFFSET: usize = 0x708;
pub const NVN1_GRAPHICS_PROGRAM_START: u32 = 0x30;
pub const NVN1_MIN_CONTROL_BYTES: usize = 0x760;
pub const NVN1_MAX_CONTROL_BYTES: usize = 0x880;
pub const NVN1_CONTROL_METADATA_BYTES: usize = NVN1_PROGRAM_START_OFFSET + 4;
pub const MAX_NVN1_GRAPHICS_PROGRAM_BYTES: usize =
    GRAPHICS_SHADER_HEADER_BYTES + MAX_SHADER_PROGRAM_CODE_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Nvn1ShaderProgramExtentError {
    ControlSectionTooShort,
    InvalidControlMagic(u32),
    UnsupportedControlVersion(u32),
    InvalidControlSectionLength(u32),
    UnsupportedProgramStart(u32),
    MissingProgramLength,
    ProgramLengthNotWordAligned(u32),
    ProgramLengthTooLarge(u32),
    CodeBlockTooSmall { code_block_bytes: u32, required_bytes: u32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Nvn1ShaderProgramExtent {
    pub control_section_bytes: u32,
    pub code_block_bytes: u32,
    pub program_start_offset: u32,
    /// Exact GPU-visible graphics image size, beginning at the 0x50-byte SPH.
    pub program_byte_len: usize,
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let raw: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(raw))
}

impl Nvn1ShaderProgramExtent {
    /// Parse the Switch 1 NVN control-section fields needed to acquire one
    /// graphics shader. The full control section need not be copied: only the
    /// bounded prefix through +0x70b is read from guest CPU memory.
    pub fn parse(control: &[u8]) -> Result<Self, Nvn1ShaderProgramExtentError> {
        if control.len() < NVN1_CONTROL_METADATA_BYTES {
            return Err(Nvn1ShaderProgramExtentError::ControlSectionTooShort);
        }
        let magic = read_u32(control, 0).ok_or(
            Nvn1ShaderProgramExtentError::ControlSectionTooShort,
        )?;
        if magic != NVN1_CONTROL_MAGIC {
            return Err(Nvn1ShaderProgramExtentError::InvalidControlMagic(magic));
        }
        let version = read_u32(control, 4).ok_or(
            Nvn1ShaderProgramExtentError::ControlSectionTooShort,
        )?;
        if version != NVN1_CONTROL_VERSION {
            return Err(Nvn1ShaderProgramExtentError::UnsupportedControlVersion(version));
        }

        let control_section_bytes = read_u32(control, NVN1_CONTROL_BYTES_OFFSET)
            .ok_or(Nvn1ShaderProgramExtentError::ControlSectionTooShort)?;
        if !(NVN1_MIN_CONTROL_BYTES as u32..=NVN1_MAX_CONTROL_BYTES as u32)
            .contains(&control_section_bytes)
        {
            return Err(Nvn1ShaderProgramExtentError::InvalidControlSectionLength(
                control_section_bytes,
            ));
        }

        let program_byte_len = read_u32(control, NVN1_PROGRAM_LENGTH_OFFSET)
            .ok_or(Nvn1ShaderProgramExtentError::ControlSectionTooShort)?;
        if program_byte_len == 0 {
            return Err(Nvn1ShaderProgramExtentError::MissingProgramLength);
        }
        if program_byte_len as usize > MAX_NVN1_GRAPHICS_PROGRAM_BYTES {
            return Err(Nvn1ShaderProgramExtentError::ProgramLengthTooLarge(
                program_byte_len,
            ));
        }
        if program_byte_len as usize <= GRAPHICS_SHADER_HEADER_BYTES
            || program_byte_len as usize % core::mem::size_of::<u64>() != 0
        {
            return Err(Nvn1ShaderProgramExtentError::ProgramLengthNotWordAligned(
                program_byte_len,
            ));
        }

        let code_block_bytes = read_u32(control, NVN1_CODE_BLOCK_BYTES_OFFSET)
            .ok_or(Nvn1ShaderProgramExtentError::ControlSectionTooShort)?;
        let program_start_offset = read_u32(control, NVN1_PROGRAM_START_OFFSET)
            .ok_or(Nvn1ShaderProgramExtentError::ControlSectionTooShort)?;
        if program_start_offset != NVN1_GRAPHICS_PROGRAM_START {
            return Err(Nvn1ShaderProgramExtentError::UnsupportedProgramStart(
                program_start_offset,
            ));
        }
        let required_bytes = program_start_offset.checked_add(program_byte_len)
            .ok_or(Nvn1ShaderProgramExtentError::ProgramLengthTooLarge(program_byte_len))?;
        if code_block_bytes < required_bytes {
            return Err(Nvn1ShaderProgramExtentError::CodeBlockTooSmall {
                code_block_bytes,
                required_bytes,
            });
        }

        Ok(Self {
            control_section_bytes,
            code_block_bytes,
            program_start_offset,
            program_byte_len: program_byte_len as usize,
        })
    }
}

pub const fn abi_self_check() -> bool {
    NVN1_CONTROL_MAGIC == 0x9876_1234
        && NVN1_CONTROL_VERSION == 1
        && NVN1_CONTROL_BYTES_OFFSET == 0x20
        && NVN1_PROGRAM_LENGTH_OFFSET == 0x6f8
        && NVN1_CODE_BLOCK_BYTES_OFFSET == 0x704
        && NVN1_PROGRAM_START_OFFSET == 0x708
        && NVN1_CONTROL_METADATA_BYTES == 0x70c
        && NVN1_GRAPHICS_PROGRAM_START == 0x30
}
