//! Integrated Rust front-end boundary for Maxwell shader programs.
//!
//! This module connects the bounded program reader and instruction-word
//! iterator to the semantic shader IR. The decoder is injected deliberately:
//! opcode masks and guest semantics must be independently verified before a
//! production decoder is added. A decoder error stops the pipeline; no word is
//! silently replaced, skipped, or translated as a no-op.

use crate::maxwell_shader_instruction::MaxwellShaderInstructionWord;
use crate::maxwell_shader_ir::{ShaderModule, ShaderStage, ValidationError};
use crate::maxwell_shader_program::{
    MaxwellShaderProgramView, ShaderProgramReadError,
};

/// Implemented by a verified Maxwell semantic decoder and IR builder.
///
/// Implementations receive only executable instruction words; scheduler
/// words remain accessible through the underlying program view but are not
/// passed to this instruction callback. The implementation owns CFG and IR
/// construction, then returns the complete module from `finish`.
pub trait MaxwellShaderDecoder {
    type Error;

    fn decode_instruction(
        &mut self,
        stage: ShaderStage,
        instruction: MaxwellShaderInstructionWord,
    ) -> Result<(), Self::Error>;

    fn finish(self, stage: ShaderStage) -> Result<ShaderModule, Self::Error>;
}

#[derive(Debug, Eq, PartialEq)]
pub enum ShaderFrontendError<E> {
    ProgramRead(ShaderProgramReadError),
    InstructionDecode {
        instruction_index: usize,
        slot_index: usize,
        program_byte_offset: usize,
        source: E,
    },
    ModuleFinalize(E),
    StageMismatch {
        expected: ShaderStage,
        actual: ShaderStage,
    },
    InvalidIr(ValidationError),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderFrontendOutput {
    pub module: ShaderModule,
    pub instruction_count: usize,
}

/// Runs the connected program-read -> instruction-stream -> semantic-decoder
/// -> validated-IR path.
///
/// This is an integration boundary, not a built-in Maxwell opcode decoder.
/// Until a verified decoder is supplied, callers cannot obtain a translated
/// module from raw guest words. Backend code must accept only the validated
/// module returned here.
pub fn translate_shader_program<D: MaxwellShaderDecoder>(
    stage: ShaderStage,
    program_image: &[u8],
    mut decoder: D,
) -> Result<ShaderFrontendOutput, ShaderFrontendError<D::Error>> {
    let view = MaxwellShaderProgramView::new(stage, program_image)
        .map_err(ShaderFrontendError::ProgramRead)?;
    let instruction_count = view.instruction_word_count();

    for instruction in view.instructions() {
        decoder
            .decode_instruction(stage, instruction)
            .map_err(|source| ShaderFrontendError::InstructionDecode {
                instruction_index: instruction.instruction_index,
                slot_index: instruction.slot_index,
                program_byte_offset: instruction.program_byte_offset,
                source,
            })?;
    }

    let module = decoder
        .finish(stage)
        .map_err(ShaderFrontendError::ModuleFinalize)?;

    if module.stage != stage {
        return Err(ShaderFrontendError::StageMismatch {
            expected: stage,
            actual: module.stage,
        });
    }

    module
        .validate()
        .map_err(ShaderFrontendError::InvalidIr)?;

    Ok(ShaderFrontendOutput {
        module,
        instruction_count,
    })
}

pub const fn abi_self_check() -> bool {
    core::mem::size_of::<ShaderStage>() == 4
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_shader_ir::{BasicBlock, BlockId, Terminator};
    use crate::maxwell_shader_program::GRAPHICS_SHADER_HEADER_BYTES;

    #[derive(Default)]
    struct FixtureDecoder {
        seen: Vec<MaxwellShaderInstructionWord>,
        fail_at: Option<usize>,
        output_stage: Option<ShaderStage>,
    }

    impl MaxwellShaderDecoder for FixtureDecoder {
        type Error = usize;

        fn decode_instruction(
            &mut self,
            _stage: ShaderStage,
            instruction: MaxwellShaderInstructionWord,
        ) -> Result<(), Self::Error> {
            if self.fail_at == Some(instruction.instruction_index) {
                return Err(instruction.instruction_index);
            }
            self.seen.push(instruction);
            Ok(())
        }

        fn finish(self, stage: ShaderStage) -> Result<ShaderModule, Self::Error> {
            let output_stage = self.output_stage.unwrap_or(stage);
            Ok(ShaderModule {
                stage: output_stage,
                entry: BlockId(0),
                resources: Vec::new(),
                blocks: vec![BasicBlock {
                    id: BlockId(0),
                    parameters: Vec::new(),
                    instructions: Vec::new(),
                    terminator: Terminator::Return,
                }],
            })
        }
    }

    fn graphics_image(words: &[u64]) -> Vec<u8> {
        let mut image = vec![0xA5; GRAPHICS_SHADER_HEADER_BYTES];
        for word in words {
            image.extend_from_slice(&word.to_le_bytes());
        }
        image
    }

    #[test]
    fn connects_program_reader_instruction_filter_and_ir_validation() {
        let image = graphics_image(&[0xAA00, 0x1001, 0x1002, 0x1003, 0xBB00, 0x2001]);
        let decoder = FixtureDecoder::default();

        let output = translate_shader_program(ShaderStage::Vertex, &image, decoder).unwrap();

        assert_eq!(output.module.stage, ShaderStage::Vertex);
        assert_eq!(output.instruction_count, 4);
        assert_eq!(output.module.blocks.len(), 1);
        assert_eq!(output.module.validate(), Ok(()));
    }

    #[test]
    fn decoder_receives_original_instruction_coordinates() {
        let image = graphics_image(&[0xAA00, 0x1001, 0x1002, 0x1003]);
        let mut decoder = FixtureDecoder::default();

        for instruction in MaxwellShaderProgramView::new(ShaderStage::Fragment, &image)
            .unwrap()
            .instructions()
        {
            decoder.decode_instruction(ShaderStage::Fragment, instruction).unwrap();
        }

        assert_eq!(decoder.seen[0].instruction_index, 0);
        assert_eq!(decoder.seen[0].slot_index, 1);
        assert_eq!(decoder.seen[0].program_byte_offset, GRAPHICS_SHADER_HEADER_BYTES + 8);
    }

    #[test]
    fn unsupported_instruction_fails_closed_with_guest_location() {
        let image = graphics_image(&[0xAA00, 0x1001, 0x1002]);
        let decoder = FixtureDecoder {
            fail_at: Some(1),
            ..FixtureDecoder::default()
        };

        assert_eq!(
            translate_shader_program(ShaderStage::Vertex, &image, decoder),
            Err(ShaderFrontendError::InstructionDecode {
                instruction_index: 1,
                slot_index: 2,
                program_byte_offset: GRAPHICS_SHADER_HEADER_BYTES + 16,
                source: 1,
            })
        );
    }

    #[test]
    fn rejects_decoder_output_for_the_wrong_stage() {
        let image = graphics_image(&[0xAA00, 0x1001]);
        let decoder = FixtureDecoder {
            output_stage: Some(ShaderStage::Fragment),
            ..FixtureDecoder::default()
        };

        assert_eq!(
            translate_shader_program(ShaderStage::Vertex, &image, decoder),
            Err(ShaderFrontendError::StageMismatch {
                expected: ShaderStage::Vertex,
                actual: ShaderStage::Fragment,
            })
        );
    }

    #[test]
    fn rejects_invalid_semantic_ir_before_backend_handoff() {
        let image = graphics_image(&[0xAA00, 0x1001]);
        let decoder = InvalidIrDecoder;

        assert_eq!(
            translate_shader_program(ShaderStage::Vertex, &image, decoder),
            Err(ShaderFrontendError::InvalidIr(ValidationError::EmptyModule))
        );
    }

    struct InvalidIrDecoder;

    impl MaxwellShaderDecoder for InvalidIrDecoder {
        type Error = ();

        fn decode_instruction(
            &mut self,
            _stage: ShaderStage,
            _instruction: MaxwellShaderInstructionWord,
        ) -> Result<(), Self::Error> {
            Ok(())
        }

        fn finish(self, stage: ShaderStage) -> Result<ShaderModule, Self::Error> {
            Ok(ShaderModule {
                stage,
                entry: BlockId(0),
                resources: Vec::new(),
                blocks: Vec::new(),
            })
        }
    }
}
