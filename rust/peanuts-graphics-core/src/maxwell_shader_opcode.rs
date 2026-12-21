//! Conservative Maxwell FADD-family opcode recognition.
//!
//! This module classifies only four explicitly tabled Maxwell encodings. It
//! does not decode operands, predicates, modifiers, register effects, floating
//! point modes, or instruction semantics. Callers must retain the raw word and
//! must not lower this classification directly into executable shader IR.
//!
//! The mask/value pairs are transcribed from the Maxwell SM50 instruction
//! table in envytools/envydis/gm107.c (FADD entries in tabroot). Applicability
//! to the Switch GM20B shader profile still requires Switch-specific golden
//! vectors; this module therefore exposes recognition as a narrow diagnostic
//! stage and makes no game-shader compatibility claim.

use crate::maxwell_shader_instruction::MaxwellShaderInstructionWord;

/// ISA table provenance required by every opcode decode request.
///
/// The SM50 profile is a reference table only. The Switch GM20B profile is
/// intentionally recognized as unsupported until Switch-specific golden
/// vectors establish the encodings and instruction semantics.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellShaderIsaProfile {
    MaxwellSm50Reference = 0,
    SwitchGm20b = 1,
}

/// Encoding family used by FADD source operand 2. This is classification only;
/// the field payload is extracted by maxwell_shader_operand.rs.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellFAddEncoding {
    RegisterSource2 = 0,
    ConstantBufferSource2 = 1,
    FloatImmediate20 = 2,
    FloatImmediate32 = 3,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellShaderOpcode {
    FAdd = 0,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedMaxwellShaderOpcode {
    /// Original source coordinates and unmodified guest word.
    pub instruction: MaxwellShaderInstructionWord,
    /// ISA profile whose reference table produced this classification.
    pub profile: MaxwellShaderIsaProfile,
    /// Recognized opcode family.
    pub opcode: MaxwellShaderOpcode,
    /// Recognized source-2 encoding family; operand values remain undecoded.
    pub encoding: MaxwellFAddEncoding,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaxwellShaderOpcodeDecodeError {
    UnsupportedProfile {
        profile: MaxwellShaderIsaProfile,
        instruction_index: usize,
        slot_index: usize,
        program_byte_offset: usize,
        raw: u64,
    },
    UnknownOpcode {
        instruction_index: usize,
        slot_index: usize,
        program_byte_offset: usize,
        raw: u64,
    },
    AmbiguousOpcode {
        instruction_index: usize,
        slot_index: usize,
        program_byte_offset: usize,
        raw: u64,
    },
}

#[derive(Clone, Copy)]
struct OpcodePattern {
    value: u64,
    mask: u64,
    encoding: MaxwellFAddEncoding,
}

// Maxwell SM50 FADD entries from envytools/envydis/gm107.c::tabroot:
//   0x5c58... REG_20 (register source 2)
//   0x4c58... C34_RZ_O14_20 (constant-buffer source 2)
//   0x3858... F20_20 (encoded 20-bit immediate source 2)
//   0x0800... F32_20 (32-bit immediate source 2)
// The masks intentionally include only the opcode discriminator documented
// by that table. All other bits are preserved, not interpreted here.
const FADD_PATTERNS: [OpcodePattern; 4] = [
    OpcodePattern {
        value: 0x5c58_0000_0000_0000,
        mask: 0xfff8_0000_0000_0000,
        encoding: MaxwellFAddEncoding::RegisterSource2,
    },
    OpcodePattern {
        value: 0x4c58_0000_0000_0000,
        mask: 0xfff8_0000_0000_0000,
        encoding: MaxwellFAddEncoding::ConstantBufferSource2,
    },
    OpcodePattern {
        value: 0x3858_0000_0000_0000,
        mask: 0xfef8_0000_0000_0000,
        encoding: MaxwellFAddEncoding::FloatImmediate20,
    },
    OpcodePattern {
        value: 0x0800_0000_0000_0000,
        mask: 0xfc00_0000_0000_0000,
        encoding: MaxwellFAddEncoding::FloatImmediate32,
    },
];

fn patterns_are_unambiguous() -> bool {
    for (index, left) in FADD_PATTERNS.iter().enumerate() {
        if left.value & !left.mask != 0 {
            return false;
        }
        for right in FADD_PATTERNS.iter().skip(index + 1) {
            // Two masked patterns overlap iff they agree on every bit both
            // patterns constrain.
            if (left.value ^ right.value) & (left.mask & right.mask) == 0 {
                return false;
            }
        }
    }
    true
}

/// Recognize one FADD-family word without interpreting any operands or flags.
///
/// Unknown and ambiguous words fail closed and retain their original guest
/// instruction index, stream slot, byte offset, and raw 64-bit value.
pub fn decode_instruction(
    profile: MaxwellShaderIsaProfile,
    instruction: MaxwellShaderInstructionWord,
) -> Result<DecodedMaxwellShaderOpcode, MaxwellShaderOpcodeDecodeError> {
    if profile != MaxwellShaderIsaProfile::MaxwellSm50Reference {
        return Err(MaxwellShaderOpcodeDecodeError::UnsupportedProfile {
            profile,
            instruction_index: instruction.instruction_index,
            slot_index: instruction.slot_index,
            program_byte_offset: instruction.program_byte_offset,
            raw: instruction.raw,
        });
    }

    let mut matched = None;
    for pattern in &FADD_PATTERNS {
        if instruction.raw & pattern.mask == pattern.value {
            if matched.is_some() {
                return Err(MaxwellShaderOpcodeDecodeError::AmbiguousOpcode {
                    instruction_index: instruction.instruction_index,
                    slot_index: instruction.slot_index,
                    program_byte_offset: instruction.program_byte_offset,
                    raw: instruction.raw,
                });
            }
            matched = Some(pattern.encoding);
        }
    }

    let encoding = matched.ok_or(MaxwellShaderOpcodeDecodeError::UnknownOpcode {
        instruction_index: instruction.instruction_index,
        slot_index: instruction.slot_index,
        program_byte_offset: instruction.program_byte_offset,
        raw: instruction.raw,
    })?;

    Ok(DecodedMaxwellShaderOpcode {
        instruction,
        profile,
        opcode: MaxwellShaderOpcode::FAdd,
        encoding,
    })
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<MaxwellShaderIsaProfile>() == 1
        && core::mem::size_of::<MaxwellShaderOpcode>() == 1
        && core::mem::size_of::<MaxwellFAddEncoding>() == 1
        && patterns_are_unambiguous()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_shader_ir::ShaderStage;
    use crate::maxwell_shader_program::{
        MaxwellShaderProgramView, GRAPHICS_SHADER_HEADER_BYTES,
    };

    fn word(raw: u64) -> MaxwellShaderInstructionWord {
        MaxwellShaderInstructionWord {
            instruction_index: 7,
            slot_index: 9,
            program_byte_offset: GRAPHICS_SHADER_HEADER_BYTES + 72,
            raw,
        }
    }

    #[test]
    fn recognizes_each_verified_fadd_encoding_form() {
        let cases = [
            (0x5c58_0000_0000_0000, MaxwellFAddEncoding::RegisterSource2),
            (0x4c58_0000_0000_0000, MaxwellFAddEncoding::ConstantBufferSource2),
            (0x3858_0000_0000_0000, MaxwellFAddEncoding::FloatImmediate20),
            (0x0800_0000_0000_0000, MaxwellFAddEncoding::FloatImmediate32),
        ];

        for (raw, expected) in cases {
            let decoded = decode_instruction(
                MaxwellShaderIsaProfile::MaxwellSm50Reference,
                word(raw),
            )
            .unwrap();
            assert_eq!(decoded.profile, MaxwellShaderIsaProfile::MaxwellSm50Reference);
            assert_eq!(decoded.opcode, MaxwellShaderOpcode::FAdd);
            assert_eq!(decoded.encoding, expected);
            assert_eq!(decoded.instruction.raw, raw);
        }
    }

    #[test]
    fn ignores_unmasked_operand_and_modifier_bits() {
        for pattern in &FADD_PATTERNS {
            let raw = pattern.value | !pattern.mask;
            let decoded = decode_instruction(
                MaxwellShaderIsaProfile::MaxwellSm50Reference,
                word(raw),
            )
            .unwrap();
            assert_eq!(decoded.encoding, pattern.encoding);
            assert_eq!(decoded.instruction.raw, raw);
        }
    }

    #[test]
    fn rejects_unknown_opcode_and_preserves_guest_coordinates() {
        let source = word(0x7fff_ffff_ffff_ffff);
        assert_eq!(
            decode_instruction(MaxwellShaderIsaProfile::MaxwellSm50Reference, source),
            Err(MaxwellShaderOpcodeDecodeError::UnknownOpcode {
                instruction_index: source.instruction_index,
                slot_index: source.slot_index,
                program_byte_offset: source.program_byte_offset,
                raw: source.raw,
            })
        );
    }

    #[test]
    fn switch_gm20b_profile_rejects_unverified_sm50_patterns() {
        let source = word(0x5c58_0000_0000_0000);
        assert_eq!(
            decode_instruction(MaxwellShaderIsaProfile::SwitchGm20b, source),
            Err(MaxwellShaderOpcodeDecodeError::UnsupportedProfile {
                profile: MaxwellShaderIsaProfile::SwitchGm20b,
                instruction_index: source.instruction_index,
                slot_index: source.slot_index,
                program_byte_offset: source.program_byte_offset,
                raw: source.raw,
            })
        );
    }

    #[test]
    fn pattern_table_has_no_ambiguous_pairs() {
        assert!(patterns_are_unambiguous());
    }

    #[test]
    fn masked_near_miss_is_not_misclassified() {
        for pattern in &FADD_PATTERNS {
            let differing_bit = (pattern.mask & !pattern.value).trailing_zeros();
            assert!(differing_bit < 64);
            let raw = pattern.value | (1u64 << differing_bit);
            assert!(decode_instruction(MaxwellShaderIsaProfile::MaxwellSm50Reference, word(raw)).is_err());
        }
    }

    #[test]
    fn program_iterator_filters_scheduler_words_before_opcode_recognition() {
        let raw_words: [u64; 6] = [
            0xaaaa_0000_0000_0000,
            0x5c58_0000_0000_0000,
            0x4c58_0000_0000_0000,
            0x3858_0000_0000_0000,
            0xbbbb_0000_0000_0000,
            0x0800_0000_0000_0000,
        ];
        let mut image = vec![0xA5; GRAPHICS_SHADER_HEADER_BYTES];
        for raw in raw_words {
            image.extend_from_slice(&raw.to_le_bytes());
        }
        let view = MaxwellShaderProgramView::new(ShaderStage::Vertex, &image).unwrap();
        let decoded: Vec<_> = view
            .instructions()
            .map(|instruction| decode_instruction(MaxwellShaderIsaProfile::MaxwellSm50Reference, instruction))
            .collect::<Result<_, _>>()
            .unwrap();

        assert_eq!(decoded.len(), 4);
        assert_eq!(
            decoded.iter().map(|item| item.encoding).collect::<Vec<_>>(),
            [
                MaxwellFAddEncoding::RegisterSource2,
                MaxwellFAddEncoding::ConstantBufferSource2,
                MaxwellFAddEncoding::FloatImmediate20,
                MaxwellFAddEncoding::FloatImmediate32,
            ]
        );
        assert_eq!(decoded[0].instruction.slot_index, 1);
        assert_eq!(decoded[3].instruction.slot_index, 5);
        assert_eq!(
            decoded[0].instruction.program_byte_offset,
            GRAPHICS_SHADER_HEADER_BYTES + 8
        );
    }

    #[test]
    fn abi_contract_is_stable() {
        assert!(abi_self_check());
    }
}
