//! Switch GM20B (SM53) straight-line graphics shader decoder and IR lowering.
//!
//! Supported instruction encodings are transcribed verbatim from the
//! MIT-licensed `envytools/envydis/gm107.c` reference table (with `FADD`/`FADD32I`
//! delegated directly to `maxwell_sm53_fadd::decode_sm53_fadd`). Headers are
//! parsed by `maxwell_sph` using MIT `NVIDIA/open-gpu-doc/classes/3d/cla097sph.h`.
//! No GPL-3.0 code is used.
//!
//! SCOPE BOUNDARY:
//! Accepts single-block straight-line Vertex and Fragment programs using:
//! `NOP`, unconditional `EXIT` (with optional trailing `NOP` / self-`BRA` pad),
//! `ALD` (VS generic inputs), `AST` (VS position & generic outputs),
//! `IPA` (FS `pass`, `multiply`, `constant` — rejecting `sc`, `centroid`, `offset`, `idx`),
//! `MOV` (reg / cbuf / s20), `MOV32I`,
//! `FADD` / `FADD32I`, `FMUL` (reg / cbuf / f20) / `FMUL32I`,
//! `FFMA` (reg / cbuf_r / cbuf_m / f20; `FFMA32I` intentionally excluded).
//! Every unknown opcode, non-PT predicate, `.CC`, non-RN rounding mode,
//! unsupported SPH feature, or branch control flow fails closed.

use crate::maxwell_shader_instruction::MaxwellShaderInstructionWord;
use crate::maxwell_shader_ir::ShaderStage;
use crate::maxwell_shader_program::{
    MaxwellShaderProgramView, ShaderProgramReadError, ShaderProgramWordKind,
    GRAPHICS_SHADER_HEADER_BYTES, MAX_SHADER_PROGRAM_CODE_BYTES,
};
use crate::maxwell_sm53_fadd::{decode_sm53_fadd, MaxwellSm53FAddSource2, SM53_CBUF_WORDS};
use crate::maxwell_sph::{
    parse_maxwell_sph_v3_for_stage, MaxwellSphHeader, SphError, SphInterpMode, SphShaderType,
    SphStageIo,
    ATTR_OFFSET_GENERIC_BASE, ATTR_OFFSET_GENERIC_END, ATTR_OFFSET_POSITION_BASE,
    MAXWELL_COLOR_TARGET_COUNT,
};
use std::collections::HashMap;

/// Maxwell register index representing the hardwired zero register `RZ` (`0.0`).
pub const MAXWELL_RZ: u8 = 255;
/// Maxwell predicate selector representing the always-true predicate `PT`.
pub const MAXWELL_PT: u8 = 7;
/// Maximum Maxwell constant buffer bank count exposed on Tegra GM20B (`c0..c17`).
pub const MAXWELL_CBUF_BANKS: u8 = 18;
/// Safety cap on instructions lowered per single-block graphics program.
pub const MAX_GM20B_GRAPHICS_INSTRUCTIONS: usize = 16_384;

const NOP_VALUE: u64 = 0x50b0_0000_0000_0000;
const NOP_MASK: u64 = 0xfff8_0000_0000_0000;

const EXIT_VALUE: u64 = 0xe300_0000_0000_0000;
const EXIT_MASK: u64 = 0xfff0_0000_0000_0000;

const BRA_REL_VALUE: u64 = 0xe240_0000_0000_0000;
const BRA_REL_MASK: u64 = 0xfff0_0000_0000_0020;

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

const TLD_B_VALUE: u64 = 0xdd38_0000_0000_0000;
const TLD_B_MASK: u64 = 0xff38_0000_0000_0000;

const COND_AL: u8 = 0x0f;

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
fn decode_cbuf_ref(raw: u64) -> (u8, i32) {
    let index = ((raw >> 34) & 0x1f) as u8;
    let offset = sign_extend_14(((raw >> 20) & 0x3fff) as u16) * 4;
    (index, offset)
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
    /// B197 TLD.B.LZ: 2D texel fetch with a compile-time packed NVN handle.
    TextureFetch2DLevelZero { dst: u8, coordinate_register: u8, texture_index: u32, sampler_index: u32 },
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

/// Reflected fragment generic input slot with uniform interpolation mode across read components.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gm20bFragmentInput {
    pub mode: SphInterpMode,
    pub components: [bool; 4],
}

/// Validated, stage-checked single-block GM20B graphics program IR.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Gm20bGraphicsIr {
    pub stage: ShaderStage,
    pub sph: MaxwellSphHeader,
    pub ops: Vec<Gm20bGraphicsOp>,
    /// Vertex generic inputs actually read (`location -> component mask`).
    pub vertex_inputs: HashMap<u8, [bool; 4]>,
    /// Vertex `BuiltIn Position` components written by `AST`.
    pub vertex_writes_position: [bool; 4],
    /// Vertex generic outputs written by `AST` (`location -> component mask`).
    pub vertex_generic_outputs: HashMap<u8, [bool; 4]>,
    /// Fragment generic inputs read (`location -> mode + component mask`).
    pub fragment_inputs: HashMap<u8, Gm20bFragmentInput>,
    /// True if fragment shader reads `BuiltIn FragCoord` (directly or for perspective `IPA`).
    pub reads_frag_coord: bool,
    /// Fragment color output targets enabled in SPH (`RT0..RT7 -> RGBA mask`).
    pub fragment_color_outputs: [[bool; 4]; MAXWELL_COLOR_TARGET_COUNT],
    /// Fragment `(rt, component)` mapped sequentially to `R0, R1, ...`.
    pub fragment_color_registers: Vec<(u8, u8)>,
    /// Optional fragment depth output GPR (`BuiltIn FragDepth`).
    pub fragment_depth_register: Option<u8>,
    /// Reflected constant-buffer banks referenced by `MOV` / `FADD` / `FMUL` / `FFMA`.
    pub constant_buffers: HashMap<u8, Gm20bConstantBufferInfo>,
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
    InvalidStageOpcode { slot_index: usize, stage: ShaderStage, opcode: &'static str },
    InvalidRegisterRange { slot_index: usize, base: u8, count: u8 },
    InvalidAttributeOffset { slot_index: usize, offset: u32, count: u8 },
    SphIoMismatch { slot_index: usize, detail: &'static str },
    MixedInterpolationMode { slot_index: usize, location: u8 },
    ConstantBufferOutOfRange { slot_index: usize, index: u8, byte_offset: i32 },
    MissingDeclaredOutput { detail: &'static str },
    AllocationFailure,
}

fn validate_cbuf(
    slot_index: usize,
    index: u8,
    byte_offset: i32,
    cbufs: &mut HashMap<u8, Gm20bConstantBufferInfo>,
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

fn require_pt_predicate(slot_index: usize, raw: u64) -> Result<(), Gm20bDecodeError> {
    let pred = ((raw >> 16) & 0x7) as u8;
    let inv = bit(raw, 19);
    if pred != MAXWELL_PT || inv {
        return Err(Gm20bDecodeError::PredicatedInstruction { slot_index, raw });
    }
    Ok(())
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
    if sph.kills_pixels {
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
        fragment_color_registers.try_reserve_exact(MAXWELL_COLOR_TARGET_COUNT * 4)
            .map_err(|_| Gm20bDecodeError::AllocationFailure)?;
        for (render_target, components) in omap_color.iter().enumerate() {
            for (component, &enabled) in components.iter().enumerate() {
                if enabled {
                    fragment_color_registers.push((render_target as u8, component as u8));
                }
            }
        }
        if *omap_depth {
            let depth_gpr = fragment_color_registers.len();
            if depth_gpr >= usize::from(MAXWELL_RZ) {
                return Err(Gm20bDecodeError::UnsupportedSphFeature("too_many_ps_outputs"));
            }
            fragment_depth_register = Some(depth_gpr as u8);
        }
    }

    let mut ops = Vec::new();
    ops.try_reserve_exact(view.words().len())
        .map_err(|_| Gm20bDecodeError::AllocationFailure)?;
    let mut vertex_inputs: HashMap<u8, [bool; 4]> = HashMap::new();
    vertex_inputs.try_reserve(crate::maxwell_sph::MAXWELL_GENERIC_ATTR_COUNT)
        .map_err(|_| Gm20bDecodeError::AllocationFailure)?;
    let mut vertex_writes_position = [false; 4];
    let mut vertex_generic_outputs: HashMap<u8, [bool; 4]> = HashMap::new();
    vertex_generic_outputs.try_reserve(crate::maxwell_sph::MAXWELL_GENERIC_ATTR_COUNT)
        .map_err(|_| Gm20bDecodeError::AllocationFailure)?;
    let mut fragment_inputs: HashMap<u8, Gm20bFragmentInput> = HashMap::new();
    fragment_inputs.try_reserve(crate::maxwell_sph::MAXWELL_GENERIC_ATTR_COUNT)
        .map_err(|_| Gm20bDecodeError::AllocationFailure)?;
    let mut constant_buffers: HashMap<u8, Gm20bConstantBufferInfo> = HashMap::new();
    constant_buffers.try_reserve(usize::from(MAXWELL_CBUF_BANKS))
        .map_err(|_| Gm20bDecodeError::AllocationFailure)?;
    let mut known_register_constants = [None; 255];
    let mut reads_frag_coord = false;
    let mut uses_ftz = false;
    let mut seen_instruction = false;
    let mut seen_exit = false;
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
            let target = parse_attr_offset(slot_index, offset, count, false)?;
            let Gm20bAttrTarget::Generic {
                location,
                first_component,
            } = target else {
                return Err(Gm20bDecodeError::InvalidAttributeOffset {
                    slot_index, offset, count,
                });
            };
            let SphStageIo::Vtg { imap_generic, .. } = &sph.io else {
                return Err(Gm20bDecodeError::SphIoMismatch {
                    slot_index, detail: "vertex_sph_io_variant",
                });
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
                for index in 0..count {
                    known_register_constants[usize::from(dst + index)] = None;
                }
                ops.push(Gm20bGraphicsOp::LoadVertexGeneric {
                    dst,
                    location,
                    first_component,
                    count,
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
                return Err(Gm20bDecodeError::SphIoMismatch {
                    slot_index, detail: "vertex_sph_io_variant",
                });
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
            ops.push(Gm20bGraphicsOp::StoreVertexOutput { src, target, count });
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
                return Err(Gm20bDecodeError::SphIoMismatch {
                    slot_index, detail: "pixel_sph_io_variant",
                });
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
                    known_register_constants[usize::from(dst)] = None;
                    ops.push(Gm20bGraphicsOp::LoadFragCoord {
                        dst,
                        component: first_component,
                        saturate,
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
                    known_register_constants[usize::from(dst)] = None;
                    ops.push(Gm20bGraphicsOp::InterpolateGeneric {
                        dst,
                        location,
                        component: first_component,
                        mode,
                        saturate,
                    });
                }
            }
            continue;
        }

        if (raw & MOV_REG_MASK) == MOV_REG_VALUE {
            require_pt_predicate(slot_index, raw)?;
            if ((raw >> 39) & 0xf) != 0xf {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "mov_partial_lane_mask",
                });
            }
            let dst = (raw & 0xff) as u8;
            let src = ((raw >> 20) & 0xff) as u8;
            known_register_constants[usize::from(dst)] =
                known_register_constants[usize::from(src)];
            ops.push(Gm20bGraphicsOp::Mov {
                dst,
                src: Gm20bOperand::Register(src),
            });
            continue;
        }

        if (raw & MOV_CBUF_MASK) == MOV_CBUF_VALUE {
            require_pt_predicate(slot_index, raw)?;
            if ((raw >> 39) & 0xf) != 0xf {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "mov_partial_lane_mask",
                });
            }
            let (index, byte_offset) = decode_cbuf_ref(raw);
            let word_offset = validate_cbuf(slot_index, index, byte_offset, &mut constant_buffers)?;
            let dst = (raw & 0xff) as u8;
            known_register_constants[usize::from(dst)] = None;
            ops.push(Gm20bGraphicsOp::Mov {
                dst,
                src: Gm20bOperand::ConstantBuffer { index, word_offset },
            });
            continue;
        }

        if (raw & MOV_S20_MASK) == MOV_S20_VALUE {
            require_pt_predicate(slot_index, raw)?;
            if ((raw >> 39) & 0xf) != 0xf {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "mov_partial_lane_mask",
                });
            }
            let low = ((raw >> 20) & 0x7ffff) as u32;
            let high = ((raw >> 56) & 1) as u32;
            let signed = sign_extend_20(low | (high << 19));
            let dst = (raw & 0xff) as u8;
            let bits = signed as u32;
            known_register_constants[usize::from(dst)] = Some(bits);
            ops.push(Gm20bGraphicsOp::Mov {
                dst,
                src: Gm20bOperand::FloatBits(bits),
            });
            continue;
        }

        if (raw & MOV32I_MASK) == MOV32I_VALUE {
            require_pt_predicate(slot_index, raw)?;
            if ((raw >> 12) & 0xf) != 0xf {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "mov32i_partial_lane_mask",
                });
            }
            let dst = (raw & 0xff) as u8;
            let bits = ((raw >> 20) & 0xffff_ffff) as u32;
            known_register_constants[usize::from(dst)] = Some(bits);
            ops.push(Gm20bGraphicsOp::Mov {
                dst,
                src: Gm20bOperand::FloatBits(bits),
            });
            continue;
        }


        if (raw & TLD_B_MASK) == TLD_B_VALUE {
            require_pt_predicate(slot_index, raw)?;
            if bit(raw, 35)
                || bit(raw, 50)
                || bit(raw, 28)
                || ((raw >> 29) & 0x3) != 1
                || ((raw >> 31) & 0xf) != 0xf
                || ((raw >> 36) & 0x1fff) != 0
            {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "tld_b_requires_2d_lz_rgba_no_aoffi_no_ms",
                });
            }
            let dst = (raw & 0xff) as u8;
            let coordinate_register = ((raw >> 8) & 0xff) as u8;
            let handle_register = ((raw >> 20) & 0xff) as u8;
            if usize::from(dst) + 4 > usize::from(MAXWELL_RZ)
                || coordinate_register == MAXWELL_RZ
                || usize::from(coordinate_register) + 1 >= usize::from(MAXWELL_RZ)
                || handle_register == MAXWELL_RZ
            {
                return Err(Gm20bDecodeError::InvalidRegisterRange {
                    slot_index,
                    base: dst,
                    count: 4,
                });
            }
            let packed_handle = known_register_constants[usize::from(handle_register)]
                .ok_or(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "tld_b_dynamic_bindless_handle",
                })?;
            let handle = crate::maxwell_texture_state::decode_nvn_texture_handle(packed_handle);
            for index in 0..4 {
                known_register_constants[usize::from(dst + index)] = None;
            }
            ops.push(Gm20bGraphicsOp::TextureFetch2DLevelZero {
                dst,
                coordinate_register,
                texture_index: handle.texture_index,
                sampler_index: handle.sampler_index,
            });
            continue;
        }

        if (raw & FMUL_REG_MASK) == FMUL_REG_VALUE
            || (raw & FMUL_CBUF_MASK) == FMUL_CBUF_VALUE
            || (raw & FMUL_F20_MASK) == FMUL_F20_VALUE
        {
            require_pt_predicate(slot_index, raw)?;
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
            known_register_constants[usize::from((raw & 0xff) as u8)] = None;
            ops.push(Gm20bGraphicsOp::FMul {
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
            });
            continue;
        }

        if (raw & FMUL32I_MASK) == FMUL32I_VALUE {
            require_pt_predicate(slot_index, raw)?;
            let ftz_mode = (raw >> 53) & 3;
            if ftz_mode > 1 || bit(raw, 52) {
                return Err(Gm20bDecodeError::UnsupportedModifier {
                    slot_index,
                    detail: "fmul32i_modifier",
                });
            }
            uses_ftz |= ftz_mode == 1;
            ops.push(Gm20bGraphicsOp::FMul {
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
            });
            continue;
        }

        if (raw & FFMA_CBUF_MASK) == FFMA_REG_VALUE
            || (raw & FFMA_CBUF_MASK) == FFMA_CBUF_R_VALUE
            || (raw & FFMA_CBUF_MASK) == FFMA_CBUF_M_VALUE
            || (raw & FFMA_F20_MASK) == FFMA_F20_VALUE
        {
            require_pt_predicate(slot_index, raw)?;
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
            known_register_constants[usize::from((raw & 0xff) as u8)] = None;
            ops.push(Gm20bGraphicsOp::FFma {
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
            if decoded.predicate != MAXWELL_PT || decoded.predicate_inverted {
                return Err(Gm20bDecodeError::PredicatedInstruction { slot_index, raw });
            }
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
            known_register_constants[usize::from(decoded.destination)] = None;
            ops.push(Gm20bGraphicsOp::FAdd {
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

    Ok(Gm20bGraphicsIr {
        stage,
        sph,
        ops,
        vertex_inputs,
        vertex_writes_position,
        vertex_generic_outputs,
        fragment_inputs,
        reads_frag_coord,
        fragment_color_outputs,
        fragment_color_registers,
        fragment_depth_register,
        constant_buffers,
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
    // Generic locations are a fixed 0..32 hardware domain. Iterate this
    // bounded domain rather than HashMap order so validation errors stay stable.
    for location in 0..crate::maxwell_sph::MAXWELL_GENERIC_ATTR_COUNT {
        let Some(fs_in) = fragment.fragment_inputs.get(&(location as u8)) else {
            continue;
        };
        let Some(vs_out) = vertex.vertex_generic_outputs.get(&(location as u8)) else {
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

/// Test-only encoders for constructing GM20B decoder fixtures.
#[cfg(test)]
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

    /// Test encoder for the documented GM20B bindless 2D TLD.B.LZ form.
    pub fn tld_b_2d_lz_rgba(dst: u8, coordinate_register: u8, handle_register: u8) -> u64 {
        with_pt(
            TLD_B_VALUE
                | u64::from(dst)
                | (u64::from(coordinate_register) << 8)
                | (u64::from(handle_register) << 20)
                | (1u64 << 29)
                | (0xfu64 << 31),
        )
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
}

/// Builds a synthetic passthrough GM20B Vertex + Fragment pair for decoder tests.
/// This is not a game shader and must not be run as a production startup check.
#[cfg(test)]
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

/// Checks the fixed GM20B ABI constants without constructing synthetic shaders.
/// Decoder and linkage behavior is covered by the `#[cfg(test)]` fixture suite.
pub fn abi_self_check() -> bool {
    MAXWELL_PT == 7
        && MAXWELL_RZ == u8::MAX
        && MAXWELL_CBUF_BANKS == 18
        && MAXWELL_COLOR_TARGET_COUNT > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_sph::MAXWELL_GENERIC_ATTR_COUNT;


    #[test]
    fn decodes_static_handle_bindless_tld_b_2d_level_zero_fetch() {
        let fs_sph = MaxwellSphHeader::pixel_with_io(
            [false; 4],
            [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            {
                let mut outputs = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
                outputs[0] = [true; 4];
                outputs
            },
            false,
        );
        let packed_handle = (0xabcu32 << 20) | 0x54321;
        let fs = encode::pack_program(
            &fs_sph,
            &[
                encode::mov32i(12, packed_handle),
                encode::tld_b_2d_lz_rgba(0, 4, 12),
                encode::exit_al(),
            ],
        );
        let ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &fs)
            .expect("static bindless TLD.B should decode");
        assert_eq!(
            ir.ops,
            vec![
                Gm20bGraphicsOp::Mov {
                    dst: 12,
                    src: Gm20bOperand::FloatBits(packed_handle),
                },
                Gm20bGraphicsOp::TextureFetch2DLevelZero {
                    dst: 0,
                    coordinate_register: 4,
                    texture_index: 0x54321,
                    sampler_index: 0xabc,
                },
            ],
        );
    }

    #[test]
    fn rejects_dynamic_or_unsupported_tld_b_handles_and_layouts() {
        let fs_sph = MaxwellSphHeader::pixel_with_io(
            [false; 4],
            [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            [[false; 4]; MAXWELL_COLOR_TARGET_COUNT],
            false,
        );
        let dynamic = encode::pack_program(
            &fs_sph,
            &[encode::tld_b_2d_lz_rgba(0, 4, 12), encode::exit_al()],
        );
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &dynamic),
            Err(Gm20bDecodeError::UnsupportedModifier {
                detail: "tld_b_dynamic_bindless_handle",
                ..
            })
        ));

        let wrong_dimension = encode::tld_b_2d_lz_rgba(0, 4, 12) & !(0x3u64 << 29);
        let wrong_dimension = wrong_dimension | (2u64 << 29);
        let invalid = encode::pack_program(&fs_sph, &[encode::mov32i(12, 1), wrong_dimension, encode::exit_al()]);
        assert!(matches!(
            decode_and_lower_gm20b_graphics_program(ShaderStage::Fragment, &invalid),
            Err(Gm20bDecodeError::UnsupportedModifier {
                detail: "tld_b_requires_2d_lz_rgba_no_aoffi_no_ms",
                ..
            })
        ));
    }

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
    fn composes_vertex_a_then_vertex_b_with_merged_sph_and_aligned_scheduler_streams() {
        let mut a_inputs = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        a_inputs[0] = [true; 4];
        let mut a_sph = MaxwellSphHeader::vertex_with_io(
            a_inputs,
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        a_sph.shader_type = SphShaderType::VertexA;
        // Two instructions plus EXIT leaves a partial three-slot scheduler group.
        let a = encode::pack_program(
            &a_sph,
            &[
                encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4),
                encode::exit_al(),
            ],
        );

        let mut b_inputs = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        b_inputs[1] = [true; 4];
        let mut b_outputs = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        b_outputs[0] = [true; 4];
        let b_sph = MaxwellSphHeader::vertex_with_io(
            b_inputs,
            [false; 4],
            b_outputs,
        );
        let b = encode::pack_program(
            &b_sph,
            &[
                encode::ald(4, ATTR_OFFSET_GENERIC_BASE + 16, 4),
                encode::ast(4, ATTR_OFFSET_GENERIC_BASE, 4),
                encode::exit_al(),
            ],
        );

        let combined = compose_gm20b_vertex_a_b_program(&a, &b).unwrap();
        let view = MaxwellShaderProgramView::new(ShaderStage::Vertex, &combined).unwrap();
        assert_eq!(view.code_bytes().len() % 32, 0);
        let merged = parse_maxwell_sph_v3_for_stage(
            view.graphics_header().unwrap(),
            ShaderStage::Vertex,
        ).unwrap();
        assert_eq!(merged.shader_type, SphShaderType::Vertex);

        let ir = decode_and_lower_gm20b_graphics_program(ShaderStage::Vertex, &combined).unwrap();
        assert_eq!(ir.vertex_writes_position, [true; 4]);
        assert_eq!(ir.vertex_inputs[&1], [true; 4]);
        assert_eq!(ir.vertex_generic_outputs[&0], [true; 4]);
    }

    #[test]
    fn vertex_a_composer_rejects_unknown_conditional_exit_and_wrong_stage_headers() {
        let mut a_sph = MaxwellSphHeader::vertex_with_io(
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        a_sph.shader_type = SphShaderType::VertexA;
        let unsupported_exit = encode::exit_al() & !0x1f;
        let a = encode::pack_program(
            &a_sph,
            &[
                encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4),
                unsupported_exit,
                encode::exit_al(),
            ],
        );
        let b_sph = MaxwellSphHeader::vertex_with_io(
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            [false; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        let b = encode::pack_program(&b_sph, &[encode::exit_al()]);
        assert_eq!(
            compose_gm20b_vertex_a_b_program(&a, &b),
            Err(Gm20bVertexCompositionError::UnsupportedVertexControlFlow),
        );

        let mut normal_vertex_header = b_sph;
        normal_vertex_header.shader_type = SphShaderType::VertexA;
        let wrong_b = encode::pack_program(&normal_vertex_header, &[encode::exit_al()]);
        let simple_a = encode::pack_program(&a_sph, &[encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4), encode::exit_al()]);
        assert_eq!(
            compose_gm20b_vertex_a_b_program(&simple_a, &wrong_b),
            Err(Gm20bVertexCompositionError::InvalidVertexBHeader),
        );
    }

    #[test]
    fn classifies_vertex_a_fcsm_tr_guard_independent_of_predicate_encoding() {
        let raw = EXIT_VALUE | (u64::from(MAXWELL_PT) << 16) | 0x1c;
        assert_eq!(
            classify_gm20b_exit_instruction(raw),
            Gm20bExitInstructionClass::VertexAConditionalFcsMTr,
        );
        // FCSM_TR remains the same never-taken CC guard with another
        // predicate selector and its inversion bit set.
        assert_eq!(
            classify_gm20b_exit_instruction(EXIT_VALUE | (2 << 16) | (1 << 19) | 0x1c),
            Gm20bExitInstructionClass::VertexAConditionalFcsMTr,
        );
        // For AL EXIT, the ordinary bounded decoder still requires PT.
        assert_eq!(
            classify_gm20b_exit_instruction(EXIT_VALUE | (2 << 16) | 0x0f),
            Gm20bExitInstructionClass::Unsupported,
        );
    }

    #[test]
    fn abi_self_check_passes() {
        assert!(abi_self_check());
    }
}
