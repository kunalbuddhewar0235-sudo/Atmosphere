//! Fail-closed planning of guest Maxwell constant-buffer descriptor ranges.
//!
//! This stage translates draw-time B197 bind-group snapshots into exact GPU-VA
//! ranges for shader banks. It deliberately does not read guest memory, create
//! Vulkan descriptors, or enable descriptor execution.

use crate::maxwell_command_processor::MaxwellConstantBufferDescriptorSnapshot;
use std::collections::BTreeMap;

const MAX_GUEST_GPU_VA: u64 = (1u64 << 40) - 1;
const MAX_SHADER_CBUF_SLOT: u8 = 31;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GuestConstantBufferDescriptorError {
    MissingBinding(u8),
    DuplicateBinding(u8),
    InvalidSelector(u8),
    SelectorRangeOverflow(u8),
    SelectorRangeTooSmall { binding: u8, provided: u32, required: u64 },
    InvalidShaderSlot(u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GuestConstantBufferDescriptorRange {
    /// Shader-visible constant-buffer bank selected by B197 bits 8:4.
    pub(crate) binding: u8,
    /// B197 method-group index that supplied this descriptor.
    pub(crate) source_group: u8,
    pub(crate) gpu_address: u64,
    pub(crate) byte_len: u32,
}

/// Resolve each shader-required bank to exactly one enabled, complete B197
/// descriptor snapshot. Group index and shader slot are kept distinct.
///
/// An absent, ambiguous, incomplete, or undersized descriptor is rejected.
/// This function does not infer guest banks from stage order and does not
/// cross a guest GPU-memory mapping boundary.
pub(crate) fn plan_guest_constant_buffer_descriptor_ranges(
    groups: &[MaxwellConstantBufferDescriptorSnapshot; 5],
    required: &BTreeMap<u8, u64>,
) -> Result<Vec<GuestConstantBufferDescriptorRange>, GuestConstantBufferDescriptorError> {
    let mut ranges = Vec::with_capacity(required.len());

    for (&binding, &required_bytes) in required {
        if binding > MAX_SHADER_CBUF_SLOT {
            return Err(GuestConstantBufferDescriptorError::InvalidShaderSlot(binding));
        }

        let mut matched: Option<GuestConstantBufferDescriptorRange> = None;
        for (group_index, snapshot) in groups.iter().enumerate() {
            // 'valid' records a register write; bit zero is the enable bit.
            if !snapshot.valid || (snapshot.raw_config & 1) == 0 {
                continue;
            }

            let shader_slot = ((snapshot.raw_config >> 4) & 0x1f) as u8;
            if shader_slot != binding {
                continue;
            }
            if matched.is_some() {
                return Err(GuestConstantBufferDescriptorError::DuplicateBinding(binding));
            }

            if !snapshot.selector_address_upper_valid
                || !snapshot.selector_address_lower_valid
                || !snapshot.selector_size_valid
                || snapshot.selector_address == 0
                || snapshot.selector_size == 0
            {
                return Err(GuestConstantBufferDescriptorError::InvalidSelector(binding));
            }

            let last_byte = snapshot.selector_address
                .checked_add(u64::from(snapshot.selector_size) - 1)
                .ok_or(GuestConstantBufferDescriptorError::SelectorRangeOverflow(binding))?;
            if last_byte > MAX_GUEST_GPU_VA {
                return Err(GuestConstantBufferDescriptorError::SelectorRangeOverflow(binding));
            }
            if u64::from(snapshot.selector_size) < required_bytes {
                return Err(GuestConstantBufferDescriptorError::SelectorRangeTooSmall {
                    binding,
                    provided: snapshot.selector_size,
                    required: required_bytes,
                });
            }

            matched = Some(GuestConstantBufferDescriptorRange {
                binding,
                source_group: group_index as u8,
                gpu_address: snapshot.selector_address,
                byte_len: snapshot.selector_size,
            });
        }

        ranges.push(matched.ok_or(GuestConstantBufferDescriptorError::MissingBinding(binding))?);
    }

    Ok(ranges)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_command_processor::MaxwellConstantBufferDescriptorSnapshot;

    fn descriptor(group: u8, binding: u8, address: u64, size: u32) -> MaxwellConstantBufferDescriptorSnapshot {
        let _ = group;
        MaxwellConstantBufferDescriptorSnapshot {
            raw_config: 1 | (u32::from(binding) << 4),
            valid: true,
            selector_address: address,
            selector_size: size,
            selector_address_upper_valid: true,
            selector_address_lower_valid: true,
            selector_size_valid: true,
        }
    }

    fn required(binding: u8, bytes: u64) -> BTreeMap<u8, u64> {
        BTreeMap::from([(binding, bytes)])
    }

    #[test]
    fn resolves_shader_slot_without_conflating_group_index() {
        let mut groups = [MaxwellConstantBufferDescriptorSnapshot::default(); 5];
        groups[3] = descriptor(3, 17, 0x1_0000_2000, 128);
        let result = plan_guest_constant_buffer_descriptor_ranges(&groups, &required(17, 80)).unwrap();
        assert_eq!(result, vec![GuestConstantBufferDescriptorRange {
            binding: 17, source_group: 3, gpu_address: 0x1_0000_2000, byte_len: 128,
        }]);
    }

    #[test]
    fn rejects_missing_disabled_duplicate_and_incomplete_descriptors() {
        let empty = [MaxwellConstantBufferDescriptorSnapshot::default(); 5];
        assert_eq!(
            plan_guest_constant_buffer_descriptor_ranges(&empty, &required(2, 16)),
            Err(GuestConstantBufferDescriptorError::MissingBinding(2)),
        );

        let mut disabled = empty;
        disabled[0] = descriptor(0, 2, 0x2000, 64);
        disabled[0].raw_config &= !1;
        assert_eq!(
            plan_guest_constant_buffer_descriptor_ranges(&disabled, &required(2, 16)),
            Err(GuestConstantBufferDescriptorError::MissingBinding(2)),
        );

        let mut duplicate = empty;
        duplicate[0] = descriptor(0, 2, 0x2000, 64);
        duplicate[1] = descriptor(1, 2, 0x3000, 64);
        assert_eq!(
            plan_guest_constant_buffer_descriptor_ranges(&duplicate, &required(2, 16)),
            Err(GuestConstantBufferDescriptorError::DuplicateBinding(2)),
        );

        let mut incomplete = empty;
        incomplete[4] = descriptor(4, 2, 0x2000, 64);
        incomplete[4].selector_address_lower_valid = false;
        assert_eq!(
            plan_guest_constant_buffer_descriptor_ranges(&incomplete, &required(2, 16)),
            Err(GuestConstantBufferDescriptorError::InvalidSelector(2)),
        );
    }

    #[test]
    fn rejects_short_and_overflowing_ranges() {
        let mut groups = [MaxwellConstantBufferDescriptorSnapshot::default(); 5];
        groups[0] = descriptor(0, 4, 0x2000, 32);
        assert_eq!(
            plan_guest_constant_buffer_descriptor_ranges(&groups, &required(4, 33)),
            Err(GuestConstantBufferDescriptorError::SelectorRangeTooSmall {
                binding: 4, provided: 32, required: 33,
            }),
        );

        groups[0] = descriptor(0, 4, MAX_GUEST_GPU_VA - 7, 16);
        assert_eq!(
            plan_guest_constant_buffer_descriptor_ranges(&groups, &required(4, 8)),
            Err(GuestConstantBufferDescriptorError::SelectorRangeOverflow(4)),
        );
    }
}
