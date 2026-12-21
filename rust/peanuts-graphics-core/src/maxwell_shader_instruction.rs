//! Zero-copy extraction of executable Maxwell instruction words.
//!
//! Scheduler words remain available through the program view's full word
//! iterator. This iterator skips those words while retaining each instruction's
//! original stream slot and program byte offset. It does not interpret opcode,
//! operand, predicate, branch, or scheduler payload bits.

use crate::maxwell_shader_program::{
    MaxwellShaderProgramView, ShaderProgramWord, ShaderProgramWordKind,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellShaderInstructionWord {
    /// Dense zero-based index among instruction words (scheduler words excluded).
    pub instruction_index: usize,
    /// Original zero-based slot in the complete stream (scheduler words included).
    pub slot_index: usize,
    /// Byte offset from the beginning of the complete stage program image.
    pub program_byte_offset: usize,
    /// Unmodified little-endian 64-bit guest instruction word.
    pub raw: u64,
}

impl From<(usize, ShaderProgramWord)> for MaxwellShaderInstructionWord {
    fn from((instruction_index, word): (usize, ShaderProgramWord)) -> Self {
        Self {
            instruction_index,
            slot_index: word.slot_index,
            program_byte_offset: word.program_byte_offset,
            raw: word.raw,
        }
    }
}

pub struct MaxwellShaderInstructionIter<'view, 'data> {
    words: crate::maxwell_shader_program::ShaderProgramWordIter<'view, 'data>,
    next_instruction_index: usize,
    remaining_instructions: usize,
}

impl<'view, 'data> MaxwellShaderInstructionIter<'view, 'data> {
    fn new(view: &'view MaxwellShaderProgramView<'data>) -> Self {
        Self {
            words: view.words(),
            next_instruction_index: 0,
            remaining_instructions: view.instruction_word_count(),
        }
    }
}

impl Iterator for MaxwellShaderInstructionIter<'_, '_> {
    type Item = MaxwellShaderInstructionWord;

    fn next(&mut self) -> Option<Self::Item> {
        for word in self.words.by_ref() {
            if word.kind == ShaderProgramWordKind::Instruction {
                let index = self.next_instruction_index;
                self.next_instruction_index += 1;
                self.remaining_instructions -= 1;
                return Some((index, word).into());
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining_instructions, Some(self.remaining_instructions))
    }
}

impl ExactSizeIterator for MaxwellShaderInstructionIter<'_, '_> {}
impl core::iter::FusedIterator for MaxwellShaderInstructionIter<'_, '_> {}

/// Returns a zero-copy iterator over instruction words, excluding scheduler
/// words while preserving original stream coordinates.
impl MaxwellShaderProgramView<'_> {
    pub fn instructions(&self) -> MaxwellShaderInstructionIter<'_, '_> {
        MaxwellShaderInstructionIter::new(self)
    }
}

pub const fn abi_self_check() -> bool {
    core::mem::size_of::<MaxwellShaderInstructionWord>() == 32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_shader_ir::ShaderStage;
    use crate::maxwell_shader_program::{MaxwellShaderProgramView, GRAPHICS_SHADER_HEADER_BYTES};

    fn graphics_image(words: &[u64]) -> Vec<u8> {
        let mut image = vec![0xA5; GRAPHICS_SHADER_HEADER_BYTES];
        for word in words {
            image.extend_from_slice(&word.to_le_bytes());
        }
        image
    }

    #[test]
    fn filters_scheduler_words_without_losing_guest_coordinates() {
        let raw_words = [0xAA00, 0x1101, 0x1102, 0x1103, 0xBB00, 0x2201, 0x2202, 0x2203];
        let image = graphics_image(&raw_words);
        let view = MaxwellShaderProgramView::new(ShaderStage::Vertex, &image).unwrap();
        let instructions: Vec<_> = view.instructions().collect();

        assert_eq!(instructions.len(), 6);
        assert_eq!(instructions[0].instruction_index, 0);
        assert_eq!(instructions[0].slot_index, 1);
        assert_eq!(instructions[0].program_byte_offset, GRAPHICS_SHADER_HEADER_BYTES + 8);
        assert_eq!(instructions[0].raw, 0x1101);
        assert_eq!(instructions[2].slot_index, 3);
        assert_eq!(instructions[3].instruction_index, 3);
        assert_eq!(instructions[3].slot_index, 5);
        assert_eq!(instructions[3].program_byte_offset, GRAPHICS_SHADER_HEADER_BYTES + 40);
        assert_eq!(instructions[5].slot_index, 7);
    }

    #[test]
    fn compute_instruction_offsets_start_at_zero_without_header() {
        let raw_words: [u64; 6] = [0xCC00, 0xA1, 0xA2, 0xA3, 0xDD00, 0xA4];
        let image: Vec<u8> = raw_words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let view = MaxwellShaderProgramView::new(ShaderStage::Compute, &image).unwrap();
        let instructions: Vec<_> = view.instructions().collect();

        assert_eq!(instructions.iter().map(|item| item.slot_index).collect::<Vec<_>>(), [1, 2, 3, 5]);
        assert_eq!(instructions[0].program_byte_offset, 8);
        assert_eq!(instructions[3].program_byte_offset, 40);
    }

    #[test]
    fn scheduler_only_stream_has_an_empty_instruction_iterator() {
        let image = graphics_image(&[0x1234]);
        let view = MaxwellShaderProgramView::new(ShaderStage::Vertex, &image).unwrap();
        let mut instructions = view.instructions();
        assert_eq!(instructions.len(), 0);
        assert!(instructions.next().is_none());
        assert!(instructions.next().is_none());
    }

    #[test]
    fn iterator_reports_exact_remaining_instruction_count() {
        let image = graphics_image(&[0, 1, 2, 3, 4, 5, 6, 7, 8]);
        let view = MaxwellShaderProgramView::new(ShaderStage::Fragment, &image).unwrap();
        let mut instructions = view.instructions();

        assert_eq!(instructions.len(), 6);
        assert_eq!(instructions.next().unwrap().instruction_index, 0);
        assert_eq!(instructions.len(), 5);
        for _ in 0..5 {
            assert!(instructions.next().is_some());
        }
        assert_eq!(instructions.len(), 0);
        assert!(instructions.next().is_none());
    }

    #[test]
    fn abi_contract_is_stable() {
        assert!(abi_self_check());
    }
}
