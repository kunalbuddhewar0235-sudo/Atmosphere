//! Switch GM20B (SM53) FADD/FADD32I decoder, reference semantics and IR lowering.
//!
//! This is a deliberately bounded Switch-specific vertical slice. Encoding facts
//! are transcribed from the public SM53 [FADD](https://scarletnx.github.io/manual/sm53/FADD.html)
//! and [FADD32I](https://scarletnx.github.io/manual/sm53/FADD32I.html) field tables;
//! Switchbrew independently documents the Switch shader word/scheduler format.
//! No ScarletNX/GPL-3.0 implementation is copied. Only these four FADD source
//! forms are accepted; every other instruction fails closed.

use crate::maxwell_shader_instruction::MaxwellShaderInstructionWord;
use crate::maxwell_shader_ir::{
    BasicBlock, BinaryOp, BlockId, Operation, ScalarKind, ShaderInstruction,
    ShaderModule, ShaderStage, Terminator, UnaryOp, ValidationError, ValueDefinition,
    ValueId, ValueType,
};
use crate::maxwell_shader_program::{MaxwellShaderProgramView, ShaderProgramReadError};

pub const MAX_SM53_FADD_INSTRUCTIONS: usize = 65_536;
pub const SM53_CBUF_WORDS: usize = 16_384;
pub const SM53_CBUF_BIAS_WORDS: i32 = 8_192;

const FADD_REGISTER_VALUE: u64 = 0x5c58_0000_0000_0000;
const FADD_CBUF_VALUE: u64 = 0x4c58_0000_0000_0000;
const FADD_IMM20_VALUE: u64 = 0x3858_0000_0000_0000;
const FADD32I_VALUE: u64 = 0x0800_0000_0000_0000;
const FADD_REGISTER_MASK: u64 = 0xfff8_0000_0000_0000;
const FADD_CBUF_MASK: u64 = 0xfff8_0000_0000_0000;
const FADD_IMM20_MASK: u64 = 0xfef8_0000_0000_0000;
const FADD32I_MASK: u64 = 0xfc00_0000_0000_0000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellSm53FAddForm {
    Register,
    ConstantBuffer,
    Immediate20,
    Immediate32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellSm53FloatModifiers {
    pub absolute: bool,
    pub negate: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellSm53FAddSource2 {
    Register { register: u8 },
    ConstantBuffer { index: u8, byte_offset: i32 },
    /// The split 20-bit instruction payload. Convert to f32 bits by shifting
    /// left 12; the sign is the split high bit at instruction bit 56.
    Immediate20 { encoded_bits: u32 },
    /// Exact 32-bit IEEE-754 payload from instruction bits 20..51.
    Immediate32 { bits: u32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellSm53FAdd {
    pub instruction: MaxwellShaderInstructionWord,
    pub form: MaxwellSm53FAddForm,
    pub destination: u8,
    pub source1: u8,
    pub source1_modifiers: MaxwellSm53FloatModifiers,
    pub source2: MaxwellSm53FAddSource2,
    pub source2_modifiers: MaxwellSm53FloatModifiers,
    pub predicate: u8,
    pub predicate_inverted: bool,
    pub flush_to_zero: bool,
    /// FADD forms encode RN, RM, RP or RZ in bits 39..40. FADD32I has no field.
    pub rounding_mode: Option<u8>,
    /// FADD .CC is decoded but not lowered until Maxwell condition-code semantics exist.
    pub update_condition_codes: bool,
    /// FADD32I has no SAT field; None is intentionally different from false.
    pub saturate: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellSm53FAddDecodeError {
    UnknownOpcode { instruction: MaxwellShaderInstructionWord },
}

fn bit(raw: u64, index: u32) -> bool {
    raw & (1u64 << index) != 0
}

fn sign_extend_14(value: u16) -> i32 {
    let value = i32::from(value & 0x3fff);
    if value & 0x2000 != 0 {
        value - 0x4000
    } else {
        value
    }
}

/// Decode exactly the four SM53 FADD source forms documented for the Switch
/// GM20B. Predicate selectors are kept encoded; selector 7 is PT (always true).
pub fn decode_sm53_fadd(
    instruction: MaxwellShaderInstructionWord,
) -> Result<MaxwellSm53FAdd, MaxwellSm53FAddDecodeError> {
    let raw = instruction.raw;
    let form = if raw & FADD_REGISTER_MASK == FADD_REGISTER_VALUE {
        MaxwellSm53FAddForm::Register
    } else if raw & FADD_CBUF_MASK == FADD_CBUF_VALUE {
        MaxwellSm53FAddForm::ConstantBuffer
    } else if raw & FADD_IMM20_MASK == FADD_IMM20_VALUE {
        MaxwellSm53FAddForm::Immediate20
    } else if raw & FADD32I_MASK == FADD32I_VALUE {
        MaxwellSm53FAddForm::Immediate32
    } else {
        return Err(MaxwellSm53FAddDecodeError::UnknownOpcode { instruction });
    };

    let destination = (raw & 0xff) as u8;
    let source1 = ((raw >> 8) & 0xff) as u8;
    let predicate = ((raw >> 16) & 0x7) as u8;
    let predicate_inverted = bit(raw, 19);

    let (source1_modifiers, source2_modifiers, source2, flush_to_zero, rounding_mode, update_condition_codes, saturate) =
        match form {
            MaxwellSm53FAddForm::Register => (
                MaxwellSm53FloatModifiers {
                    absolute: bit(raw, 46),
                    negate: bit(raw, 48),
                },
                MaxwellSm53FloatModifiers {
                    absolute: bit(raw, 49),
                    negate: bit(raw, 45),
                },
                MaxwellSm53FAddSource2::Register {
                    register: ((raw >> 20) & 0xff) as u8,
                },
                bit(raw, 44),
                Some(((raw >> 39) & 0x3) as u8),
                bit(raw, 47),
                Some(bit(raw, 50)),
            ),
            MaxwellSm53FAddForm::ConstantBuffer => {
                let index = ((raw >> 34) & 0x1f) as u8;
                let encoded_offset = ((raw >> 20) & 0x3fff) as u16;
                (
                    MaxwellSm53FloatModifiers {
                        absolute: bit(raw, 46),
                        negate: bit(raw, 48),
                    },
                    MaxwellSm53FloatModifiers {
                        absolute: bit(raw, 49),
                        negate: bit(raw, 45),
                    },
                    MaxwellSm53FAddSource2::ConstantBuffer {
                        index,
                        byte_offset: sign_extend_14(encoded_offset) * 4,
                    },
                    bit(raw, 44),
                    Some(((raw >> 39) & 0x3) as u8),
                    bit(raw, 47),
                    Some(bit(raw, 50)),
                )
            }
            MaxwellSm53FAddForm::Immediate20 => {
                let low = (raw >> 20) & 0x7ffff;
                let high = (raw >> 56) & 1;
                (
                    MaxwellSm53FloatModifiers {
                        absolute: bit(raw, 46),
                        negate: bit(raw, 48),
                    },
                    MaxwellSm53FloatModifiers {
                        absolute: bit(raw, 49),
                        negate: bit(raw, 45),
                    },
                    MaxwellSm53FAddSource2::Immediate20 {
                        encoded_bits: (low | (high << 19)) as u32,
                    },
                    bit(raw, 44),
                    Some(((raw >> 39) & 0x3) as u8),
                    bit(raw, 47),
                    Some(bit(raw, 50)),
                )
            }
            MaxwellSm53FAddForm::Immediate32 => (
                MaxwellSm53FloatModifiers {
                    absolute: bit(raw, 54),
                    negate: bit(raw, 56),
                },
                MaxwellSm53FloatModifiers {
                    absolute: bit(raw, 57),
                    negate: bit(raw, 53),
                },
                MaxwellSm53FAddSource2::Immediate32 {
                    bits: ((raw >> 20) & 0xffff_ffff) as u32,
                },
                bit(raw, 55),
                None,
                bit(raw, 52),
                None,
            ),
        };

    Ok(MaxwellSm53FAdd {
        instruction,
        form,
        destination,
        source1,
        source1_modifiers,
        source2,
        source2_modifiers,
        predicate,
        predicate_inverted,
        flush_to_zero,
        rounding_mode,
        update_condition_codes,
        saturate,
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellSm53FAddOptions {
    /// True when the selected Vulkan device does not provide the native
    /// subnormal behavior and the program's FTZ mode must be emulated.
    pub soft_ftz_emulation: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellSm53FAddLoweringError {
    ProgramRead(ShaderProgramReadError),
    EmptyInstructionStream,
    TooManyInstructions,
    AllocationFailure,
    UnsupportedControl {
        instruction: MaxwellShaderInstructionWord,
        rounding_mode: Option<u8>,
        update_condition_codes: bool,
    },
    Decode {
        instruction_index: usize,
        slot_index: usize,
        program_byte_offset: usize,
        source: MaxwellSm53FAddDecodeError,
    },
    InvalidIr(ValidationError),
}

fn push_value(
    block: &mut BasicBlock,
    next_value: &mut u32,
    scalar: ScalarKind,
    operation: Operation,
) -> ValueId {
    let id = ValueId(*next_value);
    // The input decoder caps this lowering pass at 65,536 guest instructions;
    // each instruction expands to fewer than 32 IR values, so this counter
    // remains far below u32::MAX even at the maximum accepted program size.
    *next_value = next_value.saturating_add(1);
    block.instructions.push(ShaderInstruction {
        result: Some(ValueDefinition {
            id,
            ty: ValueType::scalar(scalar),
        }),
        operation,
    });
    id
}

fn push_side_effect(block: &mut BasicBlock, operation: Operation) {
    block.instructions.push(ShaderInstruction {
        result: None,
        operation,
    });
}

fn push_f32_constant(block: &mut BasicBlock, next: &mut u32, bits: u32) -> ValueId {
    push_value(
        block,
        next,
        ScalarKind::F32,
        Operation::Constant {
            bits: [bits, 0, 0, 0],
        },
    )
}

fn push_bool_constant(block: &mut BasicBlock, next: &mut u32, value: bool) -> ValueId {
    push_value(
        block,
        next,
        ScalarKind::Bool,
        Operation::Constant {
            bits: [u32::from(value), 0, 0, 0],
        },
    )
}

fn lower_source1(
    decoded: &MaxwellSm53FAdd,
    block: &mut BasicBlock,
    next: &mut u32,
) -> ValueId {
    let mut value = if decoded.source1 == 255 {
        push_f32_constant(block, next, 0)
    } else {
        push_value(
            block,
            next,
            ScalarKind::F32,
            Operation::GuestRegisterLoad {
                register: decoded.source1,
            },
        )
    };
    if decoded.source1_modifiers.absolute {
        value = push_value(
            block,
            next,
            ScalarKind::F32,
            Operation::Unary {
                op: UnaryOp::FloatAbs,
                operand: value,
            },
        );
    }
    if decoded.source1_modifiers.negate {
        value = push_value(
            block,
            next,
            ScalarKind::F32,
            Operation::Unary {
                op: UnaryOp::FloatNegate,
                operand: value,
            },
        );
    }
    value
}

fn lower_source2(
    decoded: &MaxwellSm53FAdd,
    block: &mut BasicBlock,
    next: &mut u32,
) -> ValueId {
    let mut value = match decoded.source2 {
        MaxwellSm53FAddSource2::Register { register: 255 } => {
            push_f32_constant(block, next, 0)
        }
        MaxwellSm53FAddSource2::Register { register } => push_value(
            block,
            next,
            ScalarKind::F32,
            Operation::GuestRegisterLoad { register },
        ),
        MaxwellSm53FAddSource2::ConstantBuffer {
            index,
            byte_offset,
        } => push_value(
            block,
            next,
            ScalarKind::F32,
            Operation::GuestConstantBufferLoad { index, byte_offset },
        ),
        MaxwellSm53FAddSource2::Immediate20 { encoded_bits } => {
            push_f32_constant(block, next, encoded_bits << 12)
        }
        MaxwellSm53FAddSource2::Immediate32 { bits } => {
            push_f32_constant(block, next, bits)
        }
    };

    if decoded.source2_modifiers.absolute {
        value = push_value(
            block,
            next,
            ScalarKind::F32,
            Operation::Unary {
                op: UnaryOp::FloatAbs,
                operand: value,
            },
        );
    }
    if decoded.source2_modifiers.negate {
        value = push_value(
            block,
            next,
            ScalarKind::F32,
            Operation::Unary {
                op: UnaryOp::FloatNegate,
                operand: value,
            },
        );
    }
    value
}

/// Lower a bounded compute program containing only the documented SM53
/// FADD/FADD32I family into the repository's typed SSA shader IR. Scheduler
/// words are filtered by the shared program reader. Unknown opcodes fail closed.
pub fn lower_sm53_fadd_compute_program(
    program_image: &[u8],
    options: MaxwellSm53FAddOptions,
) -> Result<ShaderModule, MaxwellSm53FAddLoweringError> {
    let view = MaxwellShaderProgramView::new(ShaderStage::Compute, program_image)
        .map_err(MaxwellSm53FAddLoweringError::ProgramRead)?;
    let mut block = BasicBlock {
        id: BlockId(0),
        parameters: Vec::new(),
        instructions: Vec::new(),
        terminator: Terminator::Return,
    };
    let mut next_value = 0u32;
    let mut instruction_count = 0usize;

    for instruction in view.instructions() {
        // One FADD emits at most 15 SSA values. Reserve headroom before any
        // helper pushes instructions, so metadata growth returns an error
        // instead of panicking when the allocator is under memory pressure.
        block.instructions.try_reserve(16)
            .map_err(|_| MaxwellSm53FAddLoweringError::AllocationFailure)?;
        instruction_count += 1;
        if instruction_count > MAX_SM53_FADD_INSTRUCTIONS {
            return Err(MaxwellSm53FAddLoweringError::TooManyInstructions);
        }
        let decoded = decode_sm53_fadd(instruction).map_err(|source| {
            MaxwellSm53FAddLoweringError::Decode {
                instruction_index: instruction.instruction_index,
                slot_index: instruction.slot_index,
                program_byte_offset: instruction.program_byte_offset,
                source,
            }
        })?;
        if decoded.rounding_mode.is_some_and(|mode| mode != 0) || decoded.update_condition_codes {
            return Err(MaxwellSm53FAddLoweringError::UnsupportedControl {
                instruction: decoded.instruction,
                rounding_mode: decoded.rounding_mode,
                update_condition_codes: decoded.update_condition_codes,
            });
        }

        let mut lhs = lower_source1(&decoded, &mut block, &mut next_value);
        let mut rhs = lower_source2(&decoded, &mut block, &mut next_value);
        if options.soft_ftz_emulation && decoded.flush_to_zero {
            lhs = push_value(
                &mut block,
                &mut next_value,
                ScalarKind::F32,
                Operation::Unary {
                    op: UnaryOp::FloatFlushToZero,
                    operand: lhs,
                },
            );
            rhs = push_value(
                &mut block,
                &mut next_value,
                ScalarKind::F32,
                Operation::Unary {
                    op: UnaryOp::FloatFlushToZero,
                    operand: rhs,
                },
            );
        }

        let mut sum = push_value(
            &mut block,
            &mut next_value,
            ScalarKind::F32,
            Operation::Binary {
                op: BinaryOp::FAdd,
                lhs,
                rhs,
            },
        );
        if options.soft_ftz_emulation && decoded.flush_to_zero {
            sum = push_value(
                &mut block,
                &mut next_value,
                ScalarKind::F32,
                Operation::Unary {
                    op: UnaryOp::FloatFlushToZero,
                    operand: sum,
                },
            );
        }
        if decoded.saturate == Some(true) {
            sum = push_value(
                &mut block,
                &mut next_value,
                ScalarKind::F32,
                Operation::Unary {
                    op: UnaryOp::FloatSaturate,
                    operand: sum,
                },
            );
        }

        let mut predicate = if decoded.predicate == 7 {
            push_bool_constant(
                &mut block,
                &mut next_value,
                !decoded.predicate_inverted,
            )
        } else {
            push_value(
                &mut block,
                &mut next_value,
                ScalarKind::Bool,
                Operation::GuestPredicateLoad {
                    predicate: decoded.predicate,
                },
            )
        };
        if decoded.predicate != 7 && decoded.predicate_inverted {
            predicate = push_value(
                &mut block,
                &mut next_value,
                ScalarKind::Bool,
                Operation::Unary {
                    op: UnaryOp::LogicalNot,
                    operand: predicate,
                },
            );
        }

        // Register 255 is RZ: reads are zero and writes are discarded.
        if decoded.destination != 255 {
            let previous = push_value(
                &mut block,
                &mut next_value,
                ScalarKind::F32,
                Operation::GuestRegisterLoad {
                    register: decoded.destination,
                },
            );
            let selected = push_value(
                &mut block,
                &mut next_value,
                ScalarKind::F32,
                Operation::Select {
                    condition: predicate,
                    on_true: sum,
                    on_false: previous,
                },
            );
            push_side_effect(
                &mut block,
                Operation::GuestRegisterStore {
                    register: decoded.destination,
                    value: selected,
                },
            );
        }
    }

    if instruction_count == 0 {
        return Err(MaxwellSm53FAddLoweringError::EmptyInstructionStream);
    }

    let mut blocks = Vec::new();
    blocks.try_reserve_exact(1)
        .map_err(|_| MaxwellSm53FAddLoweringError::AllocationFailure)?;
    blocks.push(block);
    let module = ShaderModule {
        stage: ShaderStage::Compute,
        entry: BlockId(0),
        resources: Vec::new(),
        blocks,
    };
    module
        .validate()
        .map_err(MaxwellSm53FAddLoweringError::InvalidIr)?;
    Ok(module)
}

/// Runtime state contract for the independent reference evaluator and tests.
pub trait MaxwellSm53FAddState {
    fn read_gpr(&self, register: u8) -> u32;
    fn write_gpr(&mut self, register: u8, bits: u32);
    fn read_predicate(&self, predicate: u8) -> bool;
    fn read_constant_buffer(&self, index: u8, byte_offset: i32) -> Option<u32>;
}

fn apply_modifiers(mut bits: u32, modifiers: MaxwellSm53FloatModifiers) -> u32 {
    if modifiers.absolute {
        bits &= 0x7fff_ffff;
    }
    if modifiers.negate {
        bits ^= 0x8000_0000;
    }
    bits
}

fn flush_subnormal(bits: u32) -> u32 {
    let magnitude = bits & 0x7fff_ffff;
    let exponent = magnitude & 0x7f80_0000;
    let mantissa = magnitude & 0x007f_ffff;
    if exponent == 0 && mantissa != 0 {
        bits & 0x8000_0000
    } else {
        bits
    }
}

/// Execute one decoded FADD using the source-level SM53 reference behavior.
/// This CPU helper is a differential oracle for the generated SPIR-V subset,
/// not a replacement for device measurements or full IEEE exception modeling.
pub fn execute_sm53_fadd(
    decoded: &MaxwellSm53FAdd,
    options: MaxwellSm53FAddOptions,
    state: &mut impl MaxwellSm53FAddState,
) -> Result<bool, ()> {
    if decoded.rounding_mode.is_some_and(|mode| mode != 0) || decoded.update_condition_codes {
        return Err(());
    }
    let predicate = if decoded.predicate == 7 {
        true
    } else {
        state.read_predicate(decoded.predicate)
    } ^ decoded.predicate_inverted;
    if !predicate || decoded.destination == 255 {
        return Ok(false);
    }

    let left = apply_modifiers(
        if decoded.source1 == 255 {
            0
        } else {
            state.read_gpr(decoded.source1)
        },
        decoded.source1_modifiers,
    );

    let right_raw = match decoded.source2 {
        MaxwellSm53FAddSource2::Register { register } => {
            if register == 255 {
                0
            } else {
                state.read_gpr(register)
            }
        }
        MaxwellSm53FAddSource2::ConstantBuffer {
            index,
            byte_offset,
        } => state
            .read_constant_buffer(index, byte_offset)
            .ok_or(())?,
        MaxwellSm53FAddSource2::Immediate20 { encoded_bits } => encoded_bits << 12,
        MaxwellSm53FAddSource2::Immediate32 { bits } => bits,
    };
    let right = apply_modifiers(right_raw, decoded.source2_modifiers);

    let soft_ftz = options.soft_ftz_emulation && decoded.flush_to_zero;
    let left = if soft_ftz { flush_subnormal(left) } else { left };
    let right = if soft_ftz { flush_subnormal(right) } else { right };
    let mut result = (f32::from_bits(left) + f32::from_bits(right)).to_bits();
    if soft_ftz {
        result = flush_subnormal(result);
    }
    if decoded.saturate == Some(true) {
        let value = f32::from_bits(result);
        // Maxwell .SAT clamps finite/infinite values to [0, 1] and flushes
        // NaN results to positive zero.
        result = if value.is_nan() {
            0.0f32.to_bits()
        } else {
            value.clamp(0.0, 1.0).to_bits()
        };
    }
    state.write_gpr(decoded.destination, result);
    Ok(true)
}

pub fn abi_self_check() -> bool {
    MAX_SM53_FADD_INSTRUCTIONS > 0
        && SM53_CBUF_WORDS == 16_384
        && SM53_CBUF_BIAS_WORDS == 8_192
        && FADD_REGISTER_VALUE & FADD_REGISTER_MASK == FADD_REGISTER_VALUE
        && FADD_CBUF_VALUE & FADD_CBUF_MASK == FADD_CBUF_VALUE
        && FADD_IMM20_VALUE & FADD_IMM20_MASK == FADD_IMM20_VALUE
        && FADD32I_VALUE & FADD32I_MASK == FADD32I_VALUE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(raw: u64, slot_index: usize) -> MaxwellShaderInstructionWord {
        MaxwellShaderInstructionWord {
            instruction_index: slot_index.saturating_sub(1),
            slot_index,
            program_byte_offset: slot_index * 8,
            raw,
        }
    }

    fn decode(raw: u64) -> MaxwellSm53FAdd {
        decode_sm53_fadd(word(raw, 1)).unwrap()
    }

    #[derive(Clone)]
    struct FakeState {
        registers: [u32; 256],
        predicates: [bool; 7],
        constant_buffers: Vec<Vec<u32>>,
    }

    impl Default for FakeState {
        fn default() -> Self {
            Self {
                registers: [0; 256],
                predicates: [true; 7],
                constant_buffers: vec![vec![0; SM53_CBUF_WORDS]; 32],
            }
        }
    }

    impl MaxwellSm53FAddState for FakeState {
        fn read_gpr(&self, register: u8) -> u32 {
            if register == 255 { 0 } else { self.registers[register as usize] }
        }

        fn write_gpr(&mut self, register: u8, bits: u32) {
            if register != 255 {
                self.registers[register as usize] = bits;
            }
        }

        fn read_predicate(&self, predicate: u8) -> bool {
            self.predicates[predicate as usize]
        }

        fn read_constant_buffer(&self, index: u8, byte_offset: i32) -> Option<u32> {
            if index > 31 || byte_offset % 4 != 0 {
                return None;
            }
            let word = byte_offset / 4 + SM53_CBUF_BIAS_WORDS;
            self.constant_buffers
                .get(index as usize)?
                .get(usize::try_from(word).ok()?)
                .copied()
        }
    }

    #[test]
    fn decodes_the_published_sm53_register_example() {
        // The SM53 reference's search example is also a register-form FADD word.
        let decoded = decode(0x5c58_0000_0027_0004);
        assert_eq!(decoded.form, MaxwellSm53FAddForm::Register);
        assert_eq!(decoded.destination, 4);
        assert_eq!(decoded.source1, 0);
        assert_eq!(
            decoded.source2,
            MaxwellSm53FAddSource2::Register { register: 2 }
        );
        assert_eq!(decoded.predicate, 7);
        assert!(!decoded.predicate_inverted);
    }

    #[test]
    fn decodes_signed_constant_buffer_offset_and_index() {
        let raw = FADD_CBUF_VALUE
            | (3u64 << 34)
            | (0x3fffu64 << 20)
            | (7u64 << 16)
            | (5u64 << 8)
            | 4;
        let decoded = decode(raw);
        assert_eq!(decoded.form, MaxwellSm53FAddForm::ConstantBuffer);
        assert_eq!(decoded.source1, 5);
        assert_eq!(
            decoded.source2,
            MaxwellSm53FAddSource2::ConstantBuffer {
                index: 3,
                byte_offset: -4,
            }
        );
    }

    #[test]
    fn reconstructs_split_twenty_bit_immediate_as_float_payload() {
        let encoded = 0x3f800u32;
        let raw = FADD_IMM20_VALUE
            | (((encoded & 0x7ffff) as u64) << 20)
            | ((((encoded >> 19) & 1) as u64) << 56)
            | (7u64 << 16)
            | (3u64 << 8)
            | 2;
        let decoded = decode(raw);
        assert_eq!(decoded.form, MaxwellSm53FAddForm::Immediate20);
        assert_eq!(
            decoded.source2,
            MaxwellSm53FAddSource2::Immediate20 {
                encoded_bits: encoded,
            }
        );
        assert_eq!(encoded << 12, 0x3f80_0000);
    }

    #[test]
    fn extracts_distinct_fadd32i_modifier_and_ftz_fields() {
        let immediate = 0x4000_0000u32;
        let raw = FADD32I_VALUE
            | ((immediate as u64) << 20)
            | (1u64 << 53)
            | (1u64 << 54)
            | (1u64 << 55)
            | (1u64 << 56)
            | (1u64 << 57)
            | (0x15u64 << 8)
            | 0x14;
        let decoded = decode(raw);
        assert_eq!(decoded.form, MaxwellSm53FAddForm::Immediate32);
        assert_eq!(
            decoded.source2,
            MaxwellSm53FAddSource2::Immediate32 { bits: immediate }
        );
        assert_eq!(
            decoded.source1_modifiers,
            MaxwellSm53FloatModifiers {
                absolute: true,
                negate: true,
            }
        );
        assert_eq!(
            decoded.source2_modifiers,
            MaxwellSm53FloatModifiers {
                absolute: true,
                negate: true,
            }
        );
        assert!(decoded.flush_to_zero);
        assert_eq!(decoded.saturate, None);
    }

    #[test]
    fn rejects_non_fadd_instruction_words_with_original_coordinates() {
        let source = word(0xffff_ffff_ffff_ffff, 9);
        assert_eq!(
            decode_sm53_fadd(source),
            Err(MaxwellSm53FAddDecodeError::UnknownOpcode {
                instruction: source,
            })
        );
    }

    #[test]
    fn executes_register_add_and_preserves_gpr_zero_semantics() {
        let mut state = FakeState::default();
        state.registers[1] = 1.25f32.to_bits();
        state.registers[2] = 2.75f32.to_bits();
        let decoded = decode(FADD_REGISTER_VALUE | (2u64 << 20) | (1u64 << 8) | 3);
        assert_eq!(
            execute_sm53_fadd(&decoded, MaxwellSm53FAddOptions::default(), &mut state),
            Ok(true)
        );
        assert_eq!(f32::from_bits(state.registers[3]), 4.0);

        let rz = decode(FADD_REGISTER_VALUE | (255u64 << 20) | (255u64 << 8) | 255);
        state.registers[10] = 99.0f32.to_bits();
        assert_eq!(
            execute_sm53_fadd(&rz, MaxwellSm53FAddOptions::default(), &mut state),
            Ok(false)
        );
        assert_eq!(state.registers[10], 99.0f32.to_bits());
    }

    #[test]
    fn predicate_inversion_controls_the_register_commit() {
        let mut state = FakeState::default();
        state.registers[1] = 3.0f32.to_bits();
        state.registers[2] = 4.0f32.to_bits();
        state.registers[3] = 99.0f32.to_bits();
        state.predicates[0] = true;
        let raw = FADD_REGISTER_VALUE | (2u64 << 20) | (1u64 << 8) | (1u64 << 19);
        let decoded = decode(raw);
        assert_eq!(
            execute_sm53_fadd(&decoded, MaxwellSm53FAddOptions::default(), &mut state),
            Ok(false)
        );
        assert_eq!(state.registers[3], 99.0f32.to_bits());
    }

    #[test]
    fn soft_ftz_and_saturation_are_applied_only_when_requested() {
        let mut state = FakeState::default();
        state.registers[1] = 1;
        state.registers[2] = 0;
        let ftz = decode(FADD_REGISTER_VALUE | (2u64 << 20) | (1u64 << 8) | (1u64 << 44) | 3);
        execute_sm53_fadd(
            &ftz,
            MaxwellSm53FAddOptions { soft_ftz_emulation: true },
            &mut state,
        )
        .unwrap();
        assert_eq!(state.registers[3], 0);

        state.registers[1] = 2.0f32.to_bits();
        state.registers[2] = 2.0f32.to_bits();
        let sat = decode(FADD_REGISTER_VALUE | (2u64 << 20) | (1u64 << 8) | (1u64 << 50) | 3);
        execute_sm53_fadd(&sat, MaxwellSm53FAddOptions::default(), &mut state).unwrap();
        assert_eq!(state.registers[3], 1.0f32.to_bits());
    }

    #[test]
    fn reads_signed_constant_buffer_offsets_and_float_immediate_forms() {
        let mut state = FakeState::default();
        state.constant_buffers[3][SM53_CBUF_BIAS_WORDS as usize - 1] = 4.5f32.to_bits();
        let cbuf = decode(
            FADD_CBUF_VALUE
                | (3u64 << 34)
                | (0x3fffu64 << 20)
                | (7u64 << 16)
                | (1u64 << 8)
                | 3,
        );
        state.registers[1] = 1.5f32.to_bits();
        execute_sm53_fadd(&cbuf, MaxwellSm53FAddOptions::default(), &mut state).unwrap();
        assert_eq!(state.registers[3], 6.0f32.to_bits());

        let imm20 = decode(
            FADD_IMM20_VALUE
                | ((0x3f800u64 & 0x7ffff) << 20)
                | (7u64 << 16)
                | (1u64 << 8)
                | 4,
        );
        state.registers[1] = 1.0f32.to_bits();
        execute_sm53_fadd(&imm20, MaxwellSm53FAddOptions::default(), &mut state).unwrap();
        assert_eq!(state.registers[4], 2.0f32.to_bits());

        let imm32 = decode(FADD32I_VALUE | (0x4000_0000u64 << 20) | (1u64 << 16) | (1u64 << 8) | 5);
        execute_sm53_fadd(&imm32, MaxwellSm53FAddOptions::default(), &mut state).unwrap();
        assert_eq!(state.registers[5], 3.0f32.to_bits());
    }

    #[test]
    fn lowers_rz_source_registers_as_constant_zero() {
        let decoded = decode(
            FADD_REGISTER_VALUE
                | (255u64 << 20)
                | (255u64 << 8)
                | (7u64 << 16)
                | 3,
        );
        let mut block = BasicBlock {
            id: BlockId(0),
            parameters: Vec::new(),
            instructions: Vec::new(),
            terminator: Terminator::Return,
        };
        let mut next_value = 0;
        let source1 = lower_source1(&decoded, &mut block, &mut next_value);
        let source2 = lower_source2(&decoded, &mut block, &mut next_value);
        assert_ne!(source1, source2);
        assert_eq!(block.instructions.len(), 2);
        for instruction in &block.instructions {
            assert!(matches!(
                instruction.operation,
                Operation::Constant { bits: [0, 0, 0, 0] }
            ));
        }
    }

    #[test]
    fn lowers_scheduler_filtered_program_into_validated_shader_ir() {
        let words = [
            0xaaaa_0000_0000_0000,
            FADD_REGISTER_VALUE | (2u64 << 20) | (1u64 << 8) | (1u64 << 44) | 3,
            FADD_CBUF_VALUE | (1u64 << 34) | (0u64 << 20) | (7u64 << 16) | (2u64 << 8) | 4,
            FADD_IMM20_VALUE | ((0x3f800u64 & 0x7ffff) << 20) | (7u64 << 16) | (1u64 << 8) | 5,
            0xdddd_0000_0000_0000,
            FADD32I_VALUE | (0x4000_0000u64 << 20) | (7u64 << 16) | (3u64 << 8) | 6,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let module = lower_sm53_fadd_compute_program(
            &bytes,
            MaxwellSm53FAddOptions { soft_ftz_emulation: true },
        )
        .unwrap();

        assert_eq!(module.stage, ShaderStage::Compute);
        assert_eq!(module.blocks.len(), 1);
        assert_eq!(module.validate(), Ok(()));
        assert!(module.blocks[0].instructions.iter().any(|item| {
            matches!(
                item.operation,
                Operation::Binary { op: BinaryOp::FAdd, .. }
            )
        }));
        assert!(module.blocks[0].instructions.iter().any(|item| {
            matches!(
                item.operation,
                Operation::Unary { op: UnaryOp::FloatFlushToZero, .. }
            )
        }));
        assert_eq!(
            module.blocks[0]
                .instructions
                .iter()
                .filter(|item| matches!(item.operation, Operation::Binary { op: BinaryOp::FAdd, .. }))
                .count(),
            4
        );
    }

    #[test]
    fn refuses_a_compute_program_with_an_unimplemented_opcode() {
        let words = [0x0000_0000_0000_0000u64, 0xffff_ffff_ffff_ffff];
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        assert!(matches!(
            lower_sm53_fadd_compute_program(&bytes, MaxwellSm53FAddOptions::default()),
            Err(MaxwellSm53FAddLoweringError::Decode { .. })
        ));
    }

    #[test]
    fn abi_contract_is_stable() {
        assert!(abi_self_check());
    }

    #[test]
    fn decodes_rounding_and_condition_code_fields_without_silently_consuming_them() {
        let normal = decode(
            FADD_REGISTER_VALUE
                | (3u64 << 39)
                | (1u64 << 47)
                | (7u64 << 16)
                | (2u64 << 20)
                | (1u64 << 8)
                | 3,
        );
        assert_eq!(normal.rounding_mode, Some(3));
        assert!(normal.update_condition_codes);

        let immediate = decode(
            FADD32I_VALUE
                | (1u64 << 52)
                | (7u64 << 16)
                | (0x4000_0000u64 << 20)
                | (1u64 << 8)
                | 3,
        );
        assert_eq!(immediate.rounding_mode, None);
        assert!(immediate.update_condition_codes);
    }

    #[test]
    fn rejects_unimplemented_rounding_and_condition_code_modes_before_ir_lowering() {
        let rounding = FADD_REGISTER_VALUE
            | (1u64 << 39)
            | (7u64 << 16)
            | (2u64 << 20)
            | (1u64 << 8)
            | 3;
        let condition_codes = FADD_REGISTER_VALUE
            | (1u64 << 47)
            | (7u64 << 16)
            | (2u64 << 20)
            | (1u64 << 8)
            | 3;
        let fadd32i_cc = FADD32I_VALUE
            | (1u64 << 52)
            | (7u64 << 16)
            | (0x4000_0000u64 << 20)
            | (1u64 << 8)
            | 3;

        for raw in [rounding, condition_codes, fadd32i_cc] {
            let bytes = [0u64, raw]
                .into_iter()
                .flat_map(u64::to_le_bytes)
                .collect::<Vec<_>>();
            assert!(matches!(
                lower_sm53_fadd_compute_program(&bytes, MaxwellSm53FAddOptions::default()),
                Err(MaxwellSm53FAddLoweringError::UnsupportedControl { .. })
            ));
        }
    }

    #[test]
    fn reference_executor_fails_closed_for_unimplemented_fadd_controls() {
        let mut state = FakeState::default();
        let raw = FADD_REGISTER_VALUE
            | (2u64 << 20)
            | (1u64 << 8)
            | (1u64 << 39)
            | 3;
        assert_eq!(
            execute_sm53_fadd(&decode(raw), MaxwellSm53FAddOptions::default(), &mut state),
            Err(())
        );
    }


    #[test]
    fn saturation_flushes_nan_and_clamps_infinities() {
        let mut state = FakeState::default();
        let sat = decode(
            FADD_REGISTER_VALUE
                | (2u64 << 20)
                | (1u64 << 8)
                | (1u64 << 50)
                | 3,
        );

        state.registers[1] = f32::NAN.to_bits();
        state.registers[2] = 0.0f32.to_bits();
        execute_sm53_fadd(&sat, MaxwellSm53FAddOptions::default(), &mut state).unwrap();
        assert_eq!(state.registers[3], 0.0f32.to_bits());

        state.registers[1] = f32::INFINITY.to_bits();
        execute_sm53_fadd(&sat, MaxwellSm53FAddOptions::default(), &mut state).unwrap();
        assert_eq!(state.registers[3], 1.0f32.to_bits());

        state.registers[1] = f32::NEG_INFINITY.to_bits();
        execute_sm53_fadd(&sat, MaxwellSm53FAddOptions::default(), &mut state).unwrap();
        assert_eq!(state.registers[3], 0.0f32.to_bits());
    }

}
