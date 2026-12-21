//! Versioned contracts shared by the parallel shader, GPU-memory and Vulkan workstreams.
//!
//! These are Rust-owned handoff types, not a claim that all producers/consumers
//! are already connected. Each stream must validate them before crossing into
//! another subsystem. Unknown features and malformed resource ranges fail closed.

use crate::maxwell_shader_ir::{ResourceKind, ShaderStage};
use crate::maxwell_shader_spirv::{SpirvShaderModule};
use std::collections::BTreeSet;

pub const SHADER_ARTIFACT_ABI_VERSION: u32 = 1;
pub const SHADER_ARTIFACT_SPIRV_VERSION_1_3: u32 = 0x0001_0300;
pub const MAX_SHADER_DESCRIPTOR_BINDINGS: usize = 4_096;
pub const MAX_SHADER_ENTRY_POINT_BYTES: usize = 64;
pub const MAX_SUBMISSION_RESOURCES: usize = 4_096;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceAccess {
    ReadOnly = 0,
    WriteOnly = 1,
    ReadWrite = 2,
}

impl ResourceAccess {
    pub const fn permits(self, requested: Self) -> bool {
        matches!(
            (self, requested),
            (Self::ReadOnly, Self::ReadOnly)
                | (Self::WriteOnly, Self::WriteOnly)
                | (Self::ReadWrite, Self::ReadOnly)
                | (Self::ReadWrite, Self::WriteOnly)
                | (Self::ReadWrite, Self::ReadWrite)
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShaderDescriptorContract {
    pub set: u16,
    pub binding: u16,
    pub kind: ResourceKind,
    pub access: ResourceAccess,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderArtifactContract {
    pub abi_version: u32,
    pub ir_version: u32,
    pub backend_revision: u32,
    pub stage: ShaderStage,
    pub entry_point: String,
    pub source_digest: [u8; 32],
    /// Required Vulkan feature bits. Consumers must reject unknown bits.
    pub required_features: u64,
    pub descriptors: Vec<ShaderDescriptorContract>,
    pub spirv: crate::maxwell_shader_spirv::SpirvShaderModule,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VulkanDeviceFingerprint {
    pub vendor_id: u32,
    pub device_id: u32,
    pub driver_version: u32,
    /// Vulkan pipelineCacheUUID returned by VkPhysicalDeviceProperties.
    pub pipeline_cache_uuid: [u8; 16],
    /// Packed Vulkan API version returned by VkPhysicalDeviceProperties.
    pub api_version: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShaderCacheKey {
    pub source_digest: [u8; 32],
    pub stage: ShaderStage,
    pub ir_version: u32,
    pub backend_revision: u32,
    pub spirv_version: u32,
    pub required_features: u64,
    pub device: VulkanDeviceFingerprint,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GpuAllocationIdentity {
    /// Generation-safe ID from the Rust resource registry.
    pub resource_id: u64,
    pub gpu_virtual_address: u64,
    pub byte_len: u64,
    pub generation: u32,
    pub access: ResourceAccess,
}

impl GpuAllocationIdentity {
    pub fn validate(self) -> Result<(), RuntimeContractError> {
        if self.resource_id == 0 || self.generation == 0 || self.byte_len == 0 {
            return Err(RuntimeContractError::InvalidAllocationIdentity);
        }
        self.gpu_virtual_address
            .checked_add(self.byte_len)
            .ok_or(RuntimeContractError::GpuAddressOverflow)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedShaderBinding {
    pub set: u16,
    pub binding: u16,
    pub kind: ResourceKind,
    pub access: ResourceAccess,
    pub allocation: GpuAllocationIdentity,
    pub byte_offset: u64,
    pub byte_len: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GpuWorkKind {
    Draw,
    Dispatch,
    Transfer,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedGpuSubmission {
    /// Monotonic nonzero serial reserved by SubmissionTracker before queue submit.
    pub serial: u64,
    pub frame_sequence: u64,
    pub kind: GpuWorkKind,
    pub command_count: u32,
    /// Generation-safe IDs pinned until the submission completion watermark.
    pub resource_ids: Vec<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeContractError {
    InvalidAbiVersion,
    InvalidIrVersion,
    InvalidBackendRevision,
    InvalidSourceDigest,
    InvalidEntryPoint,
    InvalidSpirvVersion(u32),
    InvalidSpirv,
    TooManyDescriptors,
    DuplicateDescriptor { set: u16, binding: u16 },
    InvalidDescriptorAccess { set: u16, binding: u16 },
    InvalidDeviceFingerprint,
    InvalidAllocationIdentity,
    GpuAddressOverflow,
    MissingResolvedBinding { set: u16, binding: u16 },
    UnexpectedResolvedBinding { set: u16, binding: u16 },
    DuplicateResolvedBinding { set: u16, binding: u16 },
    DescriptorKindMismatch { set: u16, binding: u16 },
    DescriptorAccessMismatch { set: u16, binding: u16 },
    EmptyBindingRange { set: u16, binding: u16 },
    BindingRangeOverflow { set: u16, binding: u16 },
    BindingRangeOutOfBounds { set: u16, binding: u16 },
    InvalidSubmissionSerial,
    EmptySubmission,
    TooManySubmissionResources,
    InvalidSubmissionResource,
    DuplicateSubmissionResource,
}

impl ShaderArtifactContract {
    pub fn validate(&self) -> Result<(), RuntimeContractError> {
        if self.abi_version != SHADER_ARTIFACT_ABI_VERSION {
            return Err(RuntimeContractError::InvalidAbiVersion);
        }
        if self.ir_version == 0 {
            return Err(RuntimeContractError::InvalidIrVersion);
        }
        if self.backend_revision == 0 {
            return Err(RuntimeContractError::InvalidBackendRevision);
        }
        if self.source_digest.iter().all(|byte| *byte == 0) {
            return Err(RuntimeContractError::InvalidSourceDigest);
        }
        let entry = self.entry_point.as_bytes();
        if entry.is_empty()
            || entry.len() > MAX_SHADER_ENTRY_POINT_BYTES
            || !entry.iter().all(|byte| byte.is_ascii_graphic())
        {
            return Err(RuntimeContractError::InvalidEntryPoint);
        }
        self.spirv
            .validate()
            .map_err(|_| RuntimeContractError::InvalidSpirv)?;
        let spirv_version = self.spirv.words().get(1).copied().unwrap_or(0);
        if spirv_version != SHADER_ARTIFACT_SPIRV_VERSION_1_3 {
            return Err(RuntimeContractError::InvalidSpirvVersion(spirv_version));
        }
        if self.descriptors.len() > MAX_SHADER_DESCRIPTOR_BINDINGS {
            return Err(RuntimeContractError::TooManyDescriptors);
        }

        let mut slots = BTreeSet::new();
        for descriptor in &self.descriptors {
            if !slots.insert((descriptor.set, descriptor.binding)) {
                return Err(RuntimeContractError::DuplicateDescriptor {
                    set: descriptor.set,
                    binding: descriptor.binding,
                });
            }
            if descriptor.kind != ResourceKind::StorageBuffer
                && descriptor.access != ResourceAccess::ReadOnly
            {
                return Err(RuntimeContractError::InvalidDescriptorAccess {
                    set: descriptor.set,
                    binding: descriptor.binding,
                });
            }
        }
        Ok(())
    }

    pub fn cache_key(
        &self,
        device: VulkanDeviceFingerprint,
    ) -> Result<ShaderCacheKey, RuntimeContractError> {
        self.validate()?;
        if device.vendor_id == 0 || device.device_id == 0 || device.api_version == 0 {
            return Err(RuntimeContractError::InvalidDeviceFingerprint);
        }
        Ok(ShaderCacheKey {
            source_digest: self.source_digest,
            stage: self.stage,
            ir_version: self.ir_version,
            backend_revision: self.backend_revision,
            spirv_version: self.spirv.words()[1],
            required_features: self.required_features,
            device,
        })
    }

    /// Requires a one-to-one match between reflected shader descriptors and
    /// resolved guest GPU allocations. Every byte range is bounds-checked.
    pub fn validate_resolved_bindings(
        &self,
        resolved: &[ResolvedShaderBinding],
    ) -> Result<(), RuntimeContractError> {
        self.validate()?;
        if resolved.len() != self.descriptors.len() {
            if let Some(missing) = self.descriptors.iter().find(|expected| {
                !resolved.iter().any(|actual| {
                    actual.set == expected.set && actual.binding == expected.binding
                })
            }) {
                return Err(RuntimeContractError::MissingResolvedBinding {
                    set: missing.set,
                    binding: missing.binding,
                });
            }
            if let Some(extra) = resolved.iter().find(|actual| {
                !self.descriptors.iter().any(|expected| {
                    expected.set == actual.set && expected.binding == actual.binding
                })
            }) {
                return Err(RuntimeContractError::UnexpectedResolvedBinding {
                    set: extra.set,
                    binding: extra.binding,
                });
            }
        }

        let mut seen = BTreeSet::new();
        for actual in resolved {
            if !seen.insert((actual.set, actual.binding)) {
                return Err(RuntimeContractError::DuplicateResolvedBinding {
                    set: actual.set,
                    binding: actual.binding,
                });
            }
            let expected = self
                .descriptors
                .iter()
                .find(|expected| {
                    expected.set == actual.set && expected.binding == actual.binding
                })
                .ok_or(RuntimeContractError::UnexpectedResolvedBinding {
                    set: actual.set,
                    binding: actual.binding,
                })?;
            if actual.kind != expected.kind {
                return Err(RuntimeContractError::DescriptorKindMismatch {
                    set: actual.set,
                    binding: actual.binding,
                });
            }
            if actual.access != expected.access
                || !actual.allocation.access.permits(expected.access)
            {
                return Err(RuntimeContractError::DescriptorAccessMismatch {
                    set: actual.set,
                    binding: actual.binding,
                });
            }
            actual
                .allocation
                .validate()
                .map_err(|_| RuntimeContractError::InvalidAllocationIdentity)?;
            if actual.byte_len == 0 {
                return Err(RuntimeContractError::EmptyBindingRange {
                    set: actual.set,
                    binding: actual.binding,
                });
            }
            let end = actual.byte_offset.checked_add(actual.byte_len).ok_or(
                RuntimeContractError::BindingRangeOverflow {
                    set: actual.set,
                    binding: actual.binding,
                },
            )?;
            if end > actual.allocation.byte_len {
                return Err(RuntimeContractError::BindingRangeOutOfBounds {
                    set: actual.set,
                    binding: actual.binding,
                });
            }
            actual
                .allocation
                .gpu_virtual_address
                .checked_add(end)
                .ok_or(RuntimeContractError::GpuAddressOverflow)?;
        }

        for expected in &self.descriptors {
            if !seen.contains(&(expected.set, expected.binding)) {
                return Err(RuntimeContractError::MissingResolvedBinding {
                    set: expected.set,
                    binding: expected.binding,
                });
            }
        }
        Ok(())
    }
}

impl PreparedGpuSubmission {
    pub fn validate(&self) -> Result<(), RuntimeContractError> {
        if self.serial == 0 {
            return Err(RuntimeContractError::InvalidSubmissionSerial);
        }
        if self.command_count == 0 {
            return Err(RuntimeContractError::EmptySubmission);
        }
        if self.resource_ids.len() > MAX_SUBMISSION_RESOURCES {
            return Err(RuntimeContractError::TooManySubmissionResources);
        }
        let mut unique = BTreeSet::new();
        for resource_id in &self.resource_ids {
            if *resource_id == 0 {
                return Err(RuntimeContractError::InvalidSubmissionResource);
            }
            if !unique.insert(*resource_id) {
                return Err(RuntimeContractError::DuplicateSubmissionResource);
            }
        }
        Ok(())
    }
}

pub const fn abi_self_check() -> bool {
    SHADER_ARTIFACT_ABI_VERSION == 1
        && SHADER_ARTIFACT_SPIRV_VERSION_1_3 == 0x0001_0300
        && core::mem::size_of::<ResourceAccess>() == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_shader_spirv::emit_sm53_fadd_spirv;
    use crate::maxwell_sm53_fadd::{
        lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions,
    };

    fn artifact() -> ShaderArtifactContract {
        let words = [
            0xaaaa_0000_0000_0000u64,
            0x5c58_0000_0020_0003u64,
        ];
        let bytes = words
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect::<Vec<_>>();
        let ir = lower_sm53_fadd_compute_program(
            &bytes,
            MaxwellSm53FAddOptions::default(),
        )
        .unwrap();
        let spirv = emit_sm53_fadd_spirv(&ir).unwrap();
        ShaderArtifactContract {
            abi_version: SHADER_ARTIFACT_ABI_VERSION,
            ir_version: 1,
            backend_revision: 1,
            stage: ShaderStage::Compute,
            entry_point: "main".to_owned(),
            source_digest: [0x5A; 32],
            required_features: 0,
            descriptors: vec![
                ShaderDescriptorContract {
                    set: 0,
                    binding: 0,
                    kind: ResourceKind::StorageBuffer,
                    access: ResourceAccess::ReadWrite,
                },
                ShaderDescriptorContract {
                    set: 0,
                    binding: 1,
                    kind: ResourceKind::StorageBuffer,
                    access: ResourceAccess::ReadOnly,
                },
                ShaderDescriptorContract {
                    set: 0,
                    binding: 2,
                    kind: ResourceKind::StorageBuffer,
                    access: ResourceAccess::ReadOnly,
                },
            ],
            spirv,
        }
    }

    fn resolved(set: u16, binding: u16, access: ResourceAccess) -> ResolvedShaderBinding {
        ResolvedShaderBinding {
            set,
            binding,
            kind: ResourceKind::StorageBuffer,
            access,
            allocation: GpuAllocationIdentity {
                resource_id: u64::from(binding) + 1,
                gpu_virtual_address: 0x10_0000 + u64::from(binding) * 0x1000,
                byte_len: 0x1000,
                generation: 1,
                access,
            },
            byte_offset: 0,
            byte_len: 0x100,
        }
    }

    #[test]
    fn validates_artifact_and_its_descriptor_contract() {
        assert_eq!(artifact().validate(), Ok(()));
    }

    #[test]
    fn rejects_duplicate_descriptor_slots() {
        let mut value = artifact();
        value.descriptors.push(value.descriptors[0]);
        assert_eq!(
            value.validate(),
            Err(RuntimeContractError::DuplicateDescriptor { set: 0, binding: 0 })
        );
    }

    #[test]
    fn resolved_guest_allocations_must_match_every_descriptor() {
        let value = artifact();
        let bindings = [
            resolved(0, 0, ResourceAccess::ReadWrite),
            resolved(0, 1, ResourceAccess::ReadOnly),
            resolved(0, 2, ResourceAccess::ReadOnly),
        ];
        assert_eq!(value.validate_resolved_bindings(&bindings), Ok(()));
        assert_eq!(
            value.validate_resolved_bindings(&bindings[..2]),
            Err(RuntimeContractError::MissingResolvedBinding { set: 0, binding: 2 })
        );
    }

    #[test]
    fn rejects_unexpected_duplicate_and_wrong_kind_bindings() {
        let value = artifact();
        let mut unexpected = [
            resolved(0, 0, ResourceAccess::ReadWrite),
            resolved(0, 1, ResourceAccess::ReadOnly),
            resolved(0, 2, ResourceAccess::ReadOnly),
        ];
        unexpected[2].binding = 3;
        assert_eq!(
            value.validate_resolved_bindings(&unexpected),
            Err(RuntimeContractError::UnexpectedResolvedBinding { set: 0, binding: 3 })
        );

        let duplicate = [
            resolved(0, 0, ResourceAccess::ReadWrite),
            resolved(0, 1, ResourceAccess::ReadOnly),
            resolved(0, 1, ResourceAccess::ReadOnly),
        ];
        assert!(matches!(
            value.validate_resolved_bindings(&duplicate),
            Err(RuntimeContractError::DuplicateResolvedBinding { .. })
        ));

        let mut wrong_kind = [
            resolved(0, 0, ResourceAccess::ReadWrite),
            resolved(0, 1, ResourceAccess::ReadOnly),
            resolved(0, 2, ResourceAccess::ReadOnly),
        ];
        wrong_kind[1].kind = ResourceKind::UniformBuffer;
        assert_eq!(
            value.validate_resolved_bindings(&wrong_kind),
            Err(RuntimeContractError::DescriptorKindMismatch { set: 0, binding: 1 })
        );
    }

    #[test]
    fn rejects_out_of_bounds_and_stale_gpu_allocations() {
        let value = artifact();
        let mut bindings = [
            resolved(0, 0, ResourceAccess::ReadWrite),
            resolved(0, 1, ResourceAccess::ReadOnly),
            resolved(0, 2, ResourceAccess::ReadOnly),
        ];
        bindings[1].byte_offset = 0xFF0;
        assert_eq!(
            value.validate_resolved_bindings(&bindings),
            Err(RuntimeContractError::BindingRangeOutOfBounds { set: 0, binding: 1 })
        );

        bindings[1] = resolved(0, 1, ResourceAccess::ReadOnly);
        bindings[1].allocation.generation = 0;
        assert_eq!(
            value.validate_resolved_bindings(&bindings),
            Err(RuntimeContractError::InvalidAllocationIdentity)
        );
    }

    #[test]
    fn cache_identity_includes_the_actual_vulkan_driver_profile() {
        let value = artifact();
        let first = VulkanDeviceFingerprint {
            vendor_id: 0x5143,
            device_id: 0x810,
            driver_version: 1,
            pipeline_cache_uuid: [1; 16],
            api_version: 0x0040_3000,
        };
        let mut second = first;
        second.driver_version = 2;
        assert_ne!(value.cache_key(first).unwrap(), value.cache_key(second).unwrap());
    }

    #[test]
    fn prepared_submission_rejects_bad_serial_and_duplicate_resources() {
        let mut submission = PreparedGpuSubmission {
            serial: 1,
            frame_sequence: 7,
            kind: GpuWorkKind::Dispatch,
            command_count: 1,
            resource_ids: vec![10, 11],
        };
        assert_eq!(submission.validate(), Ok(()));
        submission.serial = 0;
        assert_eq!(
            submission.validate(),
            Err(RuntimeContractError::InvalidSubmissionSerial)
        );
        submission.serial = 2;
        submission.resource_ids = vec![10, 10];
        assert_eq!(
            submission.validate(),
            Err(RuntimeContractError::DuplicateSubmissionResource)
        );
    }

    #[test]
    fn resource_access_is_not_escalated_by_a_binding() {
        let value = artifact();
        let mut bindings = [
            resolved(0, 0, ResourceAccess::ReadWrite),
            resolved(0, 1, ResourceAccess::ReadOnly),
            resolved(0, 2, ResourceAccess::ReadOnly),
        ];
        bindings[1].access = ResourceAccess::ReadWrite;
        bindings[1].allocation.access = ResourceAccess::ReadOnly;
        assert_eq!(
            value.validate_resolved_bindings(&bindings),
            Err(RuntimeContractError::DescriptorAccessMismatch { set: 0, binding: 1 })
        );
    }

    #[test]
    fn reports_a_stable_contract_abi() {
        assert!(abi_self_check());
    }
}
