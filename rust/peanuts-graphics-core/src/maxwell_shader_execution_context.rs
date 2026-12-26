//! Process-owned Maxwell launch snapshots with generation-safe GPU inputs.
//!
//! Guest AArch64 CPU registers and Maxwell shader GPRs are separate execution
//! domains. This module stores only Maxwell state supplied by a validated
//! command/launch decoder; it never aliases or reinterprets guest CPU registers.

use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use crate::maxwell_shader_ir::ShaderStage;
use crate::maxwell_shader_program::{
    MaxwellShaderProgramView, ShaderProgramReadError, GRAPHICS_SHADER_HEADER_BYTES,
    MAX_SHADER_PROGRAM_CODE_BYTES,
};
use crate::parallel_runtime_contracts::ResourceAccess;
use crate::sha256::Sha256;

pub const MAXIMUM_MAXWELL_SHADER_INVOCATIONS: u32 = 4096;
/// Bound retained launch snapshots to roughly 50 MiB even at maximum extents.
pub const MAXIMUM_MAXWELL_SHADER_CONTEXTS_PER_PROCESS: usize = 4;
pub const MAXIMUM_MAXWELL_SHADER_RESOURCE_BINDINGS: usize = 64;
pub const MAXIMUM_MAXWELL_CONSTANT_BUFFER_BYTES: usize = 64 * 1024;
pub const MAXIMUM_MAXWELL_SHADER_PROGRAM_IMAGE_BYTES: usize =
    MAX_SHADER_PROGRAM_CODE_BYTES + GRAPHICS_SHADER_HEADER_BYTES;
pub const MAXWELL_GPR_COUNT: usize = 256;
pub const MAXWELL_PREDICATE_COUNT: usize = 7;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellShaderResourceRange {
    pub gpu_va: u64,
    pub byte_len: usize,
    pub access: ResourceAccess,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaxwellShaderResourceBinding {
    pub gpu_va: u64,
    pub byte_len: u64,
    pub identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
    pub access: ResourceAccess,
}

/// Input assembled by the Maxwell/NVN launch decoder. Register words are
/// register-major (SoA): register * invocation_count + invocation_index.
pub struct MaxwellShaderExecutionContextInput<'a> {
    pub stage: ShaderStage,
    pub program_gpu_va: u64,
    pub program_byte_len: usize,
    pub invocation_count: u32,
    pub gpr_soa: &'a [u32],
    pub predicate_soa: &'a [u32],
    pub constant_buffer: &'a [u8],
    pub resources: &'a [MaxwellShaderResourceRange],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MaxwellShaderExecutionContextError {
    InvalidIdentity,
    InvalidProgramRange,
    ProgramTooLarge,
    ProgramLayout(ShaderProgramReadError),
    InvalidInvocationCount,
    GprPlaneSizeMismatch,
    PredicatePlaneSizeMismatch,
    ConstantBufferTooLarge,
    ConstantBufferAlignment,
    TooManyResourceBindings,
    ContextLimitExceeded,
    InvalidResourceRange,
    UnsupportedResourceAccess,
    AllocationFailure,
    StaleOwner,
    StaleProgramMapping,
    StaleResourceMapping,
}

fn copy_slice<T: Copy>(source: &[T]) -> Result<Vec<T>, MaxwellShaderExecutionContextError> {
    let mut output = Vec::new();
    output.try_reserve_exact(source.len())
        .map_err(|_| MaxwellShaderExecutionContextError::AllocationFailure)?;
    output.extend_from_slice(source);
    Ok(output)
}

/// Immutable shader launch state, bound to one process and address-space generation.
pub struct MaxwellShaderExecutionContext {
    context_id: u64,
    owner_process_id: u64,
    address_space_generation: u64,
    stage: ShaderStage,
    program_gpu_va: u64,
    program_mapping: GuestGpuBufferIdentity,
    program_revision: u64,
    program_digest: [u8; 32],
    program_image: Vec<u8>,
    invocation_count: u32,
    gpr_soa: Vec<u32>,
    predicate_soa: Vec<u32>,
    constant_buffer: Vec<u8>,
    resources: Vec<MaxwellShaderResourceBinding>,
}

impl MaxwellShaderExecutionContext {
    // Shader context binds authenticated owner, address-space generation, guest bytes and GPU identity.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        context_id: u64,
        owner_process_id: u64,
        address_space_generation: u64,
        input: &MaxwellShaderExecutionContextInput<'_>,
        program_image: Vec<u8>,
        program_mapping: GuestGpuBufferIdentity,
        program_revision: u64,
        resources: Vec<MaxwellShaderResourceBinding>,
    ) -> Result<Self, MaxwellShaderExecutionContextError> {
        if context_id == 0 || owner_process_id == 0 || address_space_generation == 0
            || program_mapping.memory_handle == 0
            || program_mapping.allocation_generation == 0
        {
            return Err(MaxwellShaderExecutionContextError::InvalidIdentity);
        }
        if input.program_byte_len > MAXIMUM_MAXWELL_SHADER_PROGRAM_IMAGE_BYTES {
            return Err(MaxwellShaderExecutionContextError::ProgramTooLarge);
        }
        if input.program_byte_len == 0
            || program_image.len() != input.program_byte_len
            || input.program_gpu_va.checked_add(input.program_byte_len as u64).is_none()
        {
            return Err(MaxwellShaderExecutionContextError::InvalidProgramRange);
        }
        MaxwellShaderProgramView::new(input.stage, &program_image)
            .map_err(MaxwellShaderExecutionContextError::ProgramLayout)?;

        if input.invocation_count == 0
            || input.invocation_count > MAXIMUM_MAXWELL_SHADER_INVOCATIONS
        {
            return Err(MaxwellShaderExecutionContextError::InvalidInvocationCount);
        }
        let lanes = input.invocation_count as usize;
        let expected_gprs = MAXWELL_GPR_COUNT.checked_mul(lanes)
            .ok_or(MaxwellShaderExecutionContextError::GprPlaneSizeMismatch)?;
        let expected_predicates = MAXWELL_PREDICATE_COUNT.checked_mul(lanes)
            .ok_or(MaxwellShaderExecutionContextError::PredicatePlaneSizeMismatch)?;
        if input.gpr_soa.len() != expected_gprs {
            return Err(MaxwellShaderExecutionContextError::GprPlaneSizeMismatch);
        }
        if input.predicate_soa.len() != expected_predicates {
            return Err(MaxwellShaderExecutionContextError::PredicatePlaneSizeMismatch);
        }
        if input.constant_buffer.len() > MAXIMUM_MAXWELL_CONSTANT_BUFFER_BYTES {
            return Err(MaxwellShaderExecutionContextError::ConstantBufferTooLarge);
        }
        if input.constant_buffer.len() & 3 != 0 {
            return Err(MaxwellShaderExecutionContextError::ConstantBufferAlignment);
        }
        if input.resources.len() > MAXIMUM_MAXWELL_SHADER_RESOURCE_BINDINGS
            || resources.len() != input.resources.len()
        {
            return Err(MaxwellShaderExecutionContextError::TooManyResourceBindings);
        }
        for (range, binding) in input.resources.iter().zip(resources.iter()) {
            if range.byte_len == 0
                || range.gpu_va.checked_add(range.byte_len as u64).is_none()
                || binding.gpu_va != range.gpu_va
                || binding.byte_len != range.byte_len as u64
            {
                return Err(MaxwellShaderExecutionContextError::InvalidResourceRange);
            }
            // Writable storage and image outputs need a separate GPU writeback
            // and coherence contract. This snapshot bridge fails closed for now.
            if range.access != ResourceAccess::ReadOnly
                || binding.access != ResourceAccess::ReadOnly
            {
                return Err(MaxwellShaderExecutionContextError::UnsupportedResourceAccess);
            }
            if binding.identity.memory_handle == 0
                || binding.identity.allocation_generation == 0
            {
                return Err(MaxwellShaderExecutionContextError::InvalidIdentity);
            }
        }

        let mut hasher = Sha256::new();
        hasher.update(&program_image);
        let program_digest = hasher.finalize();

        Ok(Self {
            context_id,
            owner_process_id,
            address_space_generation,
            stage: input.stage,
            program_gpu_va: input.program_gpu_va,
            program_mapping,
            program_revision,
            program_digest,
            program_image,
            invocation_count: input.invocation_count,
            gpr_soa: copy_slice(input.gpr_soa)?,
            predicate_soa: copy_slice(input.predicate_soa)?,
            constant_buffer: copy_slice(input.constant_buffer)?,
            resources,
        })
    }

    pub const fn context_id(&self) -> u64 { self.context_id }
    pub const fn owner_process_id(&self) -> u64 { self.owner_process_id }
    pub const fn address_space_generation(&self) -> u64 { self.address_space_generation }
    pub const fn stage(&self) -> ShaderStage { self.stage }
    pub const fn program_gpu_va(&self) -> u64 { self.program_gpu_va }
    pub const fn program_mapping(&self) -> GuestGpuBufferIdentity { self.program_mapping }
    pub const fn program_revision(&self) -> u64 { self.program_revision }
    pub const fn program_digest(&self) -> [u8; 32] { self.program_digest }
    pub const fn invocation_count(&self) -> u32 { self.invocation_count }
    pub fn program_image(&self) -> &[u8] { &self.program_image }
    pub fn gpr_soa(&self) -> &[u32] { &self.gpr_soa }
    pub fn predicate_soa(&self) -> &[u32] { &self.predicate_soa }
    pub fn constant_buffer(&self) -> &[u8] { &self.constant_buffer }
    pub fn resources(&self) -> &[MaxwellShaderResourceBinding] { &self.resources }

    /// Commit the GPR plane returned by a completed supported GPU dispatch.
    /// The exact length is checked and the existing bounded allocation reused.
    pub(crate) fn replace_gpr_soa(
        &mut self,
        updated: &[u32],
    ) -> Result<(), MaxwellShaderExecutionContextError> {
        if updated.len() != self.gpr_soa.len() {
            return Err(MaxwellShaderExecutionContextError::GprPlaneSizeMismatch);
        }
        self.gpr_soa.copy_from_slice(updated);
        Ok(())
    }

    pub const fn abi_self_check() -> bool {
        MAXIMUM_MAXWELL_SHADER_INVOCATIONS == 4096
            && MAXIMUM_MAXWELL_SHADER_CONTEXTS_PER_PROCESS == 4
            && MAXIMUM_MAXWELL_SHADER_RESOURCE_BINDINGS == 64
            && MAXIMUM_MAXWELL_CONSTANT_BUFFER_BYTES == 65_536
            && MAXWELL_GPR_COUNT == 256
            && MAXWELL_PREDICATE_COUNT == 7
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;

    fn launch<'a>(
        invocation_count: u32,
        gpr_soa: &'a [u32],
        predicate_soa: &'a [u32],
        constant_buffer: &'a [u8],
        resources: &'a [MaxwellShaderResourceRange],
    ) -> MaxwellShaderExecutionContextInput<'a> {
        MaxwellShaderExecutionContextInput {
            stage: ShaderStage::Compute,
            program_gpu_va: 0x4000_0000,
            program_byte_len: 8,
            invocation_count,
            gpr_soa,
            predicate_soa,
            constant_buffer,
            resources,
        }
    }

    fn build(input: &MaxwellShaderExecutionContextInput<'_>)
        -> Result<MaxwellShaderExecutionContext, MaxwellShaderExecutionContextError>
    {
        let bindings = input.resources.iter().enumerate().map(|(index, range)| {
            MaxwellShaderResourceBinding {
                gpu_va: range.gpu_va,
                byte_len: range.byte_len as u64,
                identity: GuestGpuBufferIdentity {
                    memory_handle: u32::try_from(index + 1).unwrap(),
                    allocation_generation: 1,
                    allocation_offset: 0,
                },
                content_revision: 1,
                access: range.access,
            }
        }).collect();
        MaxwellShaderExecutionContext::new(
            1,
            2,
            3,
            input,
            vec![0; input.program_byte_len],
            GuestGpuBufferIdentity {
                memory_handle: 4,
                allocation_generation: 5,
                allocation_offset: 0,
            },
            6,
            bindings,
        )
    }

    #[test]
    fn captures_compute_context_and_reuses_bounded_gpr_storage() {
        let gprs = vec![0x11; MAXWELL_GPR_COUNT];
        let predicates = vec![0x22; MAXWELL_PREDICATE_COUNT];
        let cbuf = [0x33; 16];
        let input = launch(1, &gprs, &predicates, &cbuf, &[]);
        let mut context = build(&input).unwrap();

        assert_eq!(context.context_id(), 1);
        assert_eq!(context.owner_process_id(), 2);
        assert_eq!(context.address_space_generation(), 3);
        assert_eq!(context.invocation_count(), 1);
        assert_eq!(context.gpr_soa(), &gprs);
        assert_eq!(context.predicate_soa(), &predicates);
        assert_eq!(context.constant_buffer(), &cbuf);
        assert_ne!(context.program_digest(), [0; 32]);

        let updated = vec![0xA5; MAXWELL_GPR_COUNT];
        context.replace_gpr_soa(&updated).unwrap();
        assert_eq!(context.gpr_soa(), updated);
        assert_eq!(
            context.replace_gpr_soa(&updated[..updated.len() - 1]),
            Err(MaxwellShaderExecutionContextError::GprPlaneSizeMismatch)
        );
    }

    #[test]
    fn rejects_invalid_invocation_and_oversized_program_without_large_allocation() {
        let empty: [u32; 0] = [];
        let no_cbuf: [u8; 0] = [];
        let input = launch(0, &empty, &empty, &no_cbuf, &[]);
        assert_eq!(
            build(&input).err(),
            Some(MaxwellShaderExecutionContextError::InvalidInvocationCount)
        );

        let gprs = vec![0; MAXWELL_GPR_COUNT];
        let predicates = vec![0; MAXWELL_PREDICATE_COUNT];
        let input = launch(1, &gprs, &predicates, &no_cbuf, &[]);
        let mut oversized = input;
        oversized.program_byte_len = MAXIMUM_MAXWELL_SHADER_PROGRAM_IMAGE_BYTES + 1;
        assert_eq!(
            MaxwellShaderExecutionContext::new(
                1,
                2,
                3,
                &oversized,
                Vec::new(),
                GuestGpuBufferIdentity {
                    memory_handle: 4,
                    allocation_generation: 5,
                    allocation_offset: 0,
                },
                6,
                Vec::new(),
            ).err(),
            Some(MaxwellShaderExecutionContextError::ProgramTooLarge)
        );
    }

    #[test]
    fn rejects_malformed_soa_and_unaligned_constant_buffer() {
        let wrong_gprs = vec![0; MAXWELL_GPR_COUNT - 1];
        let predicates = vec![0; MAXWELL_PREDICATE_COUNT];
        let no_cbuf: [u8; 0] = [];
        let input = launch(1, &wrong_gprs, &predicates, &no_cbuf, &[]);
        assert_eq!(
            build(&input).err(),
            Some(MaxwellShaderExecutionContextError::GprPlaneSizeMismatch)
        );

        let gprs = vec![0; MAXWELL_GPR_COUNT];
        let input = launch(1, &gprs, &predicates, &[1, 2, 3], &[]);
        assert_eq!(
            build(&input).err(),
            Some(MaxwellShaderExecutionContextError::ConstantBufferAlignment)
        );
    }

    #[test]
    fn rejects_writable_resources_until_gpu_writeback_is_supported() {
        let gprs = vec![0; MAXWELL_GPR_COUNT];
        let predicates = vec![0; MAXWELL_PREDICATE_COUNT];
        let resource = MaxwellShaderResourceRange {
            gpu_va: 0x5000_0000,
            byte_len: 16,
            access: ResourceAccess::ReadWrite,
        };
        let resources = [resource];
        let no_cbuf: [u8; 0] = [];
        let input = launch(1, &gprs, &predicates, &no_cbuf, &resources);
        assert_eq!(
            build(&input).err(),
            Some(MaxwellShaderExecutionContextError::UnsupportedResourceAccess)
        );
    }
}
