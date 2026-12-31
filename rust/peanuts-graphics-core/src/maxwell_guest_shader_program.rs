//! Exact, generation-qualified acquisition of guest Maxwell shader images.
//!
//! SetProgram does not declare byte length. The live supported-subset reader
//! uses a mapped-allocation upper bound and accepts only a bounded program
//! ending in a verified unconditional GM20B EXIT; it never guesses from
//! NumRegisters or scans NOP/padding heuristics.

use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use crate::maxwell_shader_ir::ShaderStage;
use crate::maxwell_gm20b_graphics::{
    classify_gm20b_exit_instruction, Gm20bExitInstructionClass,
    MAX_GM20B_GRAPHICS_INSTRUCTIONS,
};
use crate::maxwell_shader_program::{
    MaxwellShaderProgramView, ShaderProgramReadError,
    GRAPHICS_SHADER_HEADER_BYTES, MAX_SHADER_PROGRAM_CODE_BYTES,
};
use crate::maxwell_shader_state::MaxwellShaderSubchannelState;
use crate::maxwell_vulkan_draw_description::GuestGpuMemoryReader;

pub const MAX_GRAPHICS_SHADER_IMAGE_BYTES: usize =
    MAX_SHADER_PROGRAM_CODE_BYTES + GRAPHICS_SHADER_HEADER_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestMaxwellShaderImageError<E> {
    InvalidStageSlot,
    InvalidSubchannel,
    ProcessState,
    DisabledStage,
    InvalidStageId(u8),
    MissingProgramAddress,
    MissingProgramLength,
    ProgramTooLarge,
    GuestMemory(E),
    AllocationFailure,
    GuestMemoryChanged,
    InvalidProgramImage(ShaderProgramReadError),
    MissingProgramTerminator,
    UnsupportedProgramControlFlow,
    TooManyInstructions,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestMaxwellShaderProgramImage {
    pub stage_slot: u8,
    pub stage_id: u8,
    pub stage: ShaderStage,
    pub guest_gpu_va: u64,
    pub identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
    pub image: Vec<u8>,
}

impl GuestMaxwellShaderProgramImage {
    pub fn program_view(
        &self,
    ) -> Result<MaxwellShaderProgramView<'_>, ShaderProgramReadError> {
        MaxwellShaderProgramView::new(self.stage, &self.image)
    }
}


/// Reader for the bounded live GM20B subset. The reported contiguous extent is
/// a mapping/allocation limit only; the shader scanner must find unconditional EXIT.
pub trait GuestGpuShaderProgramReader: GuestGpuMemoryReader {
    fn readable_contiguous_extent(&self, gpu_va: u64) -> Result<u64, Self::Error>;
}

pub const fn shader_stage_from_maxwell_id(stage_id: u8) -> Option<ShaderStage> {
    match stage_id {
        0 | 1 => Some(ShaderStage::Vertex),
        2 => Some(ShaderStage::TessellationControl),
        3 => Some(ShaderStage::TessellationEvaluation),
        4 => Some(ShaderStage::Geometry),
        5 => Some(ShaderStage::Fragment),
        _ => None,
    }
}

/// Read one exact shader image from the selected SetProgram slot.
///
/// The source extent is deliberately explicit: Maxwells's NumRegisters field
/// is a register footprint and must never be interpreted as byte length. The
/// returned identity/revision is pinned as metadata for the later shader and
/// pipeline cache key. The caller must still keep or revalidate the guest
/// allocation before using the image to create GPU work.
pub fn read_guest_maxwell_shader_program<R: GuestGpuMemoryReader>(
    subchannel: &MaxwellShaderSubchannelState,
    stage_slot: u8,
    exact_program_byte_len: usize,
    reader: &R,
) -> Result<GuestMaxwellShaderProgramImage, GuestMaxwellShaderImageError<R::Error>> {
    let binding = subchannel.stages.get(usize::from(stage_slot))
        .ok_or(GuestMaxwellShaderImageError::InvalidStageSlot)?;
    if !binding.enabled() {
        return Err(GuestMaxwellShaderImageError::DisabledStage);
    }
    let stage_id = binding.stage_id();
    let stage = shader_stage_from_maxwell_id(stage_id)
        .ok_or(GuestMaxwellShaderImageError::InvalidStageId(stage_id))?;
    let guest_gpu_va = binding.program_gpu_va(subchannel.program_region)
        .ok_or(GuestMaxwellShaderImageError::MissingProgramAddress)?;
    if exact_program_byte_len == 0 {
        return Err(GuestMaxwellShaderImageError::MissingProgramLength);
    }
    if exact_program_byte_len > MAX_GRAPHICS_SHADER_IMAGE_BYTES {
        return Err(GuestMaxwellShaderImageError::ProgramTooLarge);
    }

    // Validate the exact stage-specific image contract before allocating or
    // reading guest bytes.
    if exact_program_byte_len < GRAPHICS_SHADER_HEADER_BYTES {
        return Err(GuestMaxwellShaderImageError::InvalidProgramImage(
            ShaderProgramReadError::TruncatedGraphicsHeader,
        ));
    }
    if exact_program_byte_len == GRAPHICS_SHADER_HEADER_BYTES {
        return Err(GuestMaxwellShaderImageError::InvalidProgramImage(
            ShaderProgramReadError::EmptyCode,
        ));
    }
    let code_bytes = exact_program_byte_len - GRAPHICS_SHADER_HEADER_BYTES;
    if code_bytes % core::mem::size_of::<u64>() != 0 {
        return Err(GuestMaxwellShaderImageError::InvalidProgramImage(
            ShaderProgramReadError::CodeNotWordAligned,
        ));
    }

    let (identity, content_revision) = reader
        .identity_and_revision(guest_gpu_va, exact_program_byte_len)
        .map_err(GuestMaxwellShaderImageError::GuestMemory)?;

    let mut image = Vec::new();
    image.try_reserve_exact(exact_program_byte_len)
        .map_err(|_| GuestMaxwellShaderImageError::AllocationFailure)?;
    image.resize(exact_program_byte_len, 0);
    let copied_revision = reader
        .read_with_identity_and_revision(guest_gpu_va, identity, &mut image)
        .map_err(GuestMaxwellShaderImageError::GuestMemory)?;
    if copied_revision != content_revision {
        image.fill(0);
        return Err(GuestMaxwellShaderImageError::GuestMemoryChanged);
    }

    let (identity_after, revision_after) = reader
        .identity_and_revision(guest_gpu_va, exact_program_byte_len)
        .map_err(GuestMaxwellShaderImageError::GuestMemory)?;
    if identity_after != identity || revision_after != content_revision {
        image.fill(0);
        return Err(GuestMaxwellShaderImageError::GuestMemoryChanged);
    }

    MaxwellShaderProgramView::new(stage, &image)
        .map_err(GuestMaxwellShaderImageError::InvalidProgramImage)?;

    Ok(GuestMaxwellShaderProgramImage {
        stage_slot,
        stage_id,
        stage,
        guest_gpu_va,
        identity,
        content_revision,
        image,
    })
}


/// Acquire one Switch GM20B graphics program from its exact SetProgram slot.
/// The current GPU mapping bounds the read; only a verified unconditional EXIT
/// determines the returned image extent. Scheduler words are skipped, unknown
/// instructions are preserved for the full decoder to reject, and all chunks
/// must come from one allocation generation and one content revision.
pub fn read_guest_maxwell_shader_program_to_exit<R: GuestGpuShaderProgramReader>(
    subchannel: &MaxwellShaderSubchannelState,
    stage_slot: u8,
    reader: &R,
) -> Result<GuestMaxwellShaderProgramImage, GuestMaxwellShaderImageError<R::Error>> {
    let binding = subchannel.stages.get(usize::from(stage_slot))
        .ok_or(GuestMaxwellShaderImageError::InvalidStageSlot)?;
    if !binding.enabled() {
        return Err(GuestMaxwellShaderImageError::DisabledStage);
    }
    let stage_id = binding.stage_id();
    let stage = shader_stage_from_maxwell_id(stage_id)
        .ok_or(GuestMaxwellShaderImageError::InvalidStageId(stage_id))?;
    if !matches!(stage, ShaderStage::Vertex | ShaderStage::Fragment) {
        return Err(GuestMaxwellShaderImageError::UnsupportedProgramControlFlow);
    }
    let guest_gpu_va = binding.program_gpu_va(subchannel.program_region)
        .ok_or(GuestMaxwellShaderImageError::MissingProgramAddress)?;
    let mapped_extent = reader
        .readable_contiguous_extent(guest_gpu_va)
        .map_err(GuestMaxwellShaderImageError::GuestMemory)?;
    let maximum_slots = MAX_GM20B_GRAPHICS_INSTRUCTIONS
        .checked_add((MAX_GM20B_GRAPHICS_INSTRUCTIONS + 2) / 3)
        .and_then(|count| count.checked_mul(8))
        .and_then(|bytes| bytes.checked_add(GRAPHICS_SHADER_HEADER_BYTES))
        .ok_or(GuestMaxwellShaderImageError::ProgramTooLarge)?;
    let maximum_image_bytes = usize::try_from(mapped_extent)
        .unwrap_or(usize::MAX)
        .min(MAX_GRAPHICS_SHADER_IMAGE_BYTES)
        .min(maximum_slots)
        & !7usize;
    if maximum_image_bytes < GRAPHICS_SHADER_HEADER_BYTES + 8 {
        return Err(GuestMaxwellShaderImageError::MissingProgramLength);
    }

    let (base_identity, content_revision) = reader
        .identity_and_revision(guest_gpu_va, GRAPHICS_SHADER_HEADER_BYTES)
        .map_err(GuestMaxwellShaderImageError::GuestMemory)?;
    let mut image = Vec::new();
    image.try_reserve_exact(GRAPHICS_SHADER_HEADER_BYTES + 4096)
        .map_err(|_| GuestMaxwellShaderImageError::AllocationFailure)?;
    image.resize(GRAPHICS_SHADER_HEADER_BYTES, 0);
    let header_revision = reader
        .read_with_identity_and_revision(guest_gpu_va, base_identity, &mut image)
        .map_err(GuestMaxwellShaderImageError::GuestMemory)?;
    if header_revision != content_revision {
        image.fill(0);
        return Err(GuestMaxwellShaderImageError::GuestMemoryChanged);
    }

    let mut instruction_count = 0usize;
    while image.len() < maximum_image_bytes {
        let remaining = maximum_image_bytes - image.len();
        let chunk_len = remaining.min(32) & !7usize;
        if chunk_len == 0 {
            break;
        }
        let chunk_offset = u64::try_from(image.len())
            .map_err(|_| GuestMaxwellShaderImageError::ProgramTooLarge)?;
        let chunk_address = guest_gpu_va.checked_add(chunk_offset)
            .ok_or(GuestMaxwellShaderImageError::ProgramTooLarge)?;
        let (chunk_identity, chunk_revision) = reader
            .identity_and_revision(chunk_address, chunk_len)
            .map_err(GuestMaxwellShaderImageError::GuestMemory)?;
        let expected_offset = base_identity.allocation_offset.checked_add(chunk_offset)
            .ok_or(GuestMaxwellShaderImageError::ProgramTooLarge)?;
        if chunk_identity.memory_handle != base_identity.memory_handle
            || chunk_identity.allocation_generation != base_identity.allocation_generation
            || chunk_identity.allocation_offset != expected_offset
            || chunk_revision != content_revision
        {
            image.fill(0);
            return Err(GuestMaxwellShaderImageError::GuestMemoryChanged);
        }
        let mut chunk = [0u8; 32];
        let copied_revision = reader
            .read_with_identity_and_revision(
                chunk_address,
                chunk_identity,
                &mut chunk[..chunk_len],
            )
            .map_err(GuestMaxwellShaderImageError::GuestMemory)?;
        if copied_revision != content_revision {
            image.fill(0);
            return Err(GuestMaxwellShaderImageError::GuestMemoryChanged);
        }

        let first_slot = (image.len() - GRAPHICS_SHADER_HEADER_BYTES) / 8;
        let mut exit_end = None;
        for local_offset in (0..chunk_len).step_by(8) {
            let slot_index = first_slot + local_offset / 8;
            if slot_index % 4 == 0 {
                continue; // scheduler word, not an instruction
            }
            instruction_count += 1;
            if instruction_count > MAX_GM20B_GRAPHICS_INSTRUCTIONS {
                image.fill(0);
                return Err(GuestMaxwellShaderImageError::TooManyInstructions);
            }
            let raw = u64::from_le_bytes(
                chunk[local_offset..local_offset + 8]
                    .try_into()
                    .map_err(|_| GuestMaxwellShaderImageError::ProgramTooLarge)?,
            );
            match classify_gm20b_exit_instruction(raw) {
                Gm20bExitInstructionClass::NotExit => {}
                Gm20bExitInstructionClass::Unconditional => {
                    exit_end = Some(local_offset + 8);
                    break;
                }
                Gm20bExitInstructionClass::VertexAConditionalFcsMTr if stage_id == 0 => {}
                Gm20bExitInstructionClass::VertexAConditionalFcsMTr
                | Gm20bExitInstructionClass::Unsupported => {
                    image.fill(0);
                    return Err(GuestMaxwellShaderImageError::UnsupportedProgramControlFlow);
                }
            }
        }

        let bytes_to_append = exit_end.unwrap_or(chunk_len);
        image.try_reserve(bytes_to_append)
            .map_err(|_| GuestMaxwellShaderImageError::AllocationFailure)?;
        image.extend_from_slice(&chunk[..bytes_to_append]);
        if exit_end.is_some() {
            let (final_identity, final_revision) = reader
                .identity_and_revision(guest_gpu_va, image.len())
                .map_err(GuestMaxwellShaderImageError::GuestMemory)?;
            if final_identity != base_identity || final_revision != content_revision {
                image.fill(0);
                return Err(GuestMaxwellShaderImageError::GuestMemoryChanged);
            }
            MaxwellShaderProgramView::new(stage, &image)
                .map_err(GuestMaxwellShaderImageError::InvalidProgramImage)?;
            return Ok(GuestMaxwellShaderProgramImage {
                stage_slot,
                stage_id,
                stage,
                guest_gpu_va,
                identity: base_identity,
                content_revision,
                image,
            });
        }
    }
    image.fill(0);
    Err(GuestMaxwellShaderImageError::MissingProgramTerminator)
}

pub const fn abi_self_check() -> bool {
    MAX_GRAPHICS_SHADER_IMAGE_BYTES == MAX_SHADER_PROGRAM_CODE_BYTES + 0x50
        && matches!(shader_stage_from_maxwell_id(0), Some(ShaderStage::Vertex))
        && matches!(shader_stage_from_maxwell_id(1), Some(ShaderStage::Vertex))
        && matches!(shader_stage_from_maxwell_id(5), Some(ShaderStage::Fragment))
        && shader_stage_from_maxwell_id(6).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_guest_shader_program::shader_stage_from_maxwell_id;
    use crate::maxwell_shader_state::{
        apply_one, MaxwellShaderProgramRegion,
        APPLY_RECOGNIZED,
    };
    use crate::maxwell_vulkan_draw_description::GuestGpuMemoryReader;

    struct Reader {
        base: u64,
        bytes: Vec<u8>,
        identity: GuestGpuBufferIdentity,
        revision: u64,
        changed_on_read: bool,
    }

    impl GuestGpuMemoryReader for Reader {
        type Error = ();

        fn identity_and_revision(
            &self,
            gpu_va: u64,
            byte_len: usize,
        ) -> Result<(GuestGpuBufferIdentity, u64), Self::Error> {
            let start = usize::try_from(gpu_va.checked_sub(self.base).ok_or(())?).map_err(|_| ())?;
            let end = start.checked_add(byte_len).ok_or(())?;
            if end > self.bytes.len() { return Err(()); }
            let mut identity = self.identity;
            identity.allocation_offset = identity.allocation_offset.checked_add(start as u64).ok_or(())?;
            Ok((identity, self.revision))
        }

        fn read_with_identity_and_revision(
            &self,
            gpu_va: u64,
            expected: GuestGpuBufferIdentity,
            output: &mut [u8],
        ) -> Result<u64, Self::Error> {
            let start = usize::try_from(gpu_va.checked_sub(self.base).ok_or(())?).map_err(|_| ())?;
            let end = start.checked_add(output.len()).ok_or(())?;
            let expected_offset = self.identity.allocation_offset.checked_add(start as u64).ok_or(())?;
            if end > self.bytes.len()
                || expected.memory_handle != self.identity.memory_handle
                || expected.allocation_generation != self.identity.allocation_generation
                || expected.allocation_offset != expected_offset
            {
                return Err(());
            }
            output.copy_from_slice(&self.bytes[start..end]);
            Ok(if self.changed_on_read { self.revision + 1 } else { self.revision })
        }
    }

    fn state_with_vertex_stage() -> MaxwellShaderSubchannelState {
        let mut state = MaxwellShaderSubchannelState::default();
        state.program_region = MaxwellShaderProgramRegion {
            address: 0x12_0000,
            upper_valid: true,
            lower_valid: true,
        };
        assert_eq!(apply_one_state(&mut state), APPLY_RECOGNIZED);
        state
    }

    fn apply_one_state(state: &mut MaxwellShaderSubchannelState) -> i32 {
        // SetProgram slot 0: enabled VertexA, stage ID 0, offset 0x100.
        let mut capture = crate::maxwell_shader_state::MaxwellShaderStateCapture::default();
        capture.subchannels[0] = *state;
        apply_one(&mut capture, 0, 0x2000, 1);
        apply_one(&mut capture, 0, 0x2004, 0x100);
        *state = capture.subchannels[0];
        APPLY_RECOGNIZED
    }

    fn fixture_reader(changed: bool) -> Reader {
        let mut bytes = vec![0xA5; GRAPHICS_SHADER_HEADER_BYTES + 16];
        bytes[GRAPHICS_SHADER_HEADER_BYTES..].copy_from_slice(&[
            1,0,0,0,0,0,0,0, 2,0,0,0,0,0,0,0,
        ]);
        Reader {
            base: 0x12_0100,
            bytes,
            identity: GuestGpuBufferIdentity {
                memory_handle: 9, allocation_generation: 4, allocation_offset: 0,
            },
            revision: 22,
            changed_on_read: changed,
        }
    }

    #[test]
    fn reads_exact_guest_program_with_generation_and_revision() {
        let state = state_with_vertex_stage();
        let image = read_guest_maxwell_shader_program(&state, 0, 0x50 + 16, &fixture_reader(false)).unwrap();
        assert_eq!(image.guest_gpu_va, 0x12_0100);
        assert_eq!(image.stage, ShaderStage::Vertex);
        assert_eq!(image.identity.memory_handle, 9);
        assert_eq!(image.content_revision, 22);
        assert_eq!(image.program_view().unwrap().word_count(), 2);
    }

    #[test]
    fn rejects_unknown_stage_and_unknown_length_without_guessing() {
        let mut state = state_with_vertex_stage();
        state.stages[0].config = 1 | (6 << 4);
        assert!(matches!(
            read_guest_maxwell_shader_program(&state, 0, 0x50+16, &fixture_reader(false)),
            Err(GuestMaxwellShaderImageError::InvalidStageId(6))
        ));
        state.stages[0].config = 1;
        assert!(matches!(
            read_guest_maxwell_shader_program(&state, 0, 0, &fixture_reader(false)),
            Err(GuestMaxwellShaderImageError::MissingProgramLength)
        ));
    }

    #[test]
    fn rejects_incompatible_extent_and_detects_changed_shader_memory() {
        let state = state_with_vertex_stage();
        assert!(matches!(
            read_guest_maxwell_shader_program(&state,0,0x50+9,&fixture_reader(false)),
            Err(GuestMaxwellShaderImageError::InvalidProgramImage(
                ShaderProgramReadError::CodeNotWordAligned
            ))
        ));
        assert!(matches!(
            read_guest_maxwell_shader_program(&state,0,0x50+16,&fixture_reader(true)),
            Err(GuestMaxwellShaderImageError::GuestMemoryChanged)
        ));
    }
}
