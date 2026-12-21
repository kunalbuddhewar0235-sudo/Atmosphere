//! Typed operand extraction for the bounded Maxwell SM50 FADD reference subset.
//!
//! Field positions are transcribed from the operand descriptors adjacent to the
//! FADD entries in envytools' envydis/gm107.c. This decoder is deliberately
//! profile-gated: it does not establish that these encodings apply to Switch
//! GM20B. Immediate payloads remain raw bits; this module does not implement
//! floating-point instruction semantics or lower instructions into shader IR.

use crate::maxwell_shader_instruction::MaxwellShaderInstructionWord;
use crate::maxwell_shader_opcode::{
    DecodedMaxwellShaderOpcode, MaxwellFAddEncoding, MaxwellShaderIsaProfile,
    MaxwellShaderOpcode,
};

const DESTINATION_REGISTER_SHIFT: u32 = 0;
const SOURCE1_REGISTER_SHIFT: u32 = 8;
const SOURCE2_REGISTER_SHIFT: u32 = 20;
const REGISTER_MASK: u64 = 0xff;

const PREDICATE_REGISTER_SHIFT: u32 = 16;
const PREDICATE_REGISTER_MASK: u64 = 0x7;
const PREDICATE_INVERT_BIT: u32 = 19;

const CONSTANT_BUFFER_INDEX_SHIFT: u32 = 34;
const CONSTANT_BUFFER_INDEX_MASK: u64 = 0x1f;
const CONSTANT_BUFFER_OFFSET_SHIFT: u32 = 20;
const CONSTANT_BUFFER_OFFSET_MASK: u64 = 0x3fff;

const FLOAT_IMMEDIATE20_LOW_MASK: u64 = 0x7ffff;
const FLOAT_IMMEDIATE20_HIGH_BIT: u32 = 56;
const FLOAT_IMMEDIATE32_SHIFT: u32 = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct MaxwellShaderRegister(pub u8);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellFAddOperandModifiers {
    pub negate: bool,
    pub absolute: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum MaxwellFAddRoundingMode {
    /// The reference table prints no suffix for this field value.
    Default = 0,
    TowardNegative = 1,
    TowardPositive = 2,
    TowardZero = 3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellFAddControl {
    /// Raw predicate register selector from bits 16..18.
    /// Selector 7 is retained as encoded; special true/false handling belongs
    /// to a later semantic-validation phase.
    pub predicate_register: u8,
    /// Predicate polarity bit from bit 19.
    pub predicate_inverted: bool,
    /// Present on the register, constant-buffer and 20-bit-immediate forms.
    /// The 32-bit-immediate form has no corresponding descriptor in the
    /// reference table, so it is represented as None rather than guessed.
    pub rounding: Option<MaxwellFAddRoundingMode>,
    pub flush_to_zero: bool,
    /// None means the encoding form has no saturation field in the reference
    /// descriptor (the 32-bit-immediate form).
    pub saturate: Option<bool>,
    pub update_condition_codes: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellFAddSource1 {
    pub register: MaxwellShaderRegister,
    pub modifiers: MaxwellFAddOperandModifiers,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellFAddSource2Value {
    Register {
        register: MaxwellShaderRegister,
    },
    ConstantBuffer {
        index: u8,
        /// Signed byte offset. The encoded signed 14-bit field is scaled by 4.
        byte_offset: i32,
    },
    /// The split 20-bit payload is preserved in its encoded form. It is not
    /// converted to f32 or interpreted as a host floating-point value.
    FloatImmediate20 {
        encoded_bits: u32,
    },
    /// Exact IEEE-754 payload bits from the 32-bit immediate field.
    FloatImmediate32 {
        bits: u32,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellFAddSource2 {
    pub value: MaxwellFAddSource2Value,
    pub modifiers: MaxwellFAddOperandModifiers,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedMaxwellFAdd {
    /// Retains the complete source word and original guest coordinates.
    pub instruction: MaxwellShaderInstructionWord,
    pub profile: MaxwellShaderIsaProfile,
    pub destination: MaxwellShaderRegister,
    pub source1: MaxwellFAddSource1,
    pub source2: MaxwellFAddSource2,
    pub control: MaxwellFAddControl,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellFAddOperandDecodeError {
    UnsupportedProfile {
        profile: MaxwellShaderIsaProfile,
        instruction: MaxwellShaderInstructionWord,
    },
    UnsupportedOpcode {
        opcode: MaxwellShaderOpcode,
        instruction: MaxwellShaderInstructionWord,
    },
    EncodingMismatch {
        encoding: MaxwellFAddEncoding,
        instruction: MaxwellShaderInstructionWord,
    },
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

fn encoding_matches(raw: u64, encoding: MaxwellFAddEncoding) -> bool {
    match encoding {
        MaxwellFAddEncoding::RegisterSource2 => {
            raw & 0xfff8_0000_0000_0000 == 0x5c58_0000_0000_0000
        }
        MaxwellFAddEncoding::ConstantBufferSource2 => {
            raw & 0xfff8_0000_0000_0000 == 0x4c58_0000_0000_0000
        }
        MaxwellFAddEncoding::FloatImmediate20 => {
            raw & 0xfef8_0000_0000_0000 == 0x3858_0000_0000_0000
        }
        MaxwellFAddEncoding::FloatImmediate32 => {
            raw & 0xfc00_0000_0000_0000 == 0x0800_0000_0000_0000
        }
    }
}

fn rounding_mode(raw: u64) -> MaxwellFAddRoundingMode {
    match ((raw >> 39) & 0x3) as u8 {
        0 => MaxwellFAddRoundingMode::Default,
        1 => MaxwellFAddRoundingMode::TowardNegative,
        2 => MaxwellFAddRoundingMode::TowardPositive,
        _ => MaxwellFAddRoundingMode::TowardZero,
    }
}

/// Decode the operand and control fields for one already-recognized FADD.
///
/// Only the Maxwell SM50 reference profile is accepted. The function rechecks
/// the encoding discriminator so a manually constructed or mismatched
/// classification cannot cause unrelated bits to be interpreted as operands.
/// This is extraction, not semantic execution or SPIR-V lowering.
pub fn decode_fadd_operands(
    decoded: &DecodedMaxwellShaderOpcode,
) -> Result<DecodedMaxwellFAdd, MaxwellFAddOperandDecodeError> {
    let instruction = decoded.instruction;
    if decoded.profile != MaxwellShaderIsaProfile::MaxwellSm50Reference {
        return Err(MaxwellFAddOperandDecodeError::UnsupportedProfile {
            profile: decoded.profile,
            instruction,
        });
    }
    if decoded.opcode != MaxwellShaderOpcode::FAdd {
        return Err(MaxwellFAddOperandDecodeError::UnsupportedOpcode {
            opcode: decoded.opcode,
            instruction,
        });
    }

    let raw = instruction.raw;
    if !encoding_matches(raw, decoded.encoding) {
        return Err(MaxwellFAddOperandDecodeError::EncodingMismatch {
            encoding: decoded.encoding,
            instruction,
        });
    }

    let destination = MaxwellShaderRegister(
        ((raw >> DESTINATION_REGISTER_SHIFT) & REGISTER_MASK) as u8,
    );
    let source1_register = MaxwellShaderRegister(
        ((raw >> SOURCE1_REGISTER_SHIFT) & REGISTER_MASK) as u8,
    );
    let (source1_modifiers, source2_value, source2_modifiers, control) =
        match decoded.encoding {
            MaxwellFAddEncoding::RegisterSource2
            | MaxwellFAddEncoding::ConstantBufferSource2
            | MaxwellFAddEncoding::FloatImmediate20 => {
                let source1_modifiers = MaxwellFAddOperandModifiers {
                    negate: bit(raw, 48),
                    absolute: bit(raw, 46),
                };
                let source2_modifiers = MaxwellFAddOperandModifiers {
                    negate: bit(raw, 45),
                    absolute: bit(raw, 49),
                };
                let source2_value = match decoded.encoding {
                    MaxwellFAddEncoding::RegisterSource2 => {
                        MaxwellFAddSource2Value::Register {
                            register: MaxwellShaderRegister(
                                ((raw >> SOURCE2_REGISTER_SHIFT) & REGISTER_MASK) as u8,
                            ),
                        }
                    }
                    MaxwellFAddEncoding::ConstantBufferSource2 => {
                        let index = ((raw >> CONSTANT_BUFFER_INDEX_SHIFT)
                            & CONSTANT_BUFFER_INDEX_MASK) as u8;
                        let encoded_offset = ((raw >> CONSTANT_BUFFER_OFFSET_SHIFT)
                            & CONSTANT_BUFFER_OFFSET_MASK) as u16;
                        let byte_offset = sign_extend_14(encoded_offset) * 4;
                        MaxwellFAddSource2Value::ConstantBuffer {
                            index,
                            byte_offset,
                        }
                    }
                    MaxwellFAddEncoding::FloatImmediate20 => {
                        let low = (raw >> 20) & FLOAT_IMMEDIATE20_LOW_MASK;
                        let high = (raw >> FLOAT_IMMEDIATE20_HIGH_BIT) & 1;
                        MaxwellFAddSource2Value::FloatImmediate20 {
                            encoded_bits: (low | (high << 19)) as u32,
                        }
                    }
                    MaxwellFAddEncoding::FloatImmediate32 => {
                        // This arm is unreachable in the outer match.
                        return Err(MaxwellFAddOperandDecodeError::EncodingMismatch {
                            encoding: decoded.encoding,
                            instruction,
                        });
                    }
                };
                let control = MaxwellFAddControl {
                    predicate_register: ((raw >> PREDICATE_REGISTER_SHIFT)
                        & PREDICATE_REGISTER_MASK) as u8,
                    predicate_inverted: bit(raw, PREDICATE_INVERT_BIT),
                    rounding: Some(rounding_mode(raw)),
                    flush_to_zero: bit(raw, 44),
                    saturate: Some(bit(raw, 50)),
                    update_condition_codes: bit(raw, 47),
                };
                (
                    source1_modifiers,
                    source2_value,
                    source2_modifiers,
                    control,
                )
            }
            MaxwellFAddEncoding::FloatImmediate32 => {
                let source1_modifiers = MaxwellFAddOperandModifiers {
                    negate: bit(raw, 56),
                    absolute: bit(raw, 54),
                };
                let source2_modifiers = MaxwellFAddOperandModifiers {
                    negate: bit(raw, 53),
                    absolute: bit(raw, 57),
                };
                let source2_value = MaxwellFAddSource2Value::FloatImmediate32 {
                    bits: ((raw >> FLOAT_IMMEDIATE32_SHIFT) & 0xffff_ffff) as u32,
                };
                let control = MaxwellFAddControl {
                    predicate_register: ((raw >> PREDICATE_REGISTER_SHIFT)
                        & PREDICATE_REGISTER_MASK) as u8,
                    predicate_inverted: bit(raw, PREDICATE_INVERT_BIT),
                    rounding: None,
                    flush_to_zero: bit(raw, 55),
                    saturate: None,
                    update_condition_codes: bit(raw, 52),
                };
                (
                    source1_modifiers,
                    source2_value,
                    source2_modifiers,
                    control,
                )
            }
        };

    Ok(DecodedMaxwellFAdd {
        instruction,
        profile: decoded.profile,
        destination,
        source1: MaxwellFAddSource1 {
            register: source1_register,
            modifiers: source1_modifiers,
        },
        source2: MaxwellFAddSource2 {
            value: source2_value,
            modifiers: source2_modifiers,
        },
        control,
    })
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<MaxwellShaderRegister>() == 1
        && core::mem::size_of::<MaxwellFAddRoundingMode>() == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_shader_opcode::decode_instruction;

    fn word(raw: u64) -> MaxwellShaderInstructionWord {
        MaxwellShaderInstructionWord {
            instruction_index: 17,
            slot_index: 21,
            program_byte_offset: 0x158,
            raw,
        }
    }

    fn classify(raw: u64) -> DecodedMaxwellShaderOpcode {
        decode_instruction(
            MaxwellShaderIsaProfile::MaxwellSm50Reference,
            word(raw),
        )
        .unwrap()
    }

    #[test]
    fn decodes_register_operands_predicate_modifiers_and_controls() {
        let raw = 0x5c58_0000_0000_0000
            | (0x5u64 << 16)
            | (1u64 << 19)
            | 0xa5
            | (0x33u64 << 8)
            | (0x7cu64 << 20)
            | (3u64 << 39)
            | (1u64 << 44)
            | (1u64 << 46)
            | (1u64 << 47)
            | (1u64 << 48)
            | (1u64 << 49)
            | (1u64 << 50)
            | (1u64 << 45);
        let decoded = decode_fadd_operands(&classify(raw)).unwrap();

        assert_eq!(decoded.destination, MaxwellShaderRegister(0xa5));
        assert_eq!(decoded.source1.register, MaxwellShaderRegister(0x33));
        assert_eq!(
            decoded.source2.value,
            MaxwellFAddSource2Value::Register {
                register: MaxwellShaderRegister(0x7c)
            }
        );
        assert_eq!(
            decoded.source1.modifiers,
            MaxwellFAddOperandModifiers {
                negate: true,
                absolute: true,
            }
        );
        assert_eq!(
            decoded.source2.modifiers,
            MaxwellFAddOperandModifiers {
                negate: true,
                absolute: true,
            }
        );
        assert_eq!(decoded.control.predicate_register, 5);
        assert!(decoded.control.predicate_inverted);
        assert_eq!(
            decoded.control.rounding,
            Some(MaxwellFAddRoundingMode::TowardZero)
        );
        assert!(decoded.control.flush_to_zero);
        assert_eq!(decoded.control.saturate, Some(true));
        assert!(decoded.control.update_condition_codes);
        assert_eq!(decoded.instruction, word(raw));
    }

    #[test]
    fn decodes_constant_buffer_index_and_signed_scaled_offset() {
        let negative_three = ((-3i32) as u32 & 0x3fff) as u64;
        let raw = 0x4c58_0000_0000_0000
            | (0x15u64 << 34)
            | (negative_three << 20)
            | (0x12u64 << 8)
            | 0x07;
        let decoded = decode_fadd_operands(&classify(raw)).unwrap();

        assert_eq!(
            decoded.source2.value,
            MaxwellFAddSource2Value::ConstantBuffer {
                index: 0x15,
                byte_offset: -12,
            }
        );
    }

    #[test]
    fn reconstructs_split_twenty_bit_immediate_without_float_conversion() {
        let low = 0x54321u64 & FLOAT_IMMEDIATE20_LOW_MASK;
        let raw = 0x3858_0000_0000_0000
            | (low << 20)
            | (1u64 << FLOAT_IMMEDIATE20_HIGH_BIT)
            | (0x2au64 << 8);
        let decoded = decode_fadd_operands(&classify(raw)).unwrap();

        assert_eq!(
            decoded.source2.value,
            MaxwellFAddSource2Value::FloatImmediate20 {
                encoded_bits: 0xd4321,
            }
        );
    }

    #[test]
    fn extracts_exact_thirty_two_bit_immediate_and_its_distinct_flags() {
        let raw = 0x0800_0000_0000_0000
            | (0x7fc1_2345u64 << 20)
            | (1u64 << 52)
            | (1u64 << 53)
            | (1u64 << 54)
            | (1u64 << 55)
            | (1u64 << 56)
            | (1u64 << 57)
            | (0x2au64 << 8)
            | 0x19;
        let decoded = decode_fadd_operands(&classify(raw)).unwrap();

        assert_eq!(
            decoded.source2.value,
            MaxwellFAddSource2Value::FloatImmediate32 { bits: 0x7fc1_2345 }
        );
        assert_eq!(
            decoded.source1.modifiers,
            MaxwellFAddOperandModifiers {
                negate: true,
                absolute: true,
            }
        );
        assert_eq!(
            decoded.source2.modifiers,
            MaxwellFAddOperandModifiers {
                negate: true,
                absolute: true,
            }
        );
        assert!(decoded.control.flush_to_zero);
        assert!(decoded.control.update_condition_codes);
        assert_eq!(decoded.control.rounding, None);
        assert_eq!(decoded.control.saturate, None);
    }

    #[test]
    fn refuses_switch_profile_even_for_matching_sm50_word() {
        let source = word(0x5c58_0000_0000_0000);
        let decoded = DecodedMaxwellShaderOpcode {
            instruction: source,
            profile: MaxwellShaderIsaProfile::SwitchGm20b,
            opcode: MaxwellShaderOpcode::FAdd,
            encoding: MaxwellFAddEncoding::RegisterSource2,
        };
        assert_eq!(
            decode_fadd_operands(&decoded),
            Err(MaxwellFAddOperandDecodeError::UnsupportedProfile {
                profile: MaxwellShaderIsaProfile::SwitchGm20b,
                instruction: source,
            })
        );
    }

    #[test]
    fn rejects_mismatched_encoding_classification() {
        let source = classify(0x5c58_0000_0000_0000);
        let mismatched = DecodedMaxwellShaderOpcode {
            encoding: MaxwellFAddEncoding::FloatImmediate32,
            ..source
        };
        assert_eq!(
            decode_fadd_operands(&mismatched),
            Err(MaxwellFAddOperandDecodeError::EncodingMismatch {
                encoding: MaxwellFAddEncoding::FloatImmediate32,
                instruction: source.instruction,
            })
        );
    }

    #[test]
    fn abi_contract_is_stable() {
        assert!(abi_self_check());
    }
}
