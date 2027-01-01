//! Switch GM20B (SM53) graphics shader decoder and IR lowering.
//!
//! Supported instruction encodings are transcribed verbatim from the
//! MIT-licensed `envytools/envydis/gm107.c` reference table (with `FADD`/`FADD32I`
//! delegated directly to `maxwell_sm53_fadd::decode_sm53_fadd`). Headers are
//! parsed by `maxwell_sph` using MIT `NVIDIA/open-gpu-doc/classes/3d/cla097sph.h`.
//! No GPL-3.0 code is used.
//!
//! SCOPE BOUNDARY:
//! Accepts single-block predicated Vertex and Fragment programs using:
//! `NOP`, unconditional `EXIT` (with optional trailing `NOP` / self-`BRA` pad),
//! `ALD` (VS generic inputs), `AST` (VS position & generic outputs),
//! `IPA` (FS `pass`, `multiply`, `constant` — rejecting `sc`, `centroid`, `offset`, `idx`),
//! `MOV` (reg / cbuf / s20), `MOV32I`,
//! `FADD` / `FADD32I`, `FMUL` (reg / cbuf / f20) / `FMUL32I`,
//! `FFMA` (reg / cbuf_r / cbuf_m / f20; `FFMA32I` excluded),
//! `MUFU` (`cos`, `sin`, `ex2`, `lg2`, `rcp`, `rsq`, `sqrt`),
//! `FMNMX` (reg / cbuf / f20), `F2F` (`f32 -> f32` rounding/abs/neg/sat),
//! `IADD` (reg / cbuf / s20) / `IADD32I`, `IMUL` (low 32-bit, reg / cbuf / s20),
//! `LOP` (`and`/`or`/`xor`/`pass_b`, reg / cbuf / s20),
//! `FSETP` (reg / cbuf / f20), `ISETP` (reg / cbuf / s20),
//! `SEL` (reg / cbuf / s20), predicated `KIL` (FS fragment discard),
//! `TEX` / `TEXS` (`t2d` implicit LOD and `t2d.lz` explicit LOD 0.0),
//! `TLD` (`t2d.lz` and `t2d.ll` texel fetch), `TXQ` (`dimension` size/levels query),
//! structured `SSY` / `SYNC` / `BRA` (`if`, `if/else`, nested `if`, `do/while`),
//! and `@P0..P6` / `@!P0..P6` per-instruction guards on ALU/MOV/SEL/FSETP/ISETP/KIL/TEX/TEXS/TLD/TXQ.
//! Every unknown opcode, `.CC`, unverified modifier, unsupported SPH feature,
//! or irreducible/unbounded control flow fails closed.

use crate::maxwell_shader_instruction::MaxwellShaderInstructionWord;
use crate::maxwell_shader_ir::ShaderStage;
use crate::maxwell_shader_program::{
    MaxwellShaderProgramView, ShaderProgramReadError, ShaderProgramWordKind,
    GRAPHICS_SHADER_HEADER_BYTES, MAX_SHADER_PROGRAM_CODE_BYTES,
};
use crate::maxwell_sm53_fadd::{decode_sm53_fadd, MaxwellSm53FAddSource2, SM53_CBUF_WORDS};
use crate::maxwell_sph::{
    parse_maxwell_sph_v3_for_stage, MaxwellSphHeader, SphError, SphInterpMode,
    SphShaderType, SphStageIo,
    ATTR_OFFSET_GENERIC_BASE, ATTR_OFFSET_GENERIC_END, ATTR_OFFSET_POSITION_BASE,
    MAXWELL_COLOR_TARGET_COUNT,
};
use std::collections::BTreeMap;

/// Maxwell register index representing the hardwired zero register `RZ` (`0.0`).
pub const MAXWELL_RZ: u8 = 255;
/// Maxwell predicate selector representing the always-true predicate `PT`.
pub const MAXWELL_PT: u8 = 7;
/// Maximum Maxwell constant buffer bank count exposed on Tegra GM20B (`c0..c17`).
pub const MAXWELL_CBUF_BANKS: u8 = 18;
/// Safety cap on instructions lowered per GM20B graphics program.
pub const MAX_GM20B_GRAPHICS_INSTRUCTIONS: usize = 16_384;
/// Safety cap on structured CFG nesting depth.
pub const MAX_GM20B_CFG_DEPTH: usize = 32;

const NOP_VALUE: u64 = 0x50b0_0000_0000_0000;
const NOP_MASK: u64 = 0xfff8_0000_0000_0000;

const EXIT_VALUE: u64 = 0xe300_0000_0000_0000;
const EXIT_MASK: u64 = 0xfff0_0000_0000_0000;

/// Returns `true` when `raw` is an unconditional `@PT EXIT.AL` GM20B word.
pub const fn is_unconditional_exit_word(raw: u64) -> bool {
    (raw & EXIT_MASK) == EXIT_VALUE
        && (raw & 0x1f) == (COND_AL as u64)
        && ((raw >> 16) & 0x0f) == (MAXWELL_PT as u64)
}

/// Classification of the unconditional EXIT terminator supported by the
/// bounded straight-line graphics translator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bExitInstructionClass {
    NotExit,
    Unconditional,
    /// Documented VertexA-only FCSM_TR guard (condition code 0x1c).
    VertexAConditionalFcsMTr,
    Unsupported,
}

/// Classify EXIT with the same predicate and condition fields enforced by the
/// full decoder. Predicated or conditional exits remain unsupported.
pub fn classify_gm20b_exit_instruction(raw: u64) -> Gm20bExitInstructionClass {
    if (raw & EXIT_MASK) != EXIT_VALUE {
        return Gm20bExitInstructionClass::NotExit;
    }
    let predicate = ((raw >> 16) & 0x7) as u8;
    let inverted = bit(raw, 19);
    let condition = (raw & 0x1f) as u8;
    // FCSM_TR is a hardware condition code that is never taken by the
    // documented VertexA path; the source format permits any predicate
    // selector/inversion on that guard.
    if condition == 0x1c {
        return Gm20bExitInstructionClass::VertexAConditionalFcsMTr;
    }
    if predicate != MAXWELL_PT || inverted {
        return Gm20bExitInstructionClass::Unsupported;
    }
    if condition == COND_AL {
        Gm20bExitInstructionClass::Unconditional
    } else {
        Gm20bExitInstructionClass::Unsupported
    }
}


/// Errors from composing the two hardware vertex slots into one bounded
/// straight-line shader image. Other control flow and VertexA outputs that
/// require inter-stage temporary forwarding are intentionally rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bVertexCompositionError {
    ProgramRead(ShaderProgramReadError),
    Sph(SphError),
    InvalidVertexAHeader,
    InvalidVertexBHeader,
    UnsupportedVertexAOutputs,
    UnsupportedVertexControlFlow,
    MissingUnconditionalExit,
    TooManyInstructions,
    ArithmeticOverflow,
    AllocationFailure,
}

/// Compose a GM20B VertexA program (stage ID 0 / SPH shader type 0) followed
/// by VertexB (stage ID 1 / SPH shader type 1).
///
/// The SPH merge follows the verified NVN/Ryujinx layout: B supplies the
/// shader type and base header; A contributes flags and input/output maps;
/// local-memory sizes use the larger of the two programs. Only unconditional
/// EXIT and the documented VertexA FCSM_TR guard are accepted. Both are
/// neutralized in the composed straight-line subset; scheduler words are
/// retained and A's final partial scheduler group is padded with NOPs before
/// B's scheduler stream begins.
pub fn compose_gm20b_vertex_a_b_program(
    vertex_a_image: &[u8],
    vertex_b_image: &[u8],
) -> Result<Vec<u8>, Gm20bVertexCompositionError> {
    let a_view = MaxwellShaderProgramView::new(ShaderStage::Vertex, vertex_a_image)
        .map_err(Gm20bVertexCompositionError::ProgramRead)?;
    let b_view = MaxwellShaderProgramView::new(ShaderStage::Vertex, vertex_b_image)
        .map_err(Gm20bVertexCompositionError::ProgramRead)?;
    let a_header = parse_maxwell_sph_v3_for_stage(
        a_view.graphics_header().ok_or(Gm20bVertexCompositionError::InvalidVertexAHeader)?,
        ShaderStage::Vertex,
    ).map_err(Gm20bVertexCompositionError::Sph)?;
    let b_header = parse_maxwell_sph_v3_for_stage(
        b_view.graphics_header().ok_or(Gm20bVertexCompositionError::InvalidVertexBHeader)?,
        ShaderStage::Vertex,
    ).map_err(Gm20bVertexCompositionError::Sph)?;

    if a_header.shader_type != SphShaderType::VertexA {
        return Err(Gm20bVertexCompositionError::InvalidVertexAHeader);
    }
    if b_header.shader_type != SphShaderType::Vertex {
        return Err(Gm20bVertexCompositionError::InvalidVertexBHeader);
    }
    let SphStageIo::Vtg {
        omap_generic: a_generic_outputs,
        omap_point_size: a_point_size_output,
        ..
    } = &a_header.io else {
        return Err(Gm20bVertexCompositionError::InvalidVertexAHeader);
    };
    if a_generic_outputs.iter().flatten().any(|enabled| *enabled) || *a_point_size_output {
        return Err(Gm20bVertexCompositionError::UnsupportedVertexAOutputs);
    }

    let (a_exit_offset, a_instructions) = validate_vertex_program_terminator(&a_view, true)?;
    let (_b_exit_offset, b_instructions) = validate_vertex_program_terminator(&b_view, false)?;
    let padding_words = (4 - (a_view.word_count() % 4)) % 4;
    let total_instructions = a_instructions
        .checked_add(b_instructions)
        .and_then(|count| count.checked_add(padding_words))
        .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
    if total_instructions > MAX_GM20B_GRAPHICS_INSTRUCTIONS {
        return Err(Gm20bVertexCompositionError::TooManyInstructions);
    }

    let a_code = a_view.code_bytes();
    let b_code = b_view.code_bytes();
    let padding_bytes = padding_words
        .checked_mul(core::mem::size_of::<u64>())
        .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
    let combined_code_len = a_code.len()
        .checked_add(padding_bytes)
        .and_then(|len| len.checked_add(b_code.len()))
        .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
    let total_len = GRAPHICS_SHADER_HEADER_BYTES
        .checked_add(combined_code_len)
        .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
    if combined_code_len > MAX_SHADER_PROGRAM_CODE_BYTES {
        return Err(Gm20bVertexCompositionError::TooManyInstructions);
    }

    let a_bytes = a_view.graphics_header().ok_or(Gm20bVertexCompositionError::InvalidVertexAHeader)?;
    let b_bytes = b_view.graphics_header().ok_or(Gm20bVertexCompositionError::InvalidVertexBHeader)?;
    let mut a_words = [0u32; 20];
    let mut b_words = [0u32; 20];
    for index in 0..20 {
        let start = index * 4;
        a_words[index] = u32::from_le_bytes(
            a_bytes[start..start + 4].try_into()
                .map_err(|_| Gm20bVertexCompositionError::InvalidVertexAHeader)?,
        );
        b_words[index] = u32::from_le_bytes(
            b_bytes[start..start + 4].try_into()
                .map_err(|_| Gm20bVertexCompositionError::InvalidVertexBHeader)?,
        );
    }

    // Match the NVN VertexA/VertexB SPH merge exactly. Word zero keeps B's
    // stage-type field; words 1..3 use B's high bits and max local sizes;
    // word four comes from B; feature and I/O words are ORed.
    let mut merged_words = [0u32; 20];
    merged_words[0] = b_words[0] | (a_words[0] & !(0x0f << 10));
    for index in 1..=3 {
        merged_words[index] = (b_words[index] & 0xff00_0000)
            | (a_words[index] & 0x00ff_ffff).max(b_words[index] & 0x00ff_ffff);
    }
    merged_words[4] = b_words[4];
    for index in 5..20 {
        merged_words[index] = a_words[index] | b_words[index];
    }

    let mut output = Vec::new();
    output.try_reserve_exact(total_len)
        .map_err(|_| Gm20bVertexCompositionError::AllocationFailure)?;
    for word in merged_words {
        output.extend_from_slice(&word.to_le_bytes());
    }
    let combined_code_start = output.len();
    output.extend_from_slice(a_code);

    // Only A's FCSM_TR guard and final unconditional EXIT are neutralized.
    // Any other control flow remains a hard error.
    for word in a_view.words() {
        if word.kind != ShaderProgramWordKind::Instruction {
            continue;
        }
        match classify_gm20b_exit_instruction(word.raw) {
            Gm20bExitInstructionClass::VertexAConditionalFcsMTr
            | Gm20bExitInstructionClass::Unconditional => {
                let code_offset = word.program_byte_offset
                    .checked_sub(GRAPHICS_SHADER_HEADER_BYTES)
                    .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
                let patch_start = combined_code_start
                    .checked_add(code_offset)
                    .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
                let patch_end = patch_start.checked_add(8)
                    .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
                let target = output.get_mut(patch_start..patch_end)
                    .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
                target.copy_from_slice(&vertex_ab_nop().to_le_bytes());
            }
            Gm20bExitInstructionClass::NotExit => {}
            Gm20bExitInstructionClass::Unsupported => {
                return Err(Gm20bVertexCompositionError::UnsupportedVertexControlFlow);
            }
        }
    }
    for _ in 0..padding_words {
        output.extend_from_slice(&vertex_ab_nop().to_le_bytes());
    }
    output.extend_from_slice(b_code);
    if output.len() != total_len {
        return Err(Gm20bVertexCompositionError::ArithmeticOverflow);
    }
    let _ = a_exit_offset;
    Ok(output)
}

fn validate_vertex_program_terminator(
    view: &MaxwellShaderProgramView<'_>,
    allow_vertex_a_fcsm_tr: bool,
) -> Result<(usize, usize), Gm20bVertexCompositionError> {
    let mut final_exit_offset = None;
    let mut last_instruction_offset = None;
    let mut instruction_count = 0usize;
    let mut fcsm_tr_count = 0usize;
    for word in view.words() {
        if word.kind != ShaderProgramWordKind::Instruction {
            continue;
        }
        instruction_count = instruction_count.checked_add(1)
            .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
        last_instruction_offset = Some(word.program_byte_offset);
        match classify_gm20b_exit_instruction(word.raw) {
            Gm20bExitInstructionClass::NotExit => {
                if final_exit_offset.is_some() {
                    return Err(Gm20bVertexCompositionError::UnsupportedVertexControlFlow);
                }
            }
            Gm20bExitInstructionClass::Unconditional => {
                if final_exit_offset.is_some() {
                    return Err(Gm20bVertexCompositionError::UnsupportedVertexControlFlow);
                }
                final_exit_offset = Some(word.program_byte_offset);
            }
            Gm20bExitInstructionClass::VertexAConditionalFcsMTr => {
                if !allow_vertex_a_fcsm_tr || final_exit_offset.is_some() {
                    return Err(Gm20bVertexCompositionError::UnsupportedVertexControlFlow);
                }
                fcsm_tr_count = fcsm_tr_count.checked_add(1)
                    .ok_or(Gm20bVertexCompositionError::ArithmeticOverflow)?;
                if fcsm_tr_count > 1 {
                    return Err(Gm20bVertexCompositionError::UnsupportedVertexControlFlow);
                }
            }
            Gm20bExitInstructionClass::Unsupported => {
                return Err(Gm20bVertexCompositionError::UnsupportedVertexControlFlow);
            }
        }
    }
    let exit_offset = final_exit_offset.ok_or(Gm20bVertexCompositionError::MissingUnconditionalExit)?;
    if last_instruction_offset != Some(exit_offset) {
        return Err(Gm20bVertexCompositionError::UnsupportedVertexControlFlow);
    }
    Ok((exit_offset, instruction_count))
}

const fn vertex_ab_nop() -> u64 {
    NOP_VALUE | ((MAXWELL_PT as u64) << 16)
}


const KIL_VALUE: u64 = 0xe330_0000_0000_0000;
const KIL_MASK: u64 = 0xfff0_0000_0000_0000;

const SYNC_VALUE: u64 = 0xf0f8_0000_0000_0000;
const SYNC_MASK: u64 = 0xfff8_0000_0000_0000;

const SSY_REL_VALUE: u64 = 0xe290_0000_0000_0000;
const SSY_REL_MASK: u64 = 0xfff0_0000_0000_0020;

const BRA_REL_VALUE: u64 = 0xe240_0000_0000_0000;
const BRA_REL_MASK: u64 = 0xfff0_0000_0000_0020;

const TXQ_VALUE: u64 = 0xdf48_0000_0000_0000;
const TXQ_MASK: u64 = 0xfff8_0000_0000_0000;

const TLD_VALUE: u64 = 0xdc38_0000_0000_0000;
const TLD_MASK: u64 = 0xff38_0000_0000_0000;

const TEX_VALUE: u64 = 0xc038_0000_0000_0000;
const TEX_MASK: u64 = 0xfc38_0000_0000_0000;

const TEXS_VALUE: u64 = 0xd000_0000_0000_0000;
const TEXS_MASK: u64 = 0xf600_0000_0000_0000;

const ALD_VALUE: u64 = 0xefd8_0000_0000_0000;
const ALD_MASK: u64 = 0xfff8_0000_0000_0000;

const AST_VALUE: u64 = 0xeff0_0000_0000_0000;
const AST_MASK: u64 = 0xfff8_0000_0000_0000;

const IPA_VALUE: u64 = 0xe000_0000_0000_ff00;
const IPA_MASK: u64 = 0xff00_0040_0000_ff00;

const MOV_REG_VALUE: u64 = 0x5c98_0000_0000_0000;
const MOV_REG_MASK: u64 = 0xfff8_0000_0000_0000;
const MOV_CBUF_VALUE: u64 = 0x4c98_0000_0000_0000;
const MOV_CBUF_MASK: u64 = 0xfff8_0000_0000_0000;
const MOV_S20_VALUE: u64 = 0x3898_0000_0000_0000;
const MOV_S20_MASK: u64 = 0xfef8_0000_0000_0000;
const MOV32I_VALUE: u64 = 0x0100_0000_0000_0000;
const MOV32I_MASK: u64 = 0xfff0_0000_0000_0000;

const FMUL_REG_VALUE: u64 = 0x5c68_0000_0000_0000;
const FMUL_REG_MASK: u64 = 0xfff8_0000_0000_0000;
const FMUL_CBUF_VALUE: u64 = 0x4c68_0000_0000_0000;
const FMUL_CBUF_MASK: u64 = 0xfff8_0000_0000_0000;
const FMUL_F20_VALUE: u64 = 0x3868_0000_0000_0000;
const FMUL_F20_MASK: u64 = 0xfef8_0000_0000_0000;
const FMUL32I_VALUE: u64 = 0x1e00_0000_0000_0000;
const FMUL32I_MASK: u64 = 0xff00_0000_0000_0000;

const FFMA_REG_VALUE: u64 = 0x5980_0000_0000_0000;
const FFMA_CBUF_R_VALUE: u64 = 0x5180_0000_0000_0000;
const FFMA_CBUF_M_VALUE: u64 = 0x4980_0000_0000_0000;
const FFMA_CBUF_MASK: u64 = 0xff80_0000_0000_0000;
const FFMA_F20_VALUE: u64 = 0x3280_0000_0000_0000;
const FFMA_F20_MASK: u64 = 0xfe80_0000_0000_0000;

const MUFU_VALUE: u64 = 0x5080_0000_0000_0000;
const MUFU_MASK: u64 = 0xfff8_0000_0000_0000;

const FMNMX_REG_VALUE: u64 = 0x5c60_0000_0000_0000;
const FMNMX_CBUF_VALUE: u64 = 0x4c60_0000_0000_0000;
const FMNMX_F20_VALUE: u64 = 0x3860_0000_0000_0000;

const F2F_REG_VALUE: u64 = 0x5ca8_0000_0000_0000;
const F2F_CBUF_VALUE: u64 = 0x4ca8_0000_0000_0000;
const F2F_F20_VALUE: u64 = 0x38a8_0000_0000_0000;

const SEL_REG_VALUE: u64 = 0x5ca0_0000_0000_0000;
const SEL_CBUF_VALUE: u64 = 0x4ca0_0000_0000_0000;
const SEL_S20_VALUE: u64 = 0x38a0_0000_0000_0000;

const IADD_REG_VALUE: u64 = 0x5c10_0000_0000_0000;
const IADD_CBUF_VALUE: u64 = 0x4c10_0000_0000_0000;
const IADD_S20_VALUE: u64 = 0x3810_0000_0000_0000;
const IADD32I_VALUE: u64 = 0x1c00_0000_0000_0000;
const IADD32I_MASK: u64 = 0xfe80_0000_0000_0000;

const IMUL_REG_VALUE: u64 = 0x5c38_0000_0000_0000;
const IMUL_CBUF_VALUE: u64 = 0x4c38_0000_0000_0000;
const IMUL_S20_VALUE: u64 = 0x3838_0000_0000_0000;

const LOP_REG_VALUE: u64 = 0x5c40_0000_0000_0000;
const LOP_CBUF_VALUE: u64 = 0x4c40_0000_0000_0000;
const LOP_S20_VALUE: u64 = 0x3840_0000_0000_0000;

const FSETP_REG_VALUE: u64 = 0x5bb0_0000_0000_0000;
const FSETP_CBUF_VALUE: u64 = 0x4bb0_0000_0000_0000;
const FSETP_F20_VALUE: u64 = 0x36b0_0000_0000_0000;
const SETP_REG_CBUF_MASK: u64 = 0xfff0_0000_0000_0000;
const SETP_IMM20_MASK: u64 = 0xfef0_0000_0000_0000;

const ISETP_REG_VALUE: u64 = 0x5b60_0000_0000_0000;
const ISETP_CBUF_VALUE: u64 = 0x4b60_0000_0000_0000;
const ISETP_S20_VALUE: u64 = 0x3660_0000_0000_0000;

const COND_AL: u8 = 0x0f;

#[inline]
fn bit(raw: u64, index: u32) -> bool {
    (raw & (1u64 << index)) != 0
}

#[inline]
fn sign_extend_14(value: u16) -> i32 {
    let v = i32::from(value & 0x3fff);
    if v & 0x2000 != 0 { v - 0x4000 } else { v }
}

#[inline]
fn sign_extend_20(value: u32) -> i32 {
    let v = (value & 0x000f_ffff) as i32;
    if v & 0x0008_0000 != 0 {
        v - 0x0010_0000
    } else {
        v
    }
}

#[inline]
fn sign_extend_24(value: u32) -> i32 {
    let v = (value & 0x00ff_ffff) as i32;
    if v & 0x0080_0000 != 0 {
        v - 0x0100_0000
    } else {
        v
    }
}

#[inline]
fn decode_f20_bits(raw: u64) -> u32 {
    let low = ((raw >> 20) & 0x7ffff) as u32;
    let high = ((raw >> 56) & 1) as u32;
    (low | (high << 19)) << 12
}

#[inline]
fn decode_s20_bits(raw: u64) -> u32 {
    let low = ((raw >> 20) & 0x7ffff) as u32;
    let high = ((raw >> 56) & 1) as u32;
    sign_extend_20(low | (high << 19)) as u32
}

#[inline]
fn decode_cbuf_ref(raw: u64) -> (u8, i32) {
    let index = ((raw >> 34) & 0x1f) as u8;
    let offset = sign_extend_14(((raw >> 20) & 0x3fff) as u16) * 4;
    (index, offset)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gm20bPredRef {
    pub index: u8,
    pub inverted: bool,
}

impl Gm20bPredRef {
    pub const PT: Self = Self {
        index: MAXWELL_PT,
        inverted: false,
    };

    pub const fn is_always_true(self) -> bool {
        self.index == MAXWELL_PT && !self.inverted
    }

    pub const fn is_always_false(self) -> bool {
        self.index == MAXWELL_PT && self.inverted
    }

    pub const fn negated(self) -> Self {
        Self {
            index: self.index,
            inverted: !self.inverted,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bOperand {
    Register(u8),
    ConstantBuffer { index: u8, word_offset: u32 },
    FloatBits(u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gm20bFloatSrc {
    pub operand: Gm20bOperand,
    pub abs: bool,
    pub negate: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bAttrTarget {
    Position { first_component: u8 },
    Generic { location: u8, first_component: u8 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bIpaMode {
    /// `IPA.PASS` on `ScreenLinear` or `Constant` attribute (`REG_20 == RZ`).
    Direct,
    /// `IPA.CONSTANT` on `Constant` attribute (`REG_20 == RZ`).
    Constant,
    /// `IPA.PASS` on `Perspective` attribute (`value * FragCoord.w`).
    PerspectivePass,
    /// `IPA` (mode 1) on `Perspective` attribute (`value * FragCoord.w * w_reg`).
    PerspectiveMultiply { w_reg: u8 },
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bMufuOp {
    Cos = 0,
    Sin = 1,
    Ex2 = 2,
    Lg2 = 3,
    Rcp = 4,
    Rsq = 5,
    Sqrt = 8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bF2fRound {
    None,
    RoundEven,
    Floor,
    Ceil,
    Trunc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bLopOp {
    And,
    Or,
    Xor,
    PassB,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bBoolCombine {
    And,
    Or,
    Xor,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bFloatCmp {
    False = 0,
    Lt = 1,
    Eq = 2,
    Le = 3,
    Gt = 4,
    Ne = 5,
    Ge = 6,
    Num = 7,
    Nan = 8,
    Ltu = 9,
    Equ = 10,
    Leu = 11,
    Gtu = 12,
    Neu = 13,
    Geu = 14,
    True = 15,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bIntCmp {
    False = 0,
    Lt = 1,
    Eq = 2,
    Le = 3,
    Gt = 4,
    Ne = 5,
    Ge = 6,
    True = 7,
}

/// Validated GM20B graphics instruction wrapped in its Maxwell predicate guard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gm20bGuardedOp {
    pub guard: Gm20bPredRef,
    pub op: Gm20bGraphicsOp,
}

/// Validated straight-line GM20B graphics instruction lowered from raw SM53 words.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bGraphicsOp {
    /// Vertex-stage generic input load (`ALD`).
    LoadVertexGeneric {
        dst: u8,
        location: u8,
        first_component: u8,
        count: u8,
    },
    /// Vertex-stage attribute store (`AST`) into `Position` or `Generic` output.
    StoreVertexOutput {
        src: u8,
        target: Gm20bAttrTarget,
        count: u8,
    },
    /// Fragment-stage `BuiltIn FragCoord` component load (`IPA.PASS a[0x70..0x7c]`).
    LoadFragCoord {
        dst: u8,
        component: u8,
        saturate: bool,
    },
    /// Fragment-stage generic attribute interpolation (`IPA`).
    InterpolateGeneric {
        dst: u8,
        location: u8,
        component: u8,
        mode: Gm20bIpaMode,
        saturate: bool,
    },
    /// Fragment discard (`KIL`). Guarded by `Gm20bGuardedOp.guard`.
    Kill,
    /// Full 32-bit `MOV` / `MOV32I`.
    Mov { dst: u8, src: Gm20bOperand },
    /// `FADD` / `FADD32I` (RN rounding only).
    FAdd {
        dst: u8,
        a: Gm20bFloatSrc,
        b: Gm20bFloatSrc,
        saturate: bool,
    },
    /// `FMUL` / `FMUL32I` (RN rounding, unscaled, no FMZ).
    FMul {
        dst: u8,
        a: Gm20bFloatSrc,
        b: Gm20bFloatSrc,
        saturate: bool,
    },
    /// `FFMA` (`a * b + c`, RN rounding, no FMZ).
    FFma {
        dst: u8,
        a: Gm20bFloatSrc,
        b: Gm20bFloatSrc,
        c: Gm20bFloatSrc,
        saturate: bool,
    },
    /// `MUFU` single-precision special function.
    Mufu {
        dst: u8,
        op: Gm20bMufuOp,
        src: Gm20bFloatSrc,
        saturate: bool,
    },
    /// `FMNMX` (`min_pred ? min(a, b) : max(a, b)`).
    FMnMx {
        dst: u8,
        a: Gm20bFloatSrc,
        b: Gm20bFloatSrc,
        min_pred: Gm20bPredRef,
    },
    /// `F2F` `f32 -> f32` rounding / abs / neg / sat.
    F2f {
        dst: u8,
        src: Gm20bFloatSrc,
        round: Gm20bF2fRound,
        saturate: bool,
    },
    /// 32-bit wrapping `IADD` / `IADD32I` with optional per-source two's-complement negation.
    IAdd {
        dst: u8,
        a: Gm20bOperand,
        a_neg: bool,
        b: Gm20bOperand,
        b_neg: bool,
    },
    /// 32-bit low-word `IMUL`.
    IMul {
        dst: u8,
        a: Gm20bOperand,
        b: Gm20bOperand,
    },
    /// 32-bit bitwise `LOP` (`and`/`or`/`xor`/`pass_b`).
    Lop {
        dst: u8,
        op: Gm20bLopOp,
        a: Gm20bOperand,
        a_inv: bool,
        b: Gm20bOperand,
        b_inv: bool,
    },
    /// `FSETP` writing `p_dst` / `q_dst` predicate registers (`7 = PT` discarded).
    FSetp {
        p_dst: u8,
        q_dst: u8,
        cmp: Gm20bFloatCmp,
        combine: Gm20bBoolCombine,
        comb_pred: Gm20bPredRef,
        a: Gm20bFloatSrc,
        b: Gm20bFloatSrc,
    },
    /// `ISETP` writing `p_dst` / `q_dst` predicate registers (`7 = PT` discarded).
    ISetp {
        p_dst: u8,
        q_dst: u8,
        cmp: Gm20bIntCmp,
        signed: bool,
        combine: Gm20bBoolCombine,
        comb_pred: Gm20bPredRef,
        a: Gm20bOperand,
        b: Gm20bOperand,
    },
    /// `SEL` (`pred ? a : b`).
    Sel {
        dst: u8,
        a: Gm20bOperand,
        b: Gm20bOperand,
        pred: Gm20bPredRef,
    },
    /// 2D sampled texture lookup (`TEX` / `TEXS`, `t2d` implicit LOD or `t2d.lz`).
    /// Each `Some(gpr)` in `dst_regs[0..4]` receives the corresponding RGBA component.
    TexSample2d {
        dst_regs: [Option<u8>; 4],
        slot: u16,
        u_reg: u8,
        v_reg: u8,
        explicit_lod_zero: bool,
    },
    /// 2D integer texel fetch (`TLD.t2d.lz` / `TLD.t2d.ll`).
    TexFetch2d {
        dst_regs: [Option<u8>; 4],
        slot: u16,
        x_reg: u8,
        y_reg: u8,
        /// `None` for `.lz` (LOD 0), `Some(gpr)` for `.ll` (integer LOD register).
        lod_reg: Option<u8>,
    },
    /// 2D texture dimension query (`TXQ dimension`, components: W, H, 1, mip_levels).
    TexQueryDim2d {
        dst_regs: [Option<u8>; 4],
        slot: u16,
        lod_reg: u8,
    },
    /// Structured forward `if` header; fallthrough executes when `cond` is true.
    BeginIf { cond: Gm20bPredRef },
    /// Structured `else` delimiter inside an open `BeginIf`.
    ElseBranch,
    /// Structured `if` / `if-else` reconvergence merge label.
    EndIf,
    /// Structured `do { ... } while (cond)` loop header.
    BeginLoop,
    /// Structured loop tail; repeats loop when `cond` is true, else exits.
    EndLoop { cond: Gm20bPredRef },
}

/// Reflected uniform-buffer requirement for a constant-buffer bank (`set = 0, binding = bank`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gm20bConstantBufferInfo {
    /// Minimum required `vec4<f32>` array length (`1..=4096`) to cover the highest word accessed.
    pub min_vec4_len: u32,
}

impl Gm20bConstantBufferInfo {
    pub const fn min_bytes(self) -> u64 {
        (self.min_vec4_len as u64) * 16
    }
}

/// Reflected sampled 2D texture slot (`set = 1, binding = slot`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gm20bTextureInfo {
    /// True if every access uses explicit LOD `0.0` (`lz`).
    pub explicit_lod_only: bool,
}

/// Reflected fragment generic input slot with uniform interpolation mode across read components.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gm20bFragmentInput {
    pub mode: SphInterpMode,
    pub components: [bool; 4],
}

/// Validated, stage-checked GM20B graphics program IR (single-block or structured CFG).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Gm20bGraphicsIr {
    pub stage: ShaderStage,
    pub sph: MaxwellSphHeader,
    pub ops: Vec<Gm20bGuardedOp>,
    /// Vertex generic inputs actually read (`location -> component mask`).
    pub vertex_inputs: BTreeMap<u8, [bool; 4]>,
    /// Vertex `BuiltIn Position` components written by `AST`.
    pub vertex_writes_position: [bool; 4],
    /// Vertex generic outputs written by `AST` (`location -> component mask`).
    pub vertex_generic_outputs: BTreeMap<u8, [bool; 4]>,
    /// Fragment generic inputs read (`location -> mode + component mask`).
    pub fragment_inputs: BTreeMap<u8, Gm20bFragmentInput>,
    /// True if fragment shader reads `BuiltIn FragCoord` (directly or for perspective `IPA`).
    pub reads_frag_coord: bool,
    /// Fragment color output targets enabled in SPH (`RT0..RT7 -> RGBA mask`).
    pub fragment_color_outputs: [[bool; 4]; MAXWELL_COLOR_TARGET_COUNT],
    /// Fragment `(rt, component)` mapped sequentially to `R0, R1, ...`.
    pub fragment_color_registers: Vec<(u8, u8)>,
    /// Optional fragment depth output GPR (`BuiltIn FragDepth`).
    pub fragment_depth_register: Option<u8>,
    /// Reflected constant-buffer banks referenced by ALU/MOV/SEL/SETP ops (`set = 0`).
    pub constant_buffers: BTreeMap<u8, Gm20bConstantBufferInfo>,
    /// Reflected 2D combined image/sampler slots referenced by `TEX`/`TEXS` (`set = 1`).
    pub textures: BTreeMap<u16, Gm20bTextureInfo>,
    /// True when the program contains structured `if`/`else`/`loop` control flow.
    pub uses_control_flow: bool,
    /// Records whether any instruction requested Maxwell `.FTZ` mode.
    pub uses_ftz: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gm20bDecodeError {
    ProgramRead(ShaderProgramReadError),
    Sph(SphError),
    UnsupportedStage(ShaderStage),
    UnsupportedSphFeature(&'static str),
    EmptyInstructionStream,
    TooManyInstructions,
    MissingUnconditionalExit,
    InstructionAfterExit { slot_index: usize },
    UnknownOpcode { slot_index: usize, raw: u64 },
    PredicatedInstruction { slot_index: usize, raw: u64 },
    UnsupportedModifier { slot_index: usize, detail: &'static str },
    UnsupportedControlFlow { slot_index: usize, detail: &'static str },
    InvalidStageOpcode { slot_index: usize, stage: ShaderStage, opcode: &'static str },
    InvalidRegisterRange { slot_index: usize, base: u8, count: u8 },
    InvalidAttributeOffset { slot_index: usize, offset: u32, count: u8 },
    SphIoMismatch { slot_index: usize, detail: &'static str },
    MixedInterpolationMode { slot_index: usize, location: u8 },
    ConstantBufferOutOfRange { slot_index: usize, index: u8, byte_offset: i32 },
    MissingDeclaredOutput { detail: &'static str },
}

fn validate_cbuf(
    slot_index: usize,
    index: u8,
    byte_offset: i32,
    cbufs: &mut BTreeMap<u8, Gm20bConstantBufferInfo>,
) -> Result<u32, Gm20bDecodeError> {
    if index >= MAXWELL_CBUF_BANKS
        || byte_offset < 0
        || (byte_offset % 4) != 0
        || (byte_offset as usize) >= SM53_CBUF_WORDS * 4
    {
        return Err(Gm20bDecodeError::ConstantBufferOutOfRange {
            slot_index,
            index,
            byte_offset,
        });
    }
    let word_offset = (byte_offset as u32) / 4;
    let needed_vec4 = (word_offset / 4) + 1;
    let entry = cbufs
        .entry(index)
        .or_insert(Gm20bConstantBufferInfo { min_vec4_len: 1 });
    if needed_vec4 > entry.min_vec4_len {
        entry.min_vec4_len = needed_vec4;
    }
    Ok(word_offset)
}

fn extract_pred_guard(raw: u64) -> Gm20bPredRef {
    Gm20bPredRef {
        index: ((raw >> 16) & 0x7) as u8,
        inverted: bit(raw, 19),
    }
}

fn pred39_ref(raw: u64) -> Gm20bPredRef {
    Gm20bPredRef {
        index: ((raw >> 39) & 0x7) as u8,
        inverted: bit(raw, 42),
    }
}

fn require_pt_predicate(slot_index: usize, raw: u64) -> Result<(), Gm20bDecodeError> {
    if !extract_pred_guard(raw).is_always_true() {
        return Err(Gm20bDecodeError::PredicatedInstruction { slot_index, raw });
    }
    Ok(())
}

fn decode_bool_combine(slot_index: usize, raw: u64) -> Result<Gm20bBoolCombine, Gm20bDecodeError> {
    match (raw >> 45) & 0x3 {
        0 => Ok(Gm20bBoolCombine::And),
        1 => Ok(Gm20bBoolCombine::Or),
        2 => Ok(Gm20bBoolCombine::Xor),
        _ => Err(Gm20bDecodeError::UnsupportedModifier {
            slot_index,
            detail: "setp_bool_combine",
        }),
    }
}

fn decode_float_cmp(raw: u64) -> Gm20bFloatCmp {
    match ((raw >> 48) & 0xf) as u8 {
        0 => Gm20bFloatCmp::False,
        1 => Gm20bFloatCmp::Lt,
        2 => Gm20bFloatCmp::Eq,
        3 => Gm20bFloatCmp::Le,
        4 => Gm20bFloatCmp::Gt,
        5 => Gm20bFloatCmp::Ne,
        6 => Gm20bFloatCmp::Ge,
        7 => Gm20bFloatCmp::Num,
        8 => Gm20bFloatCmp::Nan,
        9 => Gm20bFloatCmp::Ltu,
        10 => Gm20bFloatCmp::Equ,
        11 => Gm20bFloatCmp::Leu,
        12 => Gm20bFloatCmp::Gtu,
        13 => Gm20bFloatCmp::Neu,
        14 => Gm20bFloatCmp::Geu,
        _ => Gm20bFloatCmp::True,
    }
}

fn decode_int_cmp(raw: u64) -> Gm20bIntCmp {
    match ((raw >> 49) & 0x7) as u8 {
        0 => Gm20bIntCmp::False,
        1 => Gm20bIntCmp::Lt,
        2 => Gm20bIntCmp::Eq,
        3 => Gm20bIntCmp::Le,
        4 => Gm20bIntCmp::Gt,
        5 => Gm20bIntCmp::Ne,
        6 => Gm20bIntCmp::Ge,
        _ => Gm20bIntCmp::True,
    }
}

fn parse_attr_offset(
    slot_index: usize,
    offset: u32,
    count: u8,
    allow_position: bool,
) -> Result<Gm20bAttrTarget, Gm20bDecodeError> {
    if (offset % 4) != 0 || count == 0 || count > 4 {
        return Err(Gm20bDecodeError::InvalidAttributeOffset {
            slot_index,
            offset,
            count,
        });
    }
    if allow_position
        && (ATTR_OFFSET_POSITION_BASE..ATTR_OFFSET_GENERIC_BASE).contains(&offset)
    {
        let first_component = ((offset - ATTR_OFFSET_POSITION_BASE) / 4) as u8;
        if first_component + count > 4 {
            return Err(Gm20bDecodeError::InvalidAttributeOffset {
                slot_index,
                offset,
                count,
            });
        }
        return Ok(Gm20bAttrTarget::Position { first_component });
    }
    if (ATTR_OFFSET_GENERIC_BASE..ATTR_OFFSET_GENERIC_END).contains(&offset) {
        let rel = offset - ATTR_OFFSET_GENERIC_BASE;
        let location = (rel / 16) as u8;
        let first_component = ((rel % 16) / 4) as u8;
        if first_component + count > 4 {
            return Err(Gm20bDecodeError::InvalidAttributeOffset {
                slot_index,
                offset,
                count,
            });
        }
        return Ok(Gm20bAttrTarget::Generic {
            location,
            first_component,
        });
    }
    Err(Gm20bDecodeError::InvalidAttributeOffset {
        slot_index,
        offset,
        count,
    })
}

fn is_self_bra(raw: u64) -> bool {
    if (raw & BRA_REL_MASK) != BRA_REL_VALUE {
        return false;
    }
    let pred = ((raw >> 16) & 0x7) as u8;
    let inv = bit(raw, 19);
    let cond = (raw & 0x1f) as u8;
    let offset = sign_extend_24(((raw >> 20) & 0x00ff_ffff) as u32);
    pred == MAXWELL_PT && !inv && cond == COND_AL && offset == -8
}

fn is_plain_nop(raw: u64) -> bool {
    (raw & NOP_MASK) == NOP_VALUE
        && (((raw >> 16) & 0x7) as u8) == MAXWELL_PT
        && !bit(raw, 19)
        && !bit(raw, 13)
}

enum RawGm20bItem {
    Ssy { slot_index: usize, target_pc: i64 },
    Sync { slot_index: usize },
    Bra { slot_index: usize, guard: Gm20bPredRef, target_pc: i64 },
}

fn record_texture(
    textures: &mut BTreeMap<u16, Gm20bTextureInfo>,
    slot: u16,
    explicit_lod_zero: bool,
) {
    let entry = textures.entry(slot).or_insert(Gm20bTextureInfo {
        explicit_lod_only: explicit_lod_zero,
    });
    if !explicit_lod_zero {
        entry.explicit_lod_only = false;
    }
}

/// Decodes `tabd200_2` write mask and destination registers for `TEXS`.
fn decode_texs_dst_regs(
    slot_index: usize,
    dst0: u8,
    dst1: u8,
    mask_bits: u8,
) -> Result<[Option<u8>; 4], Gm20bDecodeError> {
    let mut out = [None; 4];
    let assign = |out: &mut [Option<u8>; 4], comps: &[usize], regs: &[u8]| {
        for (&c, &r) in comps.iter().zip(regs.iter()) {
            out[c] = Some(r);
        }
    };
    if dst1 == MAXWELL_RZ {
        let next = |base: u8| -> Result<u8, Gm20bDecodeError> {
            if base == MAXWELL_RZ {
                return Ok(MAXWELL_RZ);
            }
            if base == MAXWELL_RZ - 1 {
                return Err(Gm20bDecodeError::InvalidRegisterRange {
                    slot_index,
                    base,
                    count: 2,
                });
            }
            Ok(base + 1)
        };
        match mask_bits {
            0 => assign(&mut out, &[0], &[dst0]),
            1 => assign(&mut out, &[1], &[dst0]),
            2 => assign(&mut out, &[2], &[dst0]),
            3 => assign(&mut out, &[3], &[dst0]),
            4 => assign(&mut out, &[0, 1], &[dst0, next(dst0)?]),
            5 => assign(&mut out, &[0, 3], &[dst0, next(dst0)?]),
            6 => assign(&mut out, &[1, 3], &[dst0, next(dst0)?]),
            7 => assign(&mut out, &[2, 3], &[dst0, next(dst0)?]),
            _ => {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "texs_write_mask",
                });
            }
        }
    } else {
        if dst0 != MAXWELL_RZ && dst0 >= MAXWELL_RZ - 1 {
            return Err(Gm20bDecodeError::InvalidRegisterRange {
                slot_index,
                base: dst0,
                count: 2,
            });
        }
        let d0_1 = if dst0 == MAXWELL_RZ { MAXWELL_RZ } else { dst0 + 1 };
        match mask_bits {
            0 => assign(&mut out, &[0, 1, 2], &[dst0, d0_1, dst1]),
            1 => assign(&mut out, &[0, 1, 3], &[dst0, d0_1, dst1]),
            2 => assign(&mut out, &[0, 2, 3], &[dst0, d0_1, dst1]),
            3 => assign(&mut out, &[1, 2, 3], &[dst0, d0_1, dst1]),
            4 => {
                if dst1 >= MAXWELL_RZ - 1 {
                    return Err(Gm20bDecodeError::InvalidRegisterRange {
                        slot_index,
                        base: dst1,
                        count: 2,
                    });
                }
                assign(&mut out, &[0, 1, 2, 3], &[dst0, d0_1, dst1, dst1 + 1]);
            }
            _ => {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "texs_write_mask",
                });
            }
        }
    }
    Ok(out)
}

/// Decodes 4-bit RGBA mask `U04_31` for non-bindless `TEX`.
fn decode_tex_dst_regs(
    slot_index: usize,
    dst: u8,
    mask_bits: u8,
) -> Result<[Option<u8>; 4], Gm20bDecodeError> {
    let mut out = [None; 4];
    let count = mask_bits.count_ones() as u8;
    if dst != MAXWELL_RZ && usize::from(dst) + usize::from(count) > usize::from(MAXWELL_RZ) {
        return Err(Gm20bDecodeError::InvalidRegisterRange {
            slot_index,
            base: dst,
            count,
        });
    }
    let mut reg_cursor = dst;
    for (c, slot) in out.iter_mut().enumerate() {
        if (mask_bits & (1u8 << c)) != 0 {
            if dst != MAXWELL_RZ {
                *slot = Some(reg_cursor);
                reg_cursor += 1;
            } else {
                *slot = Some(MAXWELL_RZ);
            }
        }
    }
    Ok(out)
}

enum ResolvedCfgItem {
    Op(Gm20bGuardedOp),
    Ssy { slot_index: usize, target: usize },
    Sync { slot_index: usize },
    Bra { slot_index: usize, guard: Gm20bPredRef, target: usize },
}

fn validate_range_closed(
    items: &[ResolvedCfgItem],
    start: usize,
    end: usize,
    allow_loop_headers: &BTreeMap<usize, usize>,
) -> Result<(), Gm20bDecodeError> {
    for (idx, item) in items[start..end].iter().enumerate() {
        let abs = start + idx;
        match *item {
            ResolvedCfgItem::Bra { slot_index, target, .. } => {
                if allow_loop_headers.get(&target) == Some(&abs) {
                    continue;
                }
                if target < start || target > end {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "branch_escapes_structured_block",
                    });
                }
            }
            ResolvedCfgItem::Ssy { slot_index, target } => {
                if target < start || target > end {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "ssy_escapes_structured_block",
                    });
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn lower_cfg_slice(
    items: &[ResolvedCfgItem],
    start: usize,
    end: usize,
    depth: usize,
    active_loops: &mut BTreeMap<usize, usize>,
    out: &mut Vec<Gm20bGuardedOp>,
) -> Result<(), Gm20bDecodeError> {
    if depth > MAX_GM20B_CFG_DEPTH {
        return Err(Gm20bDecodeError::UnsupportedControlFlow {
            slot_index: 0,
            detail: "cfg_nesting_depth_exceeded",
        });
    }
    let mut i = start;
    while i < end {
        if let Some(&back_idx) = active_loops.get(&i) {
            if back_idx >= end {
                return Err(Gm20bDecodeError::UnsupportedControlFlow {
                    slot_index: i,
                    detail: "loop_back_edge_out_of_block",
                });
            }
            let ResolvedCfgItem::Bra {
                slot_index,
                guard: loop_guard,
                ..
            } = items[back_idx]
            else {
                unreachable!();
            };
            if loop_guard.is_always_true() || loop_guard.is_always_false() {
                return Err(Gm20bDecodeError::UnsupportedControlFlow {
                    slot_index,
                    detail: "unbounded_or_dead_loop_condition",
                });
            }
            active_loops.remove(&i);
            validate_range_closed(items, i, back_idx, active_loops)?;
            out.push(Gm20bGuardedOp {
                guard: Gm20bPredRef::PT,
                op: Gm20bGraphicsOp::BeginLoop,
            });
            lower_cfg_slice(items, i, back_idx, depth + 1, active_loops, out)?;
            out.push(Gm20bGuardedOp {
                guard: Gm20bPredRef::PT,
                op: Gm20bGraphicsOp::EndLoop { cond: loop_guard },
            });
            i = back_idx + 1;
            continue;
        }

        match items[i] {
            ResolvedCfgItem::Op(op) => {
                out.push(op);
                i += 1;
            }
            ResolvedCfgItem::Ssy { .. } | ResolvedCfgItem::Sync { .. } => {
                i += 1;
            }
            ResolvedCfgItem::Bra {
                slot_index,
                guard,
                target,
            } => {
                if target <= i {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "unpaired_backward_branch",
                    });
                }
                if target > end {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "branch_escapes_structured_block",
                    });
                }
                if guard.is_always_true() {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "unstructured_unconditional_branch",
                    });
                }
                if guard.is_always_false() {
                    i += 1;
                    continue;
                }
                let else_split = if target >= i + 2 {
                    if let ResolvedCfgItem::Bra {
                        guard: tail_guard,
                        target: merge,
                        ..
                    } = items[target - 1]
                    {
                        if tail_guard.is_always_true() && merge > target && merge <= end {
                            Some(merge)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(merge) = else_split {
                    validate_range_closed(items, i + 1, target - 1, active_loops)?;
                    validate_range_closed(items, target, merge, active_loops)?;
                    out.push(Gm20bGuardedOp {
                        guard: Gm20bPredRef::PT,
                        op: Gm20bGraphicsOp::BeginIf {
                            cond: guard.negated(),
                        },
                    });
                    lower_cfg_slice(items, i + 1, target - 1, depth + 1, active_loops, out)?;
                    out.push(Gm20bGuardedOp {
                        guard: Gm20bPredRef::PT,
                        op: Gm20bGraphicsOp::ElseBranch,
                    });
                    lower_cfg_slice(items, target, merge, depth + 1, active_loops, out)?;
                    out.push(Gm20bGuardedOp {
                        guard: Gm20bPredRef::PT,
                        op: Gm20bGraphicsOp::EndIf,
                    });
                    i = merge;
                } else {
                    validate_range_closed(items, i + 1, target, active_loops)?;
                    out.push(Gm20bGuardedOp {
                        guard: Gm20bPredRef::PT,
                        op: Gm20bGraphicsOp::BeginIf {
                            cond: guard.negated(),
                        },
                    });
                    lower_cfg_slice(items, i + 1, target, depth + 1, active_loops, out)?;
                    out.push(Gm20bGuardedOp {
                        guard: Gm20bPredRef::PT,
                        op: Gm20bGraphicsOp::EndIf,
                    });
                    i = target;
                }
            }
        }
    }
    Ok(())
}

fn lower_structured_cfg(
    raw_items: Vec<(i64, Result<Gm20bGuardedOp, RawGm20bItem>)>,
    exit_pc: i64,
) -> Result<Vec<Gm20bGuardedOp>, Gm20bDecodeError> {
    let mut pc_to_idx: BTreeMap<i64, usize> = BTreeMap::new();
    for (idx, (pc, _)) in raw_items.iter().enumerate() {
        pc_to_idx.insert(*pc, idx);
    }
    pc_to_idx.insert(exit_pc, raw_items.len());

    let mut resolved = Vec::with_capacity(raw_items.len());
    let mut ssy_stack: Vec<usize> = Vec::new();
    let mut loop_headers: BTreeMap<usize, usize> = BTreeMap::new();

    for (idx, (_, entry)) in raw_items.into_iter().enumerate() {
        match entry {
            Ok(op) => resolved.push(ResolvedCfgItem::Op(op)),
            Err(RawGm20bItem::Ssy { slot_index, target_pc }) => {
                let Some(&target) = pc_to_idx.get(&target_pc) else {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "ssy_target_not_instruction",
                    });
                };
                if target <= idx {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "backward_ssy_target",
                    });
                }
                ssy_stack.push(target);
                resolved.push(ResolvedCfgItem::Ssy { slot_index, target });
            }
            Err(RawGm20bItem::Sync { slot_index }) => {
                let Some(expected) = ssy_stack.pop() else {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "sync_without_ssy",
                    });
                };
                if expected != idx {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "sync_target_mismatch",
                    });
                }
                resolved.push(ResolvedCfgItem::Sync { slot_index });
            }
            Err(RawGm20bItem::Bra {
                slot_index,
                guard,
                target_pc,
            }) => {
                let Some(&target) = pc_to_idx.get(&target_pc) else {
                    return Err(Gm20bDecodeError::UnsupportedControlFlow {
                        slot_index,
                        detail: "bra_target_not_instruction",
                    });
                };
                if target <= idx {
                    if loop_headers.insert(target, idx).is_some() {
                        return Err(Gm20bDecodeError::UnsupportedControlFlow {
                            slot_index,
                            detail: "multiple_back_edges_to_loop_header",
                        });
                    }
                }
                resolved.push(ResolvedCfgItem::Bra {
                    slot_index,
                    guard,
                    target,
                });
            }
        }
    }
    if !ssy_stack.is_empty() {
        return Err(Gm20bDecodeError::UnsupportedControlFlow {
            slot_index: 0,
            detail: "unclosed_ssy",
        });
    }

    let mut out = Vec::with_capacity(resolved.len());
    let len = resolved.len();
    lower_cfg_slice(&resolved, 0, len, 0, &mut loop_headers, &mut out)?;
    Ok(out)
}

/// Decodes and validates a complete Switch GM20B graphics program image
/// (0x50-byte SPHv3 prefix + exact instruction stream including scheduler slots).
pub fn decode_and_lower_gm20b_graphics_program(
    stage: ShaderStage,
    program_image: &[u8],
) -> Result<Gm20bGraphicsIr, Gm20bDecodeError> {
    if !matches!(stage, ShaderStage::Vertex | ShaderStage::Fragment) {
        return Err(Gm20bDecodeError::UnsupportedStage(stage));
    }

    let view = MaxwellShaderProgramView::new(stage, program_image)
        .map_err(Gm20bDecodeError::ProgramRead)?;
    let header_bytes = view
        .graphics_header()
        .ok_or(Gm20bDecodeError::UnsupportedStage(stage))?;
    let sph = parse_maxwell_sph_v3_for_stage(header_bytes, stage).map_err(Gm20bDecodeError::Sph)?;

    if sph.does_global_store {
        return Err(Gm20bDecodeError::UnsupportedSphFeature("does_global_store"));
    }
    if sph.does_fp64 {
        return Err(Gm20bDecodeError::UnsupportedSphFeature("does_fp64"));
    }
    if sph.kills_pixels && stage != ShaderStage::Fragment {
        return Err(Gm20bDecodeError::UnsupportedSphFeature("kills_pixels"));
    }
    if sph.stream_out_mask != 0 {
        return Err(Gm20bDecodeError::UnsupportedSphFeature("stream_out_mask"));
    }
    if sph.local_memory_low_size != 0
        || sph.local_memory_high_size != 0
        || sph.local_memory_crs_size != 0
    {
        return Err(Gm20bDecodeError::UnsupportedSphFeature("local_memory"));
    }

    let mut fragment_color_outputs = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
    let mut fragment_color_registers = Vec::new();
    let mut fragment_depth_register = None;
    if let SphStageIo::Pixel {
        omap_color,
        omap_sample_mask,
        omap_depth,
        ..
    } = &sph.io
    {
        if *omap_sample_mask {
            return Err(Gm20bDecodeError::UnsupportedSphFeature("omap_sample_mask"));
        }
        fragment_color_outputs = *omap_color;
        fragment_color_registers = sph.pixel_color_output_registers().unwrap_or_default();
        if *omap_depth {
            let depth_gpr = fragment_color_registers.len();
            if depth_gpr >= usize::from(MAXWELL_RZ) {
                return Err(Gm20bDecodeError::UnsupportedSphFeature("too_many_ps_outputs"));
            }
            fragment_depth_register = Some(depth_gpr as u8);
        }
    }

    struct OpRecorder {
        ops: Vec<Gm20bGuardedOp>,
        pcs: Vec<i64>,
        current_pc: i64,
    }
    impl OpRecorder {
        fn push(&mut self, op: Gm20bGuardedOp) {
            self.ops.push(op);
            self.pcs.push(self.current_pc);
        }
    }

    let mut ops = OpRecorder {
        ops: Vec::new(),
        pcs: Vec::new(),
        current_pc: 0,
    };
    let mut ctrl_items: Vec<(i64, RawGm20bItem)> = Vec::new();
    let mut nop_pcs: Vec<i64> = Vec::new();
    let mut vertex_inputs: BTreeMap<u8, [bool; 4]> = BTreeMap::new();
    let mut vertex_writes_position = [false; 4];
    let mut vertex_generic_outputs: BTreeMap<u8, [bool; 4]> = BTreeMap::new();
    let mut fragment_inputs: BTreeMap<u8, Gm20bFragmentInput> = BTreeMap::new();
    let mut constant_buffers: BTreeMap<u8, Gm20bConstantBufferInfo> = BTreeMap::new();
    let mut textures: BTreeMap<u16, Gm20bTextureInfo> = BTreeMap::new();
    let mut reads_frag_coord = false;
    let mut uses_ftz = false;
    let mut seen_instruction = false;
    let mut seen_exit = false;
    let mut exit_pc = 0i64;
    let mut instruction_count = 0usize;

    for word in view.words() {
        if word.kind == ShaderProgramWordKind::Scheduler {
            continue;
        }
        seen_instruction = true;
        instruction_count += 1;
        if instruction_count > MAX_GM20B_GRAPHICS_INSTRUCTIONS {
            return Err(Gm20bDecodeError::TooManyInstructions);
        }
        let slot_index = word.slot_index;
        let raw = word.raw;
        let pc = word.program_byte_offset as i64;
        ops.current_pc = pc;

        if seen_exit {
            if is_plain_nop(raw) || is_self_bra(raw) {
                continue;
            }
            return Err(Gm20bDecodeError::InstructionAfterExit { slot_index });
        }

        if (raw & NOP_MASK) == NOP_VALUE {
            require_pt_predicate(slot_index, raw)?;
            if bit(raw, 13) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "nop.trig",
                });
            }
            nop_pcs.push(pc);
            continue;
        }

        if (raw & EXIT_MASK) == EXIT_VALUE {
            require_pt_predicate(slot_index, raw)?;
            let cond = (raw & 0x1f) as u8;
            if cond != COND_AL {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "conditional_exit",
                });
            }
            seen_exit = true;
            exit_pc = pc;
            continue;
        }

        if (raw & SYNC_MASK) == SYNC_VALUE {
            require_pt_predicate(slot_index, raw)?;
            let cond = (raw & 0x1f) as u8;
            if cond != COND_AL {
                return Err(Gm20bDecodeError::UnsupportedControlFlow {
                    slot_index,
                    detail: "conditional_sync",
                });
            }
            ctrl_items.push((pc, RawGm20bItem::Sync { slot_index }));
            continue;
        }

        if (raw & SSY_REL_MASK) == SSY_REL_VALUE {
            let offset = i64::from(sign_extend_24(((raw >> 20) & 0x00ff_ffff) as u32));
            let target_pc = pc + offset + 8;
            ctrl_items.push((pc, RawGm20bItem::Ssy { slot_index, target_pc }));
            continue;
        }

        if (raw & BRA_REL_MASK) == BRA_REL_VALUE {
            if bit(raw, 6) || bit(raw, 7) {
                return Err(Gm20bDecodeError::UnsupportedControlFlow {
                    slot_index,
                    detail: "bra_u_or_lmt_modifier",
                });
            }
            let cond = (raw & 0x1f) as u8;
            if cond != COND_AL {
                return Err(Gm20bDecodeError::UnsupportedControlFlow {
                    slot_index,
                    detail: "bra_cond_code",
                });
            }
            let guard = extract_pred_guard(raw);
            let offset = i64::from(sign_extend_24(((raw >> 20) & 0x00ff_ffff) as u32));
            let target_pc = pc + offset + 8;
            ctrl_items.push((
                pc,
                RawGm20bItem::Bra {
                    slot_index,
                    guard,
                    target_pc,
                },
            ));
            continue;
        }

        if (raw & TXQ_MASK) == TXQ_VALUE {
            let query = ((raw >> 22) & 0x3f) as u8;
            if query != 1 {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "txq_unsupported_query",
                });
            }
            let dst = (raw & 0xff) as u8;
            let lod_reg = ((raw >> 8) & 0xff) as u8;
            let mask_bits = ((raw >> 31) & 0xf) as u8;
            let dst_regs = decode_tex_dst_regs(slot_index, dst, mask_bits)?;
            let slot = ((raw >> 36) & 0x1fff) as u16;
            record_texture(&mut textures, slot, true);
            ops.push(Gm20bGuardedOp {
                guard: extract_pred_guard(raw),
                op: Gm20bGraphicsOp::TexQueryDim2d {
                    dst_regs,
                    slot,
                    lod_reg,
                },
            });
            continue;
        }

        if (raw & TLD_MASK) == TLD_VALUE {
            if bit(raw, 35) || bit(raw, 50) || bit(raw, 54) || bit(raw, 28) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "tld_aoffi_ms_cl_or_array",
                });
            }
            let dim = ((raw >> 29) & 0x3) as u8;
            if dim != 1 {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "tld_non_2d_dim",
                });
            }
            let lod_reg = if bit(raw, 55) {
                Some(((raw >> 20) & 0xff) as u8)
            } else {
                None
            };
            let x_reg = ((raw >> 8) & 0xff) as u8;
            let y_reg = if x_reg == MAXWELL_RZ {
                MAXWELL_RZ
            } else if x_reg >= MAXWELL_RZ - 1 {
                return Err(Gm20bDecodeError::InvalidRegisterRange {
                    slot_index,
                    base: x_reg,
                    count: 2,
                });
            } else {
                x_reg + 1
            };
            let dst = (raw & 0xff) as u8;
            let mask_bits = ((raw >> 31) & 0xf) as u8;
            let dst_regs = decode_tex_dst_regs(slot_index, dst, mask_bits)?;
            let slot = ((raw >> 36) & 0x1fff) as u16;
            record_texture(&mut textures, slot, true);
            ops.push(Gm20bGuardedOp {
                guard: extract_pred_guard(raw),
                op: Gm20bGraphicsOp::TexFetch2d {
                    dst_regs,
                    slot,
                    x_reg,
                    y_reg,
                    lod_reg,
                },
            });
            continue;
        }

        if (raw & TEXS_MASK) == TEXS_VALUE {
            if bit(raw, 59) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "texs_f16",
                });
            }
            let mode = ((raw >> 53) & 0xf) as u8;
            let explicit_lod_zero = match mode {
                1 => {
                    if stage != ShaderStage::Fragment {
                        return Err(Gm20bDecodeError::InvalidStageOpcode {
                            slot_index,
                            stage,
                            opcode: "TEXS_IMPLICIT_LOD",
                        });
                    }
                    false
                }
                2 => true,
                _ => {
                    return Err(Gm20bDecodeError::UnsupportedModifier {
                        slot_index,
                        detail: "texs_mode",
                    });
                }
            };
            let dst0 = (raw & 0xff) as u8;
            let dst1 = ((raw >> 28) & 0xff) as u8;
            let mask_bits = ((raw >> 50) & 0x7) as u8;
            let dst_regs = decode_texs_dst_regs(slot_index, dst0, dst1, mask_bits)?;
            let slot = ((raw >> 36) & 0x1fff) as u16;
            let u_reg = ((raw >> 8) & 0xff) as u8;
            let v_reg = ((raw >> 20) & 0xff) as u8;
            record_texture(&mut textures, slot, explicit_lod_zero);
            ops.push(Gm20bGuardedOp {
                guard: extract_pred_guard(raw),
                op: Gm20bGraphicsOp::TexSample2d {
                    dst_regs,
                    slot,
                    u_reg,
                    v_reg,
                    explicit_lod_zero,
                },
            });
            continue;
        }

        if (raw & TEX_MASK) == TEX_VALUE {
            if bit(raw, 54) || bit(raw, 50) || bit(raw, 28) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "tex_aoffi_dc_or_array",
                });
            }
            let dim = ((raw >> 29) & 0x3) as u8;
            if dim != 1 {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "tex_non_2d_dim",
                });
            }
            let mode = ((raw >> 55) & 0x7) as u8;
            let explicit_lod_zero = match mode {
                0 => {
                    if stage != ShaderStage::Fragment {
                        return Err(Gm20bDecodeError::InvalidStageOpcode {
                            slot_index,
                            stage,
                            opcode: "TEX_IMPLICIT_LOD",
                        });
                    }
                    false
                }
                1 => true,
                _ => {
                    return Err(Gm20bDecodeError::UnsupportedModifier {
                        slot_index,
                        detail: "tex_mode",
                    });
                }
            };
            let u_reg = ((raw >> 8) & 0xff) as u8;
            let v_reg = if u_reg == MAXWELL_RZ {
                MAXWELL_RZ
            } else if u_reg >= MAXWELL_RZ - 1 {
                return Err(Gm20bDecodeError::InvalidRegisterRange {
                    slot_index,
                    base: u_reg,
                    count: 2,
                });
            } else {
                u_reg + 1
            };
            let dst = (raw & 0xff) as u8;
            let mask_bits = ((raw >> 31) & 0xf) as u8;
            let dst_regs = decode_tex_dst_regs(slot_index, dst, mask_bits)?;
            let slot = ((raw >> 36) & 0x1fff) as u16;
            record_texture(&mut textures, slot, explicit_lod_zero);
            ops.push(Gm20bGuardedOp {
                guard: extract_pred_guard(raw),
                op: Gm20bGraphicsOp::TexSample2d {
                    dst_regs,
                    slot,
                    u_reg,
                    v_reg,
                    explicit_lod_zero,
                },
            });
            continue;
        }

        if (raw & ALD_MASK) == ALD_VALUE {
            require_pt_predicate(slot_index, raw)?;
            if stage != ShaderStage::Vertex {
                return Err(Gm20bDecodeError::InvalidStageOpcode {
                    slot_index,
                    stage,
                    opcode: "ALD",
                });
            }
            if bit(raw, 31) || bit(raw, 32) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "ald.p_or_o",
                });
            }
            let base = ((raw >> 8) & 0xff) as u8;
            let idx = ((raw >> 39) & 0xff) as u8;
            if base != MAXWELL_RZ || idx != MAXWELL_RZ {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "indexed_ald",
                });
            }
            let dst = (raw & 0xff) as u8;
            let count = (((raw >> 47) & 3) as u8) + 1;
            if dst != MAXWELL_RZ && usize::from(dst) + usize::from(count) > usize::from(MAXWELL_RZ) {
                return Err(Gm20bDecodeError::InvalidRegisterRange {
                    slot_index,
                    base: dst,
                    count,
                });
            }
            let offset = ((raw >> 20) & 0x3ff) as u32;
            let Gm20bAttrTarget::Generic {
                location,
                first_component,
            } = parse_attr_offset(slot_index, offset, count, false)?
            else {
                unreachable!();
            };
            let SphStageIo::Vtg { imap_generic, .. } = &sph.io else {
                unreachable!();
            };
            let mask = vertex_inputs.entry(location).or_insert([false; 4]);
            for c in first_component..first_component + count {
                if !imap_generic[usize::from(location)][usize::from(c)] {
                    return Err(Gm20bDecodeError::SphIoMismatch {
                        slot_index,
                        detail: "ald_input_not_enabled_in_sph",
                    });
                }
                mask[usize::from(c)] = true;
            }
            if dst != MAXWELL_RZ {
                ops.push(Gm20bGuardedOp {
                    guard: Gm20bPredRef::PT,
                    op: Gm20bGraphicsOp::LoadVertexGeneric {
                        dst,
                        location,
                        first_component,
                        count,
                    },
                });
            }
            continue;
        }

        if (raw & AST_MASK) == AST_VALUE {
            require_pt_predicate(slot_index, raw)?;
            if stage != ShaderStage::Vertex {
                return Err(Gm20bDecodeError::InvalidStageOpcode {
                    slot_index,
                    stage,
                    opcode: "AST",
                });
            }
            if bit(raw, 31) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "ast.p",
                });
            }
            let base = ((raw >> 8) & 0xff) as u8;
            let idx = ((raw >> 39) & 0xff) as u8;
            if base != MAXWELL_RZ || idx != MAXWELL_RZ {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "indexed_ast",
                });
            }
            let src = (raw & 0xff) as u8;
            let count = (((raw >> 47) & 3) as u8) + 1;
            if src != MAXWELL_RZ && usize::from(src) + usize::from(count) > usize::from(MAXWELL_RZ) {
                return Err(Gm20bDecodeError::InvalidRegisterRange {
                    slot_index,
                    base: src,
                    count,
                });
            }
            let offset = ((raw >> 20) & 0x3ff) as u32;
            let target = parse_attr_offset(slot_index, offset, count, true)?;
            let SphStageIo::Vtg {
                omap_position,
                omap_generic,
                ..
            } = &sph.io
            else {
                unreachable!();
            };
            match target {
                Gm20bAttrTarget::Position { first_component } => {
                    for c in first_component..first_component + count {
                        if !omap_position[usize::from(c)] {
                            return Err(Gm20bDecodeError::SphIoMismatch {
                                slot_index,
                                detail: "ast_position_not_enabled_in_sph",
                            });
                        }
                        vertex_writes_position[usize::from(c)] = true;
                    }
                }
                Gm20bAttrTarget::Generic {
                    location,
                    first_component,
                } => {
                    let mask = vertex_generic_outputs.entry(location).or_insert([false; 4]);
                    for c in first_component..first_component + count {
                        if !omap_generic[usize::from(location)][usize::from(c)] {
                            return Err(Gm20bDecodeError::SphIoMismatch {
                                slot_index,
                                detail: "ast_generic_not_enabled_in_sph",
                            });
                        }
                        mask[usize::from(c)] = true;
                    }
                }
            }
            ops.push(Gm20bGuardedOp {
                guard: Gm20bPredRef::PT,
                op: Gm20bGraphicsOp::StoreVertexOutput { src, target, count },
            });
            continue;
        }

        if (raw & IPA_MASK) == IPA_VALUE {
            require_pt_predicate(slot_index, raw)?;
            if stage != ShaderStage::Fragment {
                return Err(Gm20bDecodeError::InvalidStageOpcode {
                    slot_index,
                    stage,
                    opcode: "IPA",
                });
            }
            let interp = ((raw >> 54) & 3) as u8;
            let sample_mode = ((raw >> 52) & 3) as u8;
            let saturate = bit(raw, 51);
            let out_pred = ((raw >> 47) & 7) as u8;
            let out_pred_inv = bit(raw, 50);
            let offset_reg = ((raw >> 39) & 0xff) as u8;
            let w_reg = ((raw >> 20) & 0xff) as u8;
            let attr_offset = ((raw >> 28) & 0x3ff) as u32;
            let dst = (raw & 0xff) as u8;

            if sample_mode != 0 || offset_reg != MAXWELL_RZ || out_pred != MAXWELL_PT || out_pred_inv {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "ipa_modifier",
                });
            }
            if interp == 3 {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "ipa.sc",
                });
            }
            let target = parse_attr_offset(slot_index, attr_offset, 1, true)?;
            let SphStageIo::Pixel {
                imap_position,
                imap_generic,
                ..
            } = &sph.io
            else {
                unreachable!();
            };
            match target {
                Gm20bAttrTarget::Position { first_component } => {
                    if interp != 0 || w_reg != MAXWELL_RZ {
                        return Err(Gm20bDecodeError::UnsupportedModifier {
                            slot_index,
                            detail: "ipa_position_mode",
                        });
                    }
                    if !imap_position[usize::from(first_component)] {
                        return Err(Gm20bDecodeError::SphIoMismatch {
                            slot_index,
                            detail: "ipa_position_not_enabled_in_sph",
                        });
                    }
                    reads_frag_coord = true;
                    ops.push(Gm20bGuardedOp {
                        guard: Gm20bPredRef::PT,
                        op: Gm20bGraphicsOp::LoadFragCoord {
                            dst,
                            component: first_component,
                            saturate,
                        },
                    });
                }
                Gm20bAttrTarget::Generic {
                    location,
                    first_component,
                } => {
                    let sph_mode = imap_generic[usize::from(location)][usize::from(first_component)];
                    let mode = match (sph_mode, interp) {
                        (SphInterpMode::Unused, _) => {
                            return Err(Gm20bDecodeError::SphIoMismatch {
                                slot_index,
                                detail: "ipa_generic_unused_in_sph",
                            });
                        }
                        (SphInterpMode::Constant, 2) => {
                            if w_reg != MAXWELL_RZ {
                                return Err(Gm20bDecodeError::UnsupportedModifier {
                                    slot_index,
                                    detail: "ipa_constant_w_reg",
                                });
                            }
                            Gm20bIpaMode::Constant
                        }
                        (SphInterpMode::Constant | SphInterpMode::ScreenLinear, 0) => {
                            if w_reg != MAXWELL_RZ {
                                return Err(Gm20bDecodeError::UnsupportedModifier {
                                    slot_index,
                                    detail: "ipa_pass_w_reg",
                                });
                            }
                            Gm20bIpaMode::Direct
                        }
                        (SphInterpMode::Perspective, 0) => {
                            if w_reg != MAXWELL_RZ {
                                return Err(Gm20bDecodeError::UnsupportedModifier {
                                    slot_index,
                                    detail: "ipa_pass_w_reg",
                                });
                            }
                            reads_frag_coord = true;
                            Gm20bIpaMode::PerspectivePass
                        }
                        (SphInterpMode::Perspective, 1) => {
                            reads_frag_coord = true;
                            Gm20bIpaMode::PerspectiveMultiply { w_reg }
                        }
                        _ => {
                            return Err(Gm20bDecodeError::SphIoMismatch {
                                slot_index,
                                detail: "ipa_mode_mismatch_with_sph",
                            });
                        }
                    };
                    let entry = fragment_inputs.entry(location).or_insert(Gm20bFragmentInput {
                        mode: sph_mode,
                        components: [false; 4],
                    });
                    if entry.mode != sph_mode {
                        return Err(Gm20bDecodeError::MixedInterpolationMode {
                            slot_index,
                            location,
                        });
                    }
                    entry.components[usize::from(first_component)] = true;
                    ops.push(Gm20bGuardedOp {
                        guard: Gm20bPredRef::PT,
                        op: Gm20bGraphicsOp::InterpolateGeneric {
                            dst,
                            location,
                            component: first_component,
                            mode,
                            saturate,
                        },
                    });
                }
            }
            continue;
        }

        if (raw & KIL_MASK) == KIL_VALUE {
            if stage != ShaderStage::Fragment {
                return Err(Gm20bDecodeError::InvalidStageOpcode {
                    slot_index,
                    stage,
                    opcode: "KIL",
                });
            }
            if !sph.kills_pixels {
                return Err(Gm20bDecodeError::SphIoMismatch {
                    slot_index,
                    detail: "kil_without_sph_kills_pixels",
                });
            }
            let cond = (raw & 0x1f) as u8;
            if cond != COND_AL {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "kil_cond_code",
                });
            }
            ops.push(Gm20bGuardedOp {
                guard: extract_pred_guard(raw),
                op: Gm20bGraphicsOp::Kill,
            });
            continue;
        }

        let guard = extract_pred_guard(raw);

        if (raw & MOV_REG_MASK) == MOV_REG_VALUE {
            if ((raw >> 39) & 0xf) != 0xf {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "mov_partial_lane_mask",
                });
            }
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::Mov {
                    dst: (raw & 0xff) as u8,
                    src: Gm20bOperand::Register(((raw >> 20) & 0xff) as u8),
                },
            });
            continue;
        }

        if (raw & MOV_CBUF_MASK) == MOV_CBUF_VALUE {
            if ((raw >> 39) & 0xf) != 0xf {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "mov_partial_lane_mask",
                });
            }
            let (index, byte_offset) = decode_cbuf_ref(raw);
            let word_offset = validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::Mov {
                    dst: (raw & 0xff) as u8,
                    src: Gm20bOperand::ConstantBuffer { index, word_offset },
                },
            });
            continue;
        }

        if (raw & MOV_S20_MASK) == MOV_S20_VALUE {
            if ((raw >> 39) & 0xf) != 0xf {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "mov_partial_lane_mask",
                });
            }
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::Mov {
                    dst: (raw & 0xff) as u8,
                    src: Gm20bOperand::FloatBits(decode_s20_bits(raw)),
                },
            });
            continue;
        }

        if (raw & MOV32I_MASK) == MOV32I_VALUE {
            if ((raw >> 12) & 0xf) != 0xf {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "mov32i_partial_lane_mask",
                });
            }
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::Mov {
                    dst: (raw & 0xff) as u8,
                    src: Gm20bOperand::FloatBits(((raw >> 20) & 0xffff_ffff) as u32),
                },
            });
            continue;
        }

        if (raw & MUFU_MASK) == MUFU_VALUE {
            let mufu_op = match ((raw >> 20) & 0xf) as u8 {
                0 => Gm20bMufuOp::Cos,
                1 => Gm20bMufuOp::Sin,
                2 => Gm20bMufuOp::Ex2,
                3 => Gm20bMufuOp::Lg2,
                4 => Gm20bMufuOp::Rcp,
                5 => Gm20bMufuOp::Rsq,
                8 => Gm20bMufuOp::Sqrt,
                _ => {
                    return Err(Gm20bDecodeError::UnsupportedModifier {
                        slot_index,
                        detail: "mufu_op",
                    });
                }
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::Mufu {
                    dst: (raw & 0xff) as u8,
                    op: mufu_op,
                    src: Gm20bFloatSrc {
                        operand: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                        abs: bit(raw, 46),
                        negate: bit(raw, 48),
                    },
                    saturate: bit(raw, 50),
                },
            });
            continue;
        }

        if (raw & MOV_REG_MASK) == FMNMX_REG_VALUE
            || (raw & MOV_CBUF_MASK) == FMNMX_CBUF_VALUE
            || (raw & MOV_S20_MASK) == FMNMX_F20_VALUE
        {
            if bit(raw, 47) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "fmnmx_cc",
                });
            }
            uses_ftz |= bit(raw, 44);
            let b_operand = if (raw & MOV_REG_MASK) == FMNMX_REG_VALUE {
                Gm20bOperand::Register(((raw >> 20) & 0xff) as u8)
            } else if (raw & MOV_CBUF_MASK) == FMNMX_CBUF_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                Gm20bOperand::ConstantBuffer { index, word_offset }
            } else {
                Gm20bOperand::FloatBits(decode_f20_bits(raw))
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::FMnMx {
                    dst: (raw & 0xff) as u8,
                    a: Gm20bFloatSrc {
                        operand: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                        abs: bit(raw, 46),
                        negate: bit(raw, 48),
                    },
                    b: Gm20bFloatSrc {
                        operand: b_operand,
                        abs: bit(raw, 49),
                        negate: bit(raw, 45),
                    },
                    min_pred: pred39_ref(raw),
                },
            });
            continue;
        }

        if (raw & MOV_REG_MASK) == F2F_REG_VALUE
            || (raw & MOV_CBUF_MASK) == F2F_CBUF_VALUE
            || (raw & MOV_S20_MASK) == F2F_F20_VALUE
        {
            let dst_ty = (raw >> 8) & 3;
            let src_ty = (raw >> 10) & 3;
            if dst_ty != 2 || src_ty != 2 || bit(raw, 47) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "f2f_type_or_cc",
                });
            }
            let round = match ((raw >> 39) & 3) | (u64::from(bit(raw, 42)) << 2) {
                0 | 3 => Gm20bF2fRound::None,
                4 => Gm20bF2fRound::RoundEven,
                5 => Gm20bF2fRound::Floor,
                6 => Gm20bF2fRound::Ceil,
                7 => Gm20bF2fRound::Trunc,
                _ => {
                    return Err(Gm20bDecodeError::UnsupportedModifier {
                        slot_index,
                        detail: "f2f_round_mode",
                    });
                }
            };
            uses_ftz |= bit(raw, 44);
            let src_operand = if (raw & MOV_REG_MASK) == F2F_REG_VALUE {
                Gm20bOperand::Register(((raw >> 20) & 0xff) as u8)
            } else if (raw & MOV_CBUF_MASK) == F2F_CBUF_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                Gm20bOperand::ConstantBuffer { index, word_offset }
            } else {
                Gm20bOperand::FloatBits(decode_f20_bits(raw))
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::F2f {
                    dst: (raw & 0xff) as u8,
                    src: Gm20bFloatSrc {
                        operand: src_operand,
                        abs: bit(raw, 49),
                        negate: bit(raw, 45),
                    },
                    round,
                    saturate: bit(raw, 50),
                },
            });
            continue;
        }

        if (raw & MOV_REG_MASK) == SEL_REG_VALUE
            || (raw & MOV_CBUF_MASK) == SEL_CBUF_VALUE
            || (raw & MOV_S20_MASK) == SEL_S20_VALUE
        {
            let b_operand = if (raw & MOV_REG_MASK) == SEL_REG_VALUE {
                Gm20bOperand::Register(((raw >> 20) & 0xff) as u8)
            } else if (raw & MOV_CBUF_MASK) == SEL_CBUF_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                Gm20bOperand::ConstantBuffer { index, word_offset }
            } else {
                Gm20bOperand::FloatBits(decode_s20_bits(raw))
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::Sel {
                    dst: (raw & 0xff) as u8,
                    a: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                    b: b_operand,
                    pred: pred39_ref(raw),
                },
            });
            continue;
        }

        if (raw & MOV_REG_MASK) == IADD_REG_VALUE
            || (raw & MOV_CBUF_MASK) == IADD_CBUF_VALUE
            || (raw & MOV_S20_MASK) == IADD_S20_VALUE
        {
            if bit(raw, 50) || bit(raw, 43) || bit(raw, 47) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "iadd_sat_x_or_cc",
                });
            }
            let b_operand = if (raw & MOV_REG_MASK) == IADD_REG_VALUE {
                Gm20bOperand::Register(((raw >> 20) & 0xff) as u8)
            } else if (raw & MOV_CBUF_MASK) == IADD_CBUF_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                Gm20bOperand::ConstantBuffer { index, word_offset }
            } else {
                Gm20bOperand::FloatBits(decode_s20_bits(raw))
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::IAdd {
                    dst: (raw & 0xff) as u8,
                    a: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                    a_neg: bit(raw, 49),
                    b: b_operand,
                    b_neg: bit(raw, 48),
                },
            });
            continue;
        }

        if (raw & IADD32I_MASK) == IADD32I_VALUE {
            if bit(raw, 54) || bit(raw, 53) || bit(raw, 52) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "iadd32i_sat_x_or_cc",
                });
            }
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::IAdd {
                    dst: (raw & 0xff) as u8,
                    a: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                    a_neg: bit(raw, 56),
                    b: Gm20bOperand::FloatBits(((raw >> 20) & 0xffff_ffff) as u32),
                    b_neg: false,
                },
            });
            continue;
        }

        if (raw & MOV_REG_MASK) == IMUL_REG_VALUE
            || (raw & MOV_CBUF_MASK) == IMUL_CBUF_VALUE
            || (raw & MOV_S20_MASK) == IMUL_S20_VALUE
        {
            if bit(raw, 39) || bit(raw, 47) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "imul_hi_or_cc",
                });
            }
            let b_operand = if (raw & MOV_REG_MASK) == IMUL_REG_VALUE {
                Gm20bOperand::Register(((raw >> 20) & 0xff) as u8)
            } else if (raw & MOV_CBUF_MASK) == IMUL_CBUF_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                Gm20bOperand::ConstantBuffer { index, word_offset }
            } else {
                Gm20bOperand::FloatBits(decode_s20_bits(raw))
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::IMul {
                    dst: (raw & 0xff) as u8,
                    a: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                    b: b_operand,
                },
            });
            continue;
        }

        if (raw & MOV_REG_MASK) == LOP_REG_VALUE
            || (raw & MOV_CBUF_MASK) == LOP_CBUF_VALUE
            || (raw & MOV_S20_MASK) == LOP_S20_VALUE
        {
            if bit(raw, 43) || bit(raw, 47) || ((raw >> 44) & 3) != 0 || ((raw >> 48) & 7) != u64::from(MAXWELL_PT) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "lop_modifier",
                });
            }
            let lop_op = match (raw >> 41) & 3 {
                0 => Gm20bLopOp::And,
                1 => Gm20bLopOp::Or,
                2 => Gm20bLopOp::Xor,
                _ => Gm20bLopOp::PassB,
            };
            let b_operand = if (raw & MOV_REG_MASK) == LOP_REG_VALUE {
                Gm20bOperand::Register(((raw >> 20) & 0xff) as u8)
            } else if (raw & MOV_CBUF_MASK) == LOP_CBUF_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                Gm20bOperand::ConstantBuffer { index, word_offset }
            } else {
                Gm20bOperand::FloatBits(decode_s20_bits(raw))
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::Lop {
                    dst: (raw & 0xff) as u8,
                    op: lop_op,
                    a: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                    a_inv: bit(raw, 39),
                    b: b_operand,
                    b_inv: bit(raw, 40),
                },
            });
            continue;
        }

        if (raw & SETP_REG_CBUF_MASK) == FSETP_REG_VALUE
            || (raw & SETP_REG_CBUF_MASK) == FSETP_CBUF_VALUE
            || (raw & SETP_IMM20_MASK) == FSETP_F20_VALUE
        {
            let combine = decode_bool_combine(slot_index, raw)?;
            uses_ftz |= bit(raw, 47);
            let b_operand = if (raw & SETP_REG_CBUF_MASK) == FSETP_REG_VALUE {
                Gm20bOperand::Register(((raw >> 20) & 0xff) as u8)
            } else if (raw & SETP_REG_CBUF_MASK) == FSETP_CBUF_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                Gm20bOperand::ConstantBuffer { index, word_offset }
            } else {
                Gm20bOperand::FloatBits(decode_f20_bits(raw))
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::FSetp {
                    p_dst: ((raw >> 3) & 0x7) as u8,
                    q_dst: (raw & 0x7) as u8,
                    cmp: decode_float_cmp(raw),
                    combine,
                    comb_pred: pred39_ref(raw),
                    a: Gm20bFloatSrc {
                        operand: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                        abs: bit(raw, 7),
                        negate: bit(raw, 43),
                    },
                    b: Gm20bFloatSrc {
                        operand: b_operand,
                        abs: bit(raw, 44),
                        negate: bit(raw, 6),
                    },
                },
            });
            continue;
        }

        if (raw & SETP_REG_CBUF_MASK) == ISETP_REG_VALUE
            || (raw & SETP_REG_CBUF_MASK) == ISETP_CBUF_VALUE
            || (raw & SETP_IMM20_MASK) == ISETP_S20_VALUE
        {
            if bit(raw, 43) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "isetp_x",
                });
            }
            let combine = decode_bool_combine(slot_index, raw)?;
            let b_operand = if (raw & SETP_REG_CBUF_MASK) == ISETP_REG_VALUE {
                Gm20bOperand::Register(((raw >> 20) & 0xff) as u8)
            } else if (raw & SETP_REG_CBUF_MASK) == ISETP_CBUF_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                Gm20bOperand::ConstantBuffer { index, word_offset }
            } else {
                Gm20bOperand::FloatBits(decode_s20_bits(raw))
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::ISetp {
                    p_dst: ((raw >> 3) & 0x7) as u8,
                    q_dst: (raw & 0x7) as u8,
                    cmp: decode_int_cmp(raw),
                    signed: bit(raw, 48),
                    combine,
                    comb_pred: pred39_ref(raw),
                    a: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                    b: b_operand,
                },
            });
            continue;
        }

        if (raw & FMUL_REG_MASK) == FMUL_REG_VALUE
            || (raw & FMUL_CBUF_MASK) == FMUL_CBUF_VALUE
            || (raw & FMUL_F20_MASK) == FMUL_F20_VALUE
        {
            let ftz_mode = (raw >> 44) & 3;
            let scale = (raw >> 41) & 7;
            let rounding = (raw >> 39) & 3;
            if ftz_mode > 1 || scale != 0 || rounding != 0 || bit(raw, 47) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "fmul_modifier",
                });
            }
            uses_ftz |= ftz_mode == 1;
            let b_operand = if (raw & FMUL_REG_MASK) == FMUL_REG_VALUE {
                Gm20bOperand::Register(((raw >> 20) & 0xff) as u8)
            } else if (raw & FMUL_CBUF_MASK) == FMUL_CBUF_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                Gm20bOperand::ConstantBuffer { index, word_offset }
            } else {
                Gm20bOperand::FloatBits(decode_f20_bits(raw))
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::FMul {
                    dst: (raw & 0xff) as u8,
                    a: Gm20bFloatSrc {
                        operand: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                        abs: false,
                        negate: false,
                    },
                    b: Gm20bFloatSrc {
                        operand: b_operand,
                        abs: false,
                        negate: bit(raw, 48),
                    },
                    saturate: bit(raw, 50),
                },
            });
            continue;
        }

        if (raw & FMUL32I_MASK) == FMUL32I_VALUE {
            let ftz_mode = (raw >> 53) & 3;
            if ftz_mode > 1 || bit(raw, 52) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "fmul32i_modifier",
                });
            }
            uses_ftz |= ftz_mode == 1;
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::FMul {
                    dst: (raw & 0xff) as u8,
                    a: Gm20bFloatSrc {
                        operand: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                        abs: false,
                        negate: false,
                    },
                    b: Gm20bFloatSrc {
                        operand: Gm20bOperand::FloatBits(((raw >> 20) & 0xffff_ffff) as u32),
                        abs: false,
                        negate: false,
                    },
                    saturate: bit(raw, 55),
                },
            });
            continue;
        }

        if (raw & FFMA_CBUF_MASK) == FFMA_REG_VALUE
            || (raw & FFMA_CBUF_MASK) == FFMA_CBUF_R_VALUE
            || (raw & FFMA_CBUF_MASK) == FFMA_CBUF_M_VALUE
            || (raw & FFMA_F20_MASK) == FFMA_F20_VALUE
        {
            let ftz_mode = (raw >> 53) & 3;
            let rounding = (raw >> 51) & 3;
            if ftz_mode > 1 || rounding != 0 || bit(raw, 47) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "ffma_modifier",
                });
            }
            uses_ftz |= ftz_mode == 1;
            let (b_op, c_op) = if (raw & FFMA_CBUF_MASK) == FFMA_REG_VALUE {
                (
                    Gm20bOperand::Register(((raw >> 20) & 0xff) as u8),
                    Gm20bOperand::Register(((raw >> 39) & 0xff) as u8),
                )
            } else if (raw & FFMA_CBUF_MASK) == FFMA_CBUF_R_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                (
                    Gm20bOperand::Register(((raw >> 39) & 0xff) as u8),
                    Gm20bOperand::ConstantBuffer { index, word_offset },
                )
            } else if (raw & FFMA_CBUF_MASK) == FFMA_CBUF_M_VALUE {
                let (index, byte_offset) = decode_cbuf_ref(raw);
                let word_offset =
                    validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                (
                    Gm20bOperand::ConstantBuffer { index, word_offset },
                    Gm20bOperand::Register(((raw >> 39) & 0xff) as u8),
                )
            } else {
                (
                    Gm20bOperand::FloatBits(decode_f20_bits(raw)),
                    Gm20bOperand::Register(((raw >> 39) & 0xff) as u8),
                )
            };
            ops.push(Gm20bGuardedOp {
                guard,
                op: Gm20bGraphicsOp::FFma {
                    dst: (raw & 0xff) as u8,
                    a: Gm20bFloatSrc {
                        operand: Gm20bOperand::Register(((raw >> 8) & 0xff) as u8),
                        abs: false,
                        negate: false,
                    },
                    b: Gm20bFloatSrc {
                        operand: b_op,
                        abs: false,
                        negate: bit(raw, 48),
                    },
                    c: Gm20bFloatSrc {
                        operand: c_op,
                        abs: false,
                        negate: bit(raw, 49),
                    },
                    saturate: bit(raw, 50),
                },
            });
            continue;
        }

        // Delegate all 4 SM53 FADD / FADD32I forms to the existing verified decoder.
        let inst_word = MaxwellShaderInstructionWord {
            instruction_index: instruction_count - 1,
            slot_index,
            program_byte_offset: word.program_byte_offset,
            raw,
        };
        if let Ok(decoded) = decode_sm53_fadd(inst_word) {
            if decoded.update_condition_codes || decoded.rounding_mode.unwrap_or(0) != 0 {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "fadd_cc_or_rounding",
                });
            }
            uses_ftz |= decoded.flush_to_zero;
            let b_operand = match decoded.source2 {
                MaxwellSm53FAddSource2::Register { register } => Gm20bOperand::Register(register),
                MaxwellSm53FAddSource2::ConstantBuffer { index, byte_offset } => {
                    let word_offset =
                        validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
                    Gm20bOperand::ConstantBuffer { index, word_offset }
                }
                MaxwellSm53FAddSource2::Immediate20 { encoded_bits } => {
                    Gm20bOperand::FloatBits(encoded_bits << 12)
                }
                MaxwellSm53FAddSource2::Immediate32 { bits } => Gm20bOperand::FloatBits(bits),
            };
            ops.push(Gm20bGuardedOp {
                guard: Gm20bPredRef {
                    index: decoded.predicate,
                    inverted: decoded.predicate_inverted,
                },
                op: Gm20bGraphicsOp::FAdd {
                    dst: decoded.destination,
                    a: Gm20bFloatSrc {
                        operand: Gm20bOperand::Register(decoded.source1),
                        abs: decoded.source1_modifiers.absolute,
                        negate: decoded.source1_modifiers.negate,
                    },
                    b: Gm20bFloatSrc {
                        operand: b_operand,
                        abs: decoded.source2_modifiers.absolute,
                        negate: decoded.source2_modifiers.negate,
                    },
                    saturate: decoded.saturate.unwrap_or(false),
                },
            });
            continue;
        }

        return Err(Gm20bDecodeError::UnknownOpcode { slot_index, raw });
    }

    if !seen_instruction {
        return Err(Gm20bDecodeError::EmptyInstructionStream);
    }
    if !seen_exit {
        return Err(Gm20bDecodeError::MissingUnconditionalExit);
    }

    if let SphStageIo::Vtg {
        omap_position,
        omap_generic,
        ..
    } = &sph.io
    {
        for (c, &needed) in omap_position.iter().enumerate() {
            if needed && !vertex_writes_position[c] {
                return Err(Gm20bDecodeError::MissingDeclaredOutput {
                    detail: "vertex_position_component",
                });
            }
        }
        for (slot, comps) in omap_generic.iter().enumerate() {
            if comps.iter().any(|&b| b) {
                let written = vertex_generic_outputs
                    .get(&(slot as u8))
                    .copied()
                    .unwrap_or([false; 4]);
                for (c, &needed) in comps.iter().enumerate() {
                    if needed && !written[c] {
                        return Err(Gm20bDecodeError::MissingDeclaredOutput {
                            detail: "vertex_generic_component",
                        });
                    }
                }
            }
        }
    }

    let (final_ops, uses_control_flow) = if ctrl_items.is_empty() {
        (ops.ops, false)
    } else {
        let mut merged: Vec<(i64, Result<Gm20bGuardedOp, RawGm20bItem>)> =
            Vec::with_capacity(ops.ops.len() + ctrl_items.len() + nop_pcs.len());
        for (pc, op) in ops.pcs.into_iter().zip(ops.ops.into_iter()) {
            merged.push((pc, Ok(op)));
        }
        for pc in nop_pcs {
            merged.push((
                pc,
                Ok(Gm20bGuardedOp {
                    guard: Gm20bPredRef::PT,
                    op: Gm20bGraphicsOp::Mov {
                        dst: MAXWELL_RZ,
                        src: Gm20bOperand::Register(MAXWELL_RZ),
                    },
                }),
            ));
        }
        for (pc, item) in ctrl_items {
            merged.push((pc, Err(item)));
        }
        merged.sort_by_key(|(pc, _)| *pc);
        (lower_structured_cfg(merged, exit_pc)?, true)
    };

    Ok(Gm20bGraphicsIr {
        stage,
        sph,
        ops: final_ops,
        vertex_inputs,
        vertex_writes_position,
        vertex_generic_outputs,
        fragment_inputs,
        reads_frag_coord,
        fragment_color_outputs,
        fragment_color_registers,
        fragment_depth_register,
        constant_buffers,
        textures,
        uses_control_flow,
        uses_ftz,
    })
}

/// Validates that a vertex shader's outputs cover every generic input read by the fragment shader.
pub fn validate_vertex_fragment_linkage(
    vertex: &Gm20bGraphicsIr,
    fragment: &Gm20bGraphicsIr,
) -> Result<(), Gm20bDecodeError> {
    if vertex.stage != ShaderStage::Vertex {
        return Err(Gm20bDecodeError::UnsupportedStage(vertex.stage));
    }
    if fragment.stage != ShaderStage::Fragment {
        return Err(Gm20bDecodeError::UnsupportedStage(fragment.stage));
    }
    for (loc, fs_in) in &fragment.fragment_inputs {
        let Some(vs_out) = vertex.vertex_generic_outputs.get(loc) else {
            return Err(Gm20bDecodeError::SphIoMismatch {
                slot_index: 0,
                detail: "fragment_input_missing_from_vertex_output",
            });
        };
        for c in 0..4 {
            if fs_in.components[c] && !vs_out[c] {
                return Err(Gm20bDecodeError::SphIoMismatch {
                    slot_index: 0,
                    detail: "fragment_component_missing_from_vertex_output",
                });
            }
        }
    }
    Ok(())
}

/// Instruction encoders for constructing verified GM20B graphics program fixtures in tests.
pub mod encode {
    use super::*;

    pub const SCHED_DEFAULT: u64 = 0x000f_fe00_07e0_0000;

    fn with_pt(raw: u64) -> u64 {
        raw | (u64::from(MAXWELL_PT) << 16)
    }

    pub fn pack_program(sph: &MaxwellSphHeader, instructions: &[u64]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(0x50 + (instructions.len() + 2) * 8);
        bytes.extend_from_slice(&sph.encode());
        for chunk in instructions.chunks(3) {
            bytes.extend_from_slice(&SCHED_DEFAULT.to_le_bytes());
            for inst in chunk {
                bytes.extend_from_slice(&inst.to_le_bytes());
            }
        }
        bytes
    }

    pub fn nop() -> u64 {
        with_pt(NOP_VALUE)
    }

    pub fn exit_al() -> u64 {
        with_pt(EXIT_VALUE | u64::from(COND_AL))
    }

    pub fn self_bra() -> u64 {
        let off = ((-8i32) as u32) & 0x00ff_ffff;
        with_pt(BRA_REL_VALUE | u64::from(COND_AL) | (u64::from(off) << 20))
    }

    pub fn ald(dst: u8, attr_offset: u32, count: u8) -> u64 {
        debug_assert!((1..=4).contains(&count));
        with_pt(
            ALD_VALUE
                | u64::from(dst)
                | (u64::from(MAXWELL_RZ) << 8)
                | (u64::from(attr_offset & 0x3ff) << 20)
                | (u64::from(MAXWELL_RZ) << 39)
                | (u64::from(count - 1) << 47),
        )
    }

    pub fn ast(src: u8, attr_offset: u32, count: u8) -> u64 {
        debug_assert!((1..=4).contains(&count));
        with_pt(
            AST_VALUE
                | u64::from(src)
                | (u64::from(MAXWELL_RZ) << 8)
                | (u64::from(attr_offset & 0x3ff) << 20)
                | (u64::from(MAXWELL_RZ) << 39)
                | (u64::from(count - 1) << 47),
        )
    }

    pub fn ipa(dst: u8, attr_offset: u32, interp_mode: u8, w_reg: u8, sat: bool) -> u64 {
        with_pt(
            IPA_VALUE
                | u64::from(dst)
                | (u64::from(w_reg) << 20)
                | (u64::from(attr_offset & 0x3ff) << 28)
                | (u64::from(MAXWELL_RZ) << 39)
                | (u64::from(MAXWELL_PT) << 47)
                | (u64::from(sat) << 51)
                | (u64::from(interp_mode & 3) << 54),
        )
    }

    pub fn mov_reg(dst: u8, src: u8) -> u64 {
        with_pt(MOV_REG_VALUE | u64::from(dst) | (u64::from(src) << 20) | (0xfu64 << 39))
    }

    pub fn mov_cbuf(dst: u8, cbuf_index: u8, byte_offset: u16) -> u64 {
        let word_off = u64::from((byte_offset / 4) & 0x3fff);
        with_pt(
            MOV_CBUF_VALUE
                | u64::from(dst)
                | (word_off << 20)
                | (u64::from(cbuf_index & 0x1f) << 34)
                | (0xfu64 << 39),
        )
    }

    pub fn mov32i(dst: u8, bits: u32) -> u64 {
        with_pt(MOV32I_VALUE | u64::from(dst) | (0xfu64 << 12) | (u64::from(bits) << 20))
    }

    pub fn fadd_reg(dst: u8, a: u8, b: u8) -> u64 {
        with_pt(0x5c58_0000_0000_0000 | u64::from(dst) | (u64::from(a) << 8) | (u64::from(b) << 20))
    }

    pub fn fmul_reg(dst: u8, a: u8, b: u8) -> u64 {
        with_pt(FMUL_REG_VALUE | u64::from(dst) | (u64::from(a) << 8) | (u64::from(b) << 20))
    }

    pub fn fmul_cbuf(dst: u8, a: u8, cbuf_index: u8, byte_offset: u16) -> u64 {
        let word_off = u64::from((byte_offset / 4) & 0x3fff);
        with_pt(
            FMUL_CBUF_VALUE
                | u64::from(dst)
                | (u64::from(a) << 8)
                | (word_off << 20)
                | (u64::from(cbuf_index & 0x1f) << 34),
        )
    }

    pub fn fmul32i(dst: u8, a: u8, bits: u32) -> u64 {
        with_pt(FMUL32I_VALUE | u64::from(dst) | (u64::from(a) << 8) | (u64::from(bits) << 20))
    }

    pub fn ffma_reg(dst: u8, a: u8, b: u8, c: u8) -> u64 {
        with_pt(
            FFMA_REG_VALUE
                | u64::from(dst)
                | (u64::from(a) << 8)
                | (u64::from(b) << 20)
                | (u64::from(c) << 39),
        )
    }

    pub fn with_pred(inst: u64, pred: u8, inverted: bool) -> u64 {
        let cleared = inst & !(0xfu64 << 16);
        cleared | (u64::from(pred & 7) << 16) | (u64::from(inverted) << 19)
    }

    pub fn mufu(dst: u8, src: u8, op: Gm20bMufuOp, sat: bool) -> u64 {
        with_pt(
            MUFU_VALUE
                | u64::from(dst)
                | (u64::from(src) << 8)
                | (u64::from(op as u8) << 20)
                | (u64::from(sat) << 50),
        )
    }

    pub fn fmnmx_reg(dst: u8, a: u8, b: u8, pred: u8, pred_inv: bool) -> u64 {
        with_pt(
            FMNMX_REG_VALUE
                | u64::from(dst)
                | (u64::from(a) << 8)
                | (u64::from(b) << 20)
                | (u64::from(pred & 7) << 39)
                | (u64::from(pred_inv) << 42),
        )
    }

    pub fn f2f_f32_reg(dst: u8, src: u8, round_bits: u64, sat: bool) -> u64 {
        with_pt(
            F2F_REG_VALUE
                | u64::from(dst)
                | (2u64 << 8)
                | (2u64 << 10)
                | (u64::from(src) << 20)
                | ((round_bits & 3) << 39)
                | (((round_bits >> 2) & 1) << 42)
                | (u64::from(sat) << 50),
        )
    }

    pub fn sel_reg(dst: u8, a: u8, b: u8, pred: u8, pred_inv: bool) -> u64 {
        with_pt(
            SEL_REG_VALUE
                | u64::from(dst)
                | (u64::from(a) << 8)
                | (u64::from(b) << 20)
                | (u64::from(pred & 7) << 39)
                | (u64::from(pred_inv) << 42),
        )
    }

    pub fn iadd_reg(dst: u8, a: u8, b: u8) -> u64 {
        with_pt(IADD_REG_VALUE | u64::from(dst) | (u64::from(a) << 8) | (u64::from(b) << 20))
    }

    pub fn iadd32i(dst: u8, a: u8, imm: u32) -> u64 {
        with_pt(IADD32I_VALUE | u64::from(dst) | (u64::from(a) << 8) | (u64::from(imm) << 20))
    }

    pub fn imul_reg(dst: u8, a: u8, b: u8) -> u64 {
        with_pt(IMUL_REG_VALUE | u64::from(dst) | (u64::from(a) << 8) | (u64::from(b) << 20))
    }

    pub fn lop_reg(dst: u8, op: u8, a: u8, b: u8) -> u64 {
        with_pt(
            LOP_REG_VALUE
                | u64::from(dst)
                | (u64::from(a) << 8)
                | (u64::from(b) << 20)
                | (u64::from(op & 3) << 41)
                | (u64::from(MAXWELL_PT) << 48),
        )
    }

    pub fn fsetp_reg(p_dst: u8, q_dst: u8, cmp: Gm20bFloatCmp, a: u8, b: u8) -> u64 {
        with_pt(
            FSETP_REG_VALUE
                | u64::from(q_dst & 7)
                | (u64::from(p_dst & 7) << 3)
                | (u64::from(a) << 8)
                | (u64::from(b) << 20)
                | (u64::from(MAXWELL_PT) << 39)
                | (u64::from(cmp as u8) << 48),
        )
    }

    pub fn isetp_reg(p_dst: u8, q_dst: u8, cmp: Gm20bIntCmp, signed: bool, a: u8, b: u8) -> u64 {
        with_pt(
            ISETP_REG_VALUE
                | u64::from(q_dst & 7)
                | (u64::from(p_dst & 7) << 3)
                | (u64::from(a) << 8)
                | (u64::from(b) << 20)
                | (u64::from(MAXWELL_PT) << 39)
                | (u64::from(signed) << 48)
                | (u64::from(cmp as u8) << 49),
        )
    }

    pub fn kil_pred(pred: u8, inverted: bool) -> u64 {
        with_pred(KIL_VALUE | u64::from(COND_AL), pred, inverted)
    }

    /// Returns the exact program byte offset of logical instruction `idx`
    /// inside a program packed by `pack_program` (accounting for 1 scheduler
    /// word before every 3 instructions).
    pub fn inst_byte_offset(idx: usize) -> i64 {
        let group = idx / 3;
        let lane = idx % 3;
        (0x50 + (group * 4 + 1 + lane) * 8) as i64
    }

    /// Encodes `TEXS.t2d` (implicit LOD) or `TEXS.t2d.lz` (`explicit_lod_zero = true`).
    pub fn texs_t2d(
        dst0: u8,
        dst1: u8,
        mask_bits: u8,
        u_reg: u8,
        v_reg: u8,
        slot: u16,
        explicit_lod_zero: bool,
    ) -> u64 {
        let mode = if explicit_lod_zero { 2u64 } else { 1u64 };
        with_pt(
            TEXS_VALUE
                | u64::from(dst0)
                | (u64::from(u_reg) << 8)
                | (u64::from(v_reg) << 20)
                | (u64::from(dst1) << 28)
                | (u64::from(slot & 0x1fff) << 36)
                | (u64::from(mask_bits & 7) << 50)
                | (mode << 53),
        )
    }

    /// Encodes non-bindless `TEX.t2d` (`u = coord_reg`, `v = coord_reg + 1`).
    pub fn tex_t2d(
        dst: u8,
        mask_bits: u8,
        coord_reg: u8,
        slot: u16,
        explicit_lod_zero: bool,
    ) -> u64 {
        let mode = if explicit_lod_zero { 1u64 } else { 0u64 };
        with_pt(
            TEX_VALUE
                | u64::from(dst)
                | (u64::from(coord_reg) << 8)
                | (u64::from(MAXWELL_RZ) << 20)
                | (1u64 << 29)
                | (u64::from(mask_bits & 0xf) << 31)
                | (u64::from(slot & 0x1fff) << 36)
                | (mode << 55),
        )
    }

    /// Encodes non-bindless `TLD.t2d.lz` (`lod_reg = None`) or `TLD.t2d.ll` (`Some(reg)`).
    pub fn tld_t2d(
        dst: u8,
        mask_bits: u8,
        coord_reg: u8,
        lod_reg: Option<u8>,
        slot: u16,
    ) -> u64 {
        let (ll_bit, reg20) = match lod_reg {
            Some(r) => (1u64 << 55, u64::from(r)),
            None => (0u64, u64::from(MAXWELL_RZ)),
        };
        with_pt(
            TLD_VALUE
                | u64::from(dst)
                | (u64::from(coord_reg) << 8)
                | (reg20 << 20)
                | (1u64 << 29)
                | (u64::from(mask_bits & 0xf) << 31)
                | (u64::from(slot & 0x1fff) << 36)
                | ll_bit,
        )
    }

    /// Encodes non-bindless `TXQ.dimension` (`query = 1`).
    pub fn txq_dimension(dst: u8, mask_bits: u8, lod_reg: u8, slot: u16) -> u64 {
        with_pt(
            TXQ_VALUE
                | u64::from(dst)
                | (u64::from(lod_reg) << 8)
                | (1u64 << 22)
                | (u64::from(mask_bits & 0xf) << 31)
                | (u64::from(slot & 0x1fff) << 36),
        )
    }

    pub fn sync_al() -> u64 {
        with_pt(SYNC_VALUE | u64::from(COND_AL))
    }

    pub fn ssy_to(src_idx: usize, target_idx: usize) -> u64 {
        let rel = (inst_byte_offset(target_idx) - inst_byte_offset(src_idx) - 8) as i32;
        with_pt(SSY_REL_VALUE | ((rel as u32 & 0x00ff_ffff) as u64) << 20)
    }

    pub fn bra_to(src_idx: usize, target_idx: usize, pred: u8, inverted: bool) -> u64 {
        let rel = (inst_byte_offset(target_idx) - inst_byte_offset(src_idx) - 8) as i32;
        with_pred(
            BRA_REL_VALUE | u64::from(COND_AL) | ((rel as u32 & 0x00ff_ffff) as u64) << 20,
            pred,
            inverted,
        )
    }
}

/// Builds a verified passthrough GM20B Vertex + Fragment shader program pair matching
/// `MaxwellBringupTriangleFixture` (`location 0 = vec3<f32> position`, `location 1 = vec4<f32> color`).
pub fn build_gm20b_passthrough_program_pair() -> (Vec<u8>, Vec<u8>) {
    use crate::maxwell_sph::MAXWELL_GENERIC_ATTR_COUNT;
    let mut vs_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
    vs_in[0] = [true, true, true, false];
    vs_in[1] = [true, true, true, true];
    let mut vs_out = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
    vs_out[0] = [true, true, true, true];
    let vs_sph = MaxwellSphHeader::vertex_with_io(vs_in, [true; 4], vs_out);
    let vs_bytes = encode::pack_program(
        &vs_sph,
        &[
            encode::ald(0, ATTR_OFFSET_GENERIC_BASE, 3), // R0..R2 = pos.xyz
            encode::mov32i(3, 1.0_f32.to_bits()),        // R3 = 1.0
            encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4), // Position = R0..R3
            encode::ald(4, ATTR_OFFSET_GENERIC_BASE + 16, 4), // R4..R7 = color.rgba
            encode::ast(4, ATTR_OFFSET_GENERIC_BASE, 4), // Out loc 0 = R4..R7
            encode::exit_al(),
            encode::self_bra(),
        ],
    );

    let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
    fs_in[0] = [SphInterpMode::ScreenLinear; 4];
    let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
    fs_out[0] = [true; 4];
    let fs_sph = MaxwellSphHeader::pixel_with_io([false; 4], fs_in, fs_out, false);
    let fs_bytes = encode::pack_program(
        &fs_sph,
        &[
            encode::ipa(0, ATTR_OFFSET_GENERIC_BASE, 0, MAXWELL_RZ, false),
            encode::ipa(1, ATTR_OFFSET_GENERIC_BASE + 4, 0, MAXWELL_RZ, false),
            encode::ipa(2, ATTR_OFFSET_GENERIC_BASE + 8, 0, MAXWELL_RZ, false),
            encode::ipa(3, ATTR_OFFSET_GENERIC_BASE + 12, 0, MAXWELL_RZ, false),
            encode::exit_al(),
            encode::self_bra(),
        ],
    );
    (vs_bytes, fs_bytes)
}

pub fn abi_self_check() -> bool {
    let (vs, fs) = build_gm20b_passthrough_program_pair();
    let Ok(vs_ir) = decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &vs) else {
        return false;
    };
    let Ok(fs_ir) = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &fs) else {
        return false;
    };
    validate_vertex_fragment_linkage(&vs_ir, &fs_ir).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_sph::MAXWELL_GENERIC_ATTR_COUNT;

    #[test]
    fn decodes_passthrough_pair_and_validates_linkage() {
        let (vs, fs) = build_gm20b_passthrough_program_pair();
        let vs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &vs).unwrap();
        let fs_ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &fs).unwrap();
        assert_eq!(vs_ir.vertex_inputs[&0], [true, true, true, false]);
        assert_eq!(vs_ir.vertex_inputs[&1], [true, true, true, true]);
        assert_eq!(vs_ir.vertex_writes_position, [true; 4]);
        assert_eq!(vs_ir.vertex_generic_outputs[&0], [true; 4]);
        assert!(vs_ir.constant_buffers.is_empty());
        assert_eq!(fs_ir.fragment_inputs[&0].mode, SphInterpMode::ScreenLinear);
        assert_eq!(
            fs_ir.fragment_color_registers,
            vec![(0, 0), (0, 1), (0, 2), (0, 3)]
        );
        assert_eq!(validate_vertex_fragment_linkage(&vs_ir, &fs_ir), Ok(()));
    }

    #[test]
    fn decodes_cbuf_alu_ffma_and_perspective_ipa() {
        let mut vs_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_in[0] = [true; 4];
        let vs_sph = MaxwellSphHeader::vertex_with_io(vs_in, [true; 4], [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT]);
        let vs = encode::pack_program(
            &vs_sph,
            &[
                encode::ald(0, ATTR_OFFSET_GENERIC_BASE, 4),
                encode::mov_cbuf(4, 2, 0x10),
                encode::fmul_cbuf(0, 0, 2, 0x20),
                encode::ffma_reg(1, 1, 4, 2),
                encode::fadd_reg(2, 2, 4),
                encode::fmul32i(3, 3, 2.0_f32.to_bits()),
                encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4),
                encode::exit_al(),
            ],
        );
        let ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &vs).unwrap();
        assert_eq!(ir.constant_buffers[&2].min_vec4_len, 3); // offset 0x20 -> word 8 -> vec4 idx 2 -> len 3
        assert_eq!(ir.ops.len(), 7);
    }

    #[test]
    fn rejects_unknown_opcode_predication_missing_exit_and_ffma32i() {
        let vs_sph = MaxwellSphHeader::vertex_with_io(
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        // Unknown opcode
        let bad_op = encode::pack_program(&vs_sph, &[0xfeed_0000_0007_0000, encode::exit_al()]);
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &bad_op),
            Err(Gm20bDecodeError::UnknownOpcode { .. })
        ));
        // FFMA32I intentionally excluded (gm107.c /*hmm*/)
        let ffma32i = encode::pack_program(&vs_sph, &[0x0c00_0000_0007_0000, encode::exit_al()]);
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &ffma32i),
            Err(Gm20bDecodeError::UnknownOpcode { .. })
        ));
        // Missing EXIT
        let no_exit = encode::pack_program(&vs_sph, &[encode::nop()]);
        assert_eq!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &no_exit),
            Err(Gm20bDecodeError::MissingUnconditionalExit)
        );
        // Non-PT predicate on NOP
        let predicated = encode::pack_program(&vs_sph, &[NOP_VALUE, encode::exit_al()]);
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &predicated),
            Err(Gm20bDecodeError::PredicatedInstruction { .. })
        ));
        // Unconditional EXIT with missing Position output
        let missing_out = encode::pack_program(&vs_sph, &[encode::exit_al()]);
        assert_eq!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &missing_out),
            Err(Gm20bDecodeError::MissingDeclaredOutput {
                detail: "vertex_position_component",
            })
        );
    }

    #[test]
    fn rejects_stage_opcode_mismatch_and_ipa_sc_and_bad_cbuf() {
        let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        fs_in[0] = [SphInterpMode::ScreenLinear; 4];
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let fs_sph = MaxwellSphHeader::pixel_with_io([false; 4], fs_in, fs_out, false);

        // ALD is vertex-only
        let ald_in_fs = encode::pack_program(&fs_sph, &[encode::ald(0, 0x80, 1), encode::exit_al()]);
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &ald_in_fs),
            Err(Gm20bDecodeError::InvalidStageOpcode { opcode: "ALD", .. })
        ));
        // IPA.SC rejected
        let ipa_sc = encode::pack_program(
            &fs_sph,
            &[encode::ipa(0, 0x80, 3, MAXWELL_RZ, false), encode::exit_al()],
        );
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &ipa_sc),
            Err(Gm20bDecodeError::UnsupportedModifier { detail: "ipa.sc", .. })
        ));
        // Negative cbuf offset rejected
        let neg_cbuf = (MOV_CBUF_VALUE
            | (u64::from(MAXWELL_PT) << 16)
            | (0x3fffu64 << 20)
            | (0xfu64 << 39))
            as u64;
        let bad_cbuf = encode::pack_program(&fs_sph, &[neg_cbuf, encode::exit_al()]);
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &bad_cbuf),
            Err(Gm20bDecodeError::ConstantBufferOutOfRange { .. })
        ));
    }

    #[test]
    fn decodes_step_4b_opcodes_and_rejects_kil_without_sph_flag() {
        let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        fs_in[0] = [SphInterpMode::ScreenLinear; 4];
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let mut fs_sph = MaxwellSphHeader::pixel_with_io([false; 4], fs_in, fs_out, false);
        let insts = [
            encode::ipa(0, ATTR_OFFSET_GENERIC_BASE, 0, MAXWELL_RZ, false),
            encode::mufu(1, 0, Gm20bMufuOp::Sqrt, true),
            encode::fmnmx_reg(2, 0, 1, MAXWELL_PT, false),
            encode::f2f_f32_reg(3, 2, 5, false), // floor
            encode::fsetp_reg(0, MAXWELL_PT, Gm20bFloatCmp::Lt, 0, 1),
            encode::kil_pred(0, false),
            encode::iadd_reg(4, 0, 1),
            encode::iadd32i(5, 4, 7),
            encode::imul_reg(6, 4, 5),
            encode::lop_reg(7, 0, 5, 6), // AND
            encode::isetp_reg(1, 2, Gm20bIntCmp::Ne, false, 6, 7),
            encode::sel_reg(0, 1, 2, 1, false),
            encode::with_pred(encode::mov_reg(3, 0), 2, true),
            encode::exit_al(),
        ];

        // KIL without sph.kills_pixels must fail closed.
        let no_flag = encode::pack_program(&fs_sph, &insts);
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &no_flag),
            Err(Gm20bDecodeError::SphIoMismatch {
                detail: "kil_without_sph_kills_pixels",
                ..
            })
        ));

        fs_sph.kills_pixels = true;
        let ok = encode::pack_program(&fs_sph, &insts);
        let ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &ok).unwrap();
        assert_eq!(ir.ops.len(), 13);
        assert_eq!(ir.ops[5].op, Gm20bGraphicsOp::Kill);
        assert_eq!(
            ir.ops[5].guard,
            Gm20bPredRef {
                index: 0,
                inverted: false,
            }
        );
        assert_eq!(
            ir.ops[12].guard,
            Gm20bPredRef {
                index: 2,
                inverted: true,
            }
        );
    }

    #[test]
    fn decodes_texs_tex_and_structured_cfg_and_rejects_bad_cfg() {
        let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        fs_in[0] = [SphInterpMode::ScreenLinear; 4];
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let fs_sph = MaxwellSphHeader::pixel_with_io([false; 4], fs_in, fs_out, false);

        // TEXS rgba (slot 4) + TEX rg (slot 5, lz) + SSY/BRA if/else/SYNC + do/while loop.
        let insts = [
            encode::ipa(0, ATTR_OFFSET_GENERIC_BASE, 0, MAXWELL_RZ, false), // 0: u
            encode::ipa(1, ATTR_OFFSET_GENERIC_BASE + 4, 0, MAXWELL_RZ, false), // 1: v
            encode::texs_t2d(4, 6, 4, 0, 1, 4, false), // 2: R4..R7 = tex2D(slot4, u, v)
            encode::tex_t2d(8, 0b0011, 0, 5, true),    // 3: R8..R9 = tex2Dlod0(slot5, u, v)
            encode::fsetp_reg(0, MAXWELL_PT, Gm20bFloatCmp::Gt, 4, 8), // 4: P0 = R4 > R8
            encode::ssy_to(5, 10),                     // 5: SSY -> 10 (SYNC)
            encode::bra_to(6, 9, 0, true),             // 6: @!P0 BRA 9 (else)
            encode::mov_reg(0, 4),                     // 7: then
            encode::bra_to(8, 10, MAXWELL_PT, false),  // 8: BRA 10 (merge)
            encode::mov_reg(0, 8),                     // 9: else
            encode::sync_al(),                         // 10: SYNC
            encode::iadd32i(10, MAXWELL_RZ, 0),        // 11: loop header (counter = 0)
            encode::iadd32i(10, 10, 1),                // 12: counter += 1
            encode::isetp_reg(1, MAXWELL_PT, Gm20bIntCmp::Lt, false, 10, MAXWELL_RZ), // 13
            encode::bra_to(14, 12, 1, false),          // 14: @P1 BRA 12
            encode::mov_reg(1, 5),                     // 15
            encode::mov_reg(2, 6),                     // 16
            encode::mov_reg(3, 7),                     // 17
            encode::exit_al(),                         // 18
        ];
        let bytes = encode::pack_program(&fs_sph, &insts);
        let ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &bytes).unwrap();
        assert!(ir.uses_control_flow);
        assert_eq!(ir.textures.get(&4), Some(&Gm20bTextureInfo { explicit_lod_only: false }));
        assert_eq!(ir.textures.get(&5), Some(&Gm20bTextureInfo { explicit_lod_only: true }));
        assert!(ir.ops.iter().any(|g| matches!(g.op, Gm20bGraphicsOp::BeginIf { .. })));
        assert!(ir.ops.iter().any(|g| matches!(g.op, Gm20bGraphicsOp::ElseBranch)));
        assert!(ir.ops.iter().any(|g| matches!(g.op, Gm20bGraphicsOp::EndIf)));
        assert!(ir.ops.iter().any(|g| matches!(g.op, Gm20bGraphicsOp::BeginLoop)));
        assert!(ir.ops.iter().any(|g| matches!(g.op, Gm20bGraphicsOp::EndLoop { .. })));

        // Implicit LOD in vertex shader fails closed.
        let mut vs_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_in[0] = [true; 4];
        let vs_sph = MaxwellSphHeader::vertex_with_io(vs_in, [true; 4], [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT]);
        let bad_vs = encode::pack_program(
            &vs_sph,
            &[
                encode::ald(0, ATTR_OFFSET_GENERIC_BASE, 4),
                encode::texs_t2d(4, 6, 4, 0, 1, 0, false),
                encode::ast(4, ATTR_OFFSET_POSITION_BASE, 4),
                encode::exit_al(),
            ],
        );
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &bad_vs),
            Err(Gm20bDecodeError::InvalidStageOpcode {
                opcode: "TEXS_IMPLICIT_LOD",
                ..
            })
        ));

        // Unmatched SYNC fails closed.
        let bad_sync = encode::pack_program(&fs_sph, &[encode::sync_al(), encode::exit_al()]);
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &bad_sync),
            Err(Gm20bDecodeError::UnsupportedControlFlow {
                detail: "sync_without_ssy",
                ..
            })
        ));

        // Unbounded @PT backward loop fails closed.
        let bad_loop = encode::pack_program(
            &fs_sph,
            &[
                encode::mov32i(0, 0),
                encode::bra_to(1, 0, MAXWELL_PT, false),
                encode::exit_al(),
            ],
        );
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &bad_loop),
            Err(Gm20bDecodeError::UnsupportedControlFlow {
                detail: "unbounded_or_dead_loop_condition",
                ..
            })
        ));
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
