//! Bounded, zero-copy view of a Maxwell shader program image.
//!
//! Graphics-stage programs begin with an 0x50-byte Shader Program Header
//! (SPH); compute kernels begin directly with code. Code is a stream of
//! little-endian 64-bit words, with a scheduler word at slots 0, 4, 8, ....
//!
//! The SPH is deliberately retained as opaque bytes here. Its optional fields
//! and stage-specific meanings are not interpreted until they have dedicated
//! evidence and tests. The caller must pass the exact program image extent
//! obtained from a separately validated NVN/container source; this reader does
//! not scan for EXIT, NOP, padding or guessed end markers.
//!
//! This module does not decode Maxwell opcodes or execute shader semantics.

use crate::maxwell_shader_ir::ShaderStage;

pub const GRAPHICS_SHADER_HEADER_BYTES: usize = 0x50;
pub const MAX_SHADER_PROGRAM_CODE_WORDS: usize = 1_000_000;
pub const MAX_SHADER_PROGRAM_CODE_BYTES: usize = MAX_SHADER_PROGRAM_CODE_WORDS * 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShaderProgramReadError {
    TruncatedGraphicsHeader,
    EmptyCode,
    CodeNotWordAligned,
    CodeTooLarge,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShaderProgramWordKind {
    Scheduler = 0,
    Instruction = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShaderProgramWord {
    /// Zero-based slot in the code stream, including scheduler words.
    pub slot_index: usize,
    /// Byte offset from the beginning of the complete program image.
    pub program_byte_offset: usize,
    /// Raw 64-bit word in guest byte order, represented as a host integer.
    pub raw: u64,
    pub kind: ShaderProgramWordKind,
}

#[derive(Clone, Copy, Debug)]
pub struct MaxwellShaderProgramView<'a> {
    stage: ShaderStage,
    program_image: &'a [u8],
    code_offset: usize,
    code: &'a [u8],
}

impl<'a> MaxwellShaderProgramView<'a> {
    /// Creates a view over one exact graphics-stage program or compute kernel.
    ///
    /// program_image must contain only this stage's declared program extent.
    /// Graphics stages have an opaque 0x50-byte SPH prefix; compute has none.
    /// No copy or allocation is performed.
    pub fn new(
        stage: ShaderStage,
        program_image: &'a [u8],
    ) -> Result<Self, ShaderProgramReadError> {
        let code_offset = if stage == ShaderStage::Compute {
            0
        } else {
            GRAPHICS_SHADER_HEADER_BYTES
        };

        if program_image.len() < code_offset {
            return Err(ShaderProgramReadError::TruncatedGraphicsHeader);
        }

        let code = &program_image[code_offset..];
        if code.is_empty() {
            return Err(ShaderProgramReadError::EmptyCode);
        }
        if code.len() > MAX_SHADER_PROGRAM_CODE_BYTES {
            return Err(ShaderProgramReadError::CodeTooLarge);
        }
        if !code.len().is_multiple_of(core::mem::size_of::<u64>()) {
            return Err(ShaderProgramReadError::CodeNotWordAligned);
        }

        Ok(Self {
            stage,
            program_image,
            code_offset,
            code,
        })
    }

    pub const fn stage(&self) -> ShaderStage {
        self.stage
    }

    /// Returns the graphics SPH as opaque bytes. Compute kernels have no SPH.
    pub fn graphics_header(&self) -> Option<&'a [u8]> {
        if self.stage == ShaderStage::Compute {
            None
        } else {
            Some(&self.program_image[..GRAPHICS_SHADER_HEADER_BYTES])
        }
    }

    /// Returns the exact raw code section, including scheduler words.
    pub const fn code_bytes(&self) -> &'a [u8] {
        self.code
    }

    pub const fn code_offset_in_program(&self) -> usize {
        self.code_offset
    }

    pub const fn program_byte_len(&self) -> usize {
        self.program_image.len()
    }

    pub const fn word_count(&self) -> usize {
        self.code.len() / core::mem::size_of::<u64>()
    }

    /// Counts scheduler slots at 0, 4, 8, ... without decoding their payload.
    pub const fn scheduler_word_count(&self) -> usize {
        self.word_count().div_ceil(4)
    }

    pub const fn instruction_word_count(&self) -> usize {
        self.word_count() - self.scheduler_word_count()
    }

    /// Reads one raw stream word. Returns None for any out-of-range slot.
    pub fn word_at(&self, slot_index: usize) -> Option<ShaderProgramWord> {
        if slot_index >= self.word_count() {
            return None;
        }

        let code_byte_offset = slot_index.checked_mul(core::mem::size_of::<u64>())?;
        let end = code_byte_offset.checked_add(8)?;
        let word_bytes: [u8; 8] = self.code.get(code_byte_offset..end)?.try_into().ok()?;
        let kind = if slot_index % 4 == 0 {
            ShaderProgramWordKind::Scheduler
        } else {
            ShaderProgramWordKind::Instruction
        };

        Some(ShaderProgramWord {
            slot_index,
            program_byte_offset: self.code_offset + code_byte_offset,
            raw: u64::from_le_bytes(word_bytes),
            kind,
        })
    }

    pub fn words(&self) -> ShaderProgramWordIter<'_, 'a> {
        ShaderProgramWordIter {
            view: self,
            next_slot: 0,
        }
    }
}

pub struct ShaderProgramWordIter<'view, 'data> {
    view: &'view MaxwellShaderProgramView<'data>,
    next_slot: usize,
}

impl Iterator for ShaderProgramWordIter<'_, '_> {
    type Item = ShaderProgramWord;

    fn next(&mut self) -> Option<Self::Item> {
        let word = self.view.word_at(self.next_slot)?;
        self.next_slot += 1;
        Some(word)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.view.word_count().saturating_sub(self.next_slot);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for ShaderProgramWordIter<'_, '_> {}
impl core::iter::FusedIterator for ShaderProgramWordIter<'_, '_> {}

pub const fn abi_self_check() -> bool {
    GRAPHICS_SHADER_HEADER_BYTES == 0x50
        && MAX_SHADER_PROGRAM_CODE_BYTES / 8 == MAX_SHADER_PROGRAM_CODE_WORDS
        && MAX_SHADER_PROGRAM_CODE_WORDS <= usize::MAX / 8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graphics_image(words: &[u64]) -> Vec<u8> {
        let mut image = vec![0xA5; GRAPHICS_SHADER_HEADER_BYTES];
        for word in words {
            image.extend_from_slice(&word.to_le_bytes());
        }
        image
    }

    #[test]
    fn graphics_stage_keeps_header_opaque_and_starts_code_after_it() {
        let image = graphics_image(&[0x1122_3344_5566_7788, 0x8877_6655_4433_2211]);
        let view = MaxwellShaderProgramView::new(ShaderStage::Vertex, &image).unwrap();

        assert_eq!(view.stage(), ShaderStage::Vertex);
        assert_eq!(view.graphics_header(), Some(&image[..0x50]));
        assert_eq!(view.code_offset_in_program(), 0x50);
        assert_eq!(view.program_byte_len(), 0x50 + 16);
        assert_eq!(view.word_count(), 2);
        assert_eq!(view.instruction_word_count(), 1);
        assert_eq!(view.word_at(0).unwrap().raw, 0x1122_3344_5566_7788);
        assert_eq!(view.word_at(0).unwrap().program_byte_offset, 0x50);
    }

    #[test]
    fn compute_kernel_has_no_graphics_header() {
        let words = [0xE300_0000_0007_000Fu64, 0xE240_0FFF_FF87_000Fu64];
        let image: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let view = MaxwellShaderProgramView::new(ShaderStage::Compute, &image).unwrap();

        assert_eq!(view.graphics_header(), None);
        assert_eq!(view.code_offset_in_program(), 0);
        assert_eq!(view.word_at(0).unwrap().raw, words[0]);
        assert_eq!(view.word_at(1).unwrap().raw, words[1]);
    }

    #[test]
    fn scheduler_slots_are_classified_every_fourth_word() {
        let image = graphics_image(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let view = MaxwellShaderProgramView::new(ShaderStage::Fragment, &image).unwrap();
        let words: Vec<_> = view.words().collect();

        let scheduler_slots: Vec<_> = words.iter()
            .filter(|word| word.kind == ShaderProgramWordKind::Scheduler)
            .map(|word| word.slot_index)
            .collect();
        assert_eq!(scheduler_slots, [0, 4, 8]);
        assert_eq!(view.scheduler_word_count(), 3);
        assert_eq!(view.instruction_word_count(), 7);
        assert_eq!(view.words().len(), 10);
    }

    #[test]
    fn rejects_graphics_image_with_truncated_header() {
        let image = vec![0; GRAPHICS_SHADER_HEADER_BYTES - 1];
        assert_eq!(
            MaxwellShaderProgramView::new(ShaderStage::Vertex, &image).unwrap_err(),
            ShaderProgramReadError::TruncatedGraphicsHeader
        );
    }

    #[test]
    fn rejects_empty_graphics_and_compute_code() {
        let graphics = vec![0; GRAPHICS_SHADER_HEADER_BYTES];
        let compute: [u8; 0] = [];
        assert_eq!(
            MaxwellShaderProgramView::new(ShaderStage::Geometry, &graphics).unwrap_err(),
            ShaderProgramReadError::EmptyCode
        );
        assert_eq!(
            MaxwellShaderProgramView::new(ShaderStage::Compute, &compute).unwrap_err(),
            ShaderProgramReadError::EmptyCode
        );
    }

    #[test]
    fn rejects_non_word_aligned_code() {
        let mut image = graphics_image(&[0x55]);
        image.push(0xAA);
        assert_eq!(
            MaxwellShaderProgramView::new(ShaderStage::TessellationControl, &image).unwrap_err(),
            ShaderProgramReadError::CodeNotWordAligned
        );
    }

    #[test]
    fn rejects_code_over_the_bounded_limit() {
        let image = vec![0; GRAPHICS_SHADER_HEADER_BYTES + MAX_SHADER_PROGRAM_CODE_BYTES + 8];
        assert_eq!(
            MaxwellShaderProgramView::new(ShaderStage::Vertex, &image).unwrap_err(),
            ShaderProgramReadError::CodeTooLarge
        );
    }

    #[test]
    fn out_of_range_word_reads_are_non_panicking() {
        let image = graphics_image(&[0xCAFE]);
        let view = MaxwellShaderProgramView::new(ShaderStage::Vertex, &image).unwrap();
        assert!(view.word_at(1).is_none());
        assert!(view.word_at(usize::MAX).is_none());
    }

    #[test]
    fn iterator_is_exact_and_fused() {
        let image = graphics_image(&[0, 1, 2, 3, 4]);
        let view = MaxwellShaderProgramView::new(ShaderStage::Vertex, &image).unwrap();
        let mut words = view.words();

        assert_eq!(words.len(), 5);
        for _ in 0..5 {
            assert!(words.next().is_some());
        }
        assert_eq!(words.len(), 0);
        assert!(words.next().is_none());
    }

    #[test]
    fn abi_contract_constants_are_consistent() {
        assert!(abi_self_check());
    }
}
