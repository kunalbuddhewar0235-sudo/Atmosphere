//! Exact, generation-qualified acquisition of guest Maxwell shader images.
//!
//! A SetProgram register supplies a guest GPU address and GPR footprint, but
//! does not declare the shader's byte extent. This API therefore requires an
//! independently validated exact image length from a future NVN/program
//! container source; it never derives a length from NumRegisters or scans for
//! an EXIT instruction/padding pattern.

use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use crate::maxwell_shader_ir::ShaderStage;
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
    ControlMetadata(crate::maxwell_shader_program_extent::Nvn1ShaderProgramExtentError),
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
