//! Bounded Rust NPDM parsing and ACID authentication.
//!
//! The structural parser extracts thread affinity and validates every supported
//! ACI0 Kernel Access Control descriptor against the signed ACID restrictions.
//! The retail authenticator verifies the ACID RSA-2048/PSS/SHA-256 signature,
//! production flag, signed FAC/SAC/KAC extents, and ACI0 program-ID authorization.
//!
//! The returned AuthenticatedNpdmMetadata is an opaque capability: its fields
//! are private and the only production constructor is authenticate_retail_npdm.
//! It authenticates ACID metadata only. It does not authenticate the containing
//! NCA or ticket. FAC/SAC semantic intersection and Horizon process creation
//! remain separate phases.

use crate::sha256;

const NPDM_HEADER_SIZE: usize = 0x80;
const ACI_HEADER_SIZE: usize = 0x40;
const ACID_HEADER_SIZE: usize = 0x240;
const MAXIMUM_NPDM_SIZE: usize = 0x8000;
const RSA2048_BYTES: usize = 256;
const SHA256_BYTES: usize = 32;
const KERNEL_FLAGS_TAG: u32 = 0x7;
const MAXIMUM_KAC_WORDS: usize = MAXIMUM_NPDM_SIZE / 4;
const CAPABILITY_EMPTY_ID: u32 = 32;
const MAP_RANGE_SIZE_LIMIT: u32 = 0x10_0000;
const VIRTUAL_CORE_COUNT: u32 = 4;
const HIGHEST_USER_PRIORITY: i32 = 4;
const LOWEST_THREAD_PRIORITY: i32 = 63;
const MAXIMUM_RETAIL_KEY_GENERATION: u32 = 1;
const PRODUCTION_FLAG: u32 = 1;

const RETAIL_ROOT_GENERATION_0_HEX: &str = "ddc8ddf24e6df0ca9ec75dc77badfe7d238969b6f206a20288e15591abcb4d502efc9d9476d64cd8ff10fa5e930ab457ac51c71666f41a54c2c5043d1bfe30208aac6f6ff5c7b668b8c9406b42ad1121e78be9750186e4489b0a0af87fe887f28201e6a30fe466ae833f4e9f5e0130a400b99aae5f03cc1860e5ef3b5e1516fe1c8278b52f477c0666885d35a2672010e76c4368d3e45a682a5ae26d73b031531c200944f51a9d22be12a17711e2a1cd409aa28b609befa0d34863a2f8a32c0856522e6019675aa79fdc3f3f692b316ab7884a148480333c9d44b73f4ce175ea37eae81e7c77b7c61aa2f09f1061cd7b5b324c37efb17168530aed517d3522fd";
const RETAIL_ROOT_GENERATION_1_HEX: &str = "e7aa25c801a5146b01603ed9965abf90aca7fd9b5bbd8a26b0cb20289a7212f52065b3b984581f27bc7ca2c99e1895cfc2732e748c66e59e792bb8070cb04e8eab852142c4c56d889cdb15953f80db7a9a7d4156251718424d8caca57bdb425d5935455d8a02b570c0723546d01d60014acc1c46d3d63552d6e1f83b5deaddb8fe7d50cb3523678bb6e474d260fcfd43bf910881c54f5d169ac49ac6f6f3e1f65c07aa716c13a4b1b366bf904c3da2c40bb83d7a8c19faff6bb91f02ccb6d30c7d191f47f9c74001fa46ea0bd402e03d309a1a0feaa76655f7cb28e2bb99e483c34303eedc1f0223ddd12d39a4657503ef379c06d6faa115f0db1747264f4903";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NpdmError {
    InvalidImageSize,
    InvalidMetaMagic,
    SectionOutOfBounds,
    SectionsOverlap,
    InvalidAciAcidMagic,
    InvalidKacLayout,
    MissingKernelFlags,
    DuplicateKernelFlags,
    InvalidKernelFlags,
    AciKernelFlagsExceedAcid,
    InvalidDefaultCpu,
    InvalidMainThreadPriority,
    AllocationFailure,
    InvalidTrustAnchor,
    UnsupportedKeyGeneration,
    SignatureKeyGenerationMismatch,
    AcidSignedExtentInvalid,
    AcidKernelFlagsNotSigned,
    AcidAccessControlNotSigned,
    InvalidAccessControlRegion,
    InvalidKernelCapability,
    UnauthorizedKernelCapability,
    MalformedKernelCapabilityPair,
    NonProductionAcid,
    ProgramIdOutsideAcidRange,
    SignatureVerificationFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NpdmThreadAffinity {
    core_mask: u32,
    default_core_id: u8,
    minimum_thread_priority: u8,
    maximum_thread_priority: u8,
    main_thread_priority: u8,
}

impl NpdmThreadAffinity {
    pub fn core_mask(&self) -> u32 {
        self.core_mask
    }

    pub fn default_core_id(&self) -> u8 {
        self.default_core_id
    }

    pub fn minimum_thread_priority(&self) -> u8 {
        self.minimum_thread_priority
    }

    pub fn maximum_thread_priority(&self) -> u8 {
        self.maximum_thread_priority
    }

    pub fn main_thread_priority(&self) -> u8 {
        self.main_thread_priority
    }
}

/// Opaque result proving that a supported retail ACID signature and the
/// relevant signed authorization checks passed. It cannot be fabricated by
/// constructing raw affinity fields outside this module.
pub struct AuthenticatedNpdmMetadata {
    thread_affinity: NpdmThreadAffinity,
    program_id: u64,
    signature_key_generation: u32,
    kernel_capabilities: Vec<u32>,
}

impl AuthenticatedNpdmMetadata {
    pub fn thread_affinity(&self) -> &NpdmThreadAffinity {
        &self.thread_affinity
    }

    pub fn program_id(&self) -> u64 {
        self.program_id
    }

    pub fn signature_key_generation(&self) -> u32 {
        self.signature_key_generation
    }

    /// Returns the ACI0 KAC words after validation against the signed ACID KAC
    /// restrictions. The slice is read-only and belongs to this opaque,
    /// authenticator-created policy object.
    pub fn kernel_capabilities(&self) -> &[u32] {
        &self.kernel_capabilities
    }
}

#[derive(Clone, Copy)]
struct CorePriorityRange {
    minimum_priority: u8,
    maximum_priority: u8,
    minimum_core: u8,
    maximum_core: u8,
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes(slice.try_into().ok()?))
}

fn contains_range(
    parent_size: usize,
    offset: u32,
    size: u32,
    minimum_offset: usize,
    minimum_size: usize,
) -> bool {
    let Ok(start) = usize::try_from(offset) else {
        return false;
    };
    let Ok(length) = usize::try_from(size) else {
        return false;
    };
    start >= minimum_offset
        && length >= minimum_size
        && start <= parent_size
        && length <= parent_size - start
}

fn decode_kernel_flags(
    section: &[u8],
    header_size: usize,
    offset_field: usize,
    size_field: usize,
) -> Result<CorePriorityRange, NpdmError> {
    if section.len() < header_size {
        return Err(NpdmError::InvalidKacLayout);
    }
    let offset = read_u32(section, offset_field).ok_or(NpdmError::InvalidKacLayout)?;
    let size = read_u32(section, size_field).ok_or(NpdmError::InvalidKacLayout)?;
    if size == 0
        || size % core::mem::size_of::<u32>() as u32 != 0
        || !contains_range(
            section.len(),
            offset,
            size,
            header_size,
            core::mem::size_of::<u32>(),
        )
    {
        return Err(NpdmError::InvalidKacLayout);
    }

    let start = usize::try_from(offset).map_err(|_| NpdmError::InvalidKacLayout)?;
    let count = usize::try_from(size / 4).map_err(|_| NpdmError::InvalidKacLayout)?;
    let mut found = None;

    for index in 0..count {
        let position = start
            .checked_add(index.checked_mul(4).ok_or(NpdmError::InvalidKacLayout)?)
            .ok_or(NpdmError::InvalidKacLayout)?;
        let capability = read_u32(section, position).ok_or(NpdmError::InvalidKacLayout)?;
        if capability & 0x0f != KERNEL_FLAGS_TAG {
            continue;
        }
        if found.is_some() {
            return Err(NpdmError::DuplicateKernelFlags);
        }

        found = Some(CorePriorityRange {
            maximum_priority: ((capability >> 4) & 0x3f) as u8,
            minimum_priority: ((capability >> 10) & 0x3f) as u8,
            minimum_core: ((capability >> 16) & 0xff) as u8,
            maximum_core: ((capability >> 24) & 0xff) as u8,
        });
    }

    let range = found.ok_or(NpdmError::MissingKernelFlags)?;
    if u32::from(range.minimum_core) > u32::from(range.maximum_core)
        || u32::from(range.maximum_core) >= VIRTUAL_CORE_COUNT
        || i32::from(range.minimum_priority) < HIGHEST_USER_PRIORITY
        || range.minimum_priority > range.maximum_priority
        || i32::from(range.maximum_priority) > LOWEST_THREAD_PRIORITY
    {
        return Err(NpdmError::InvalidKernelFlags);
    }
    Ok(range)
}


fn capability_id(value: u32) -> u32 {
    let inverse = !value;
    if inverse == 0 {
        CAPABILITY_EMPTY_ID
    } else {
        inverse.trailing_zeros()
    }
}

fn parse_kac_words(
    section: &[u8],
    header_size: usize,
    offset_field: usize,
    size_field: usize,
) -> Result<Vec<u32>, NpdmError> {
    if section.len() < header_size {
        return Err(NpdmError::InvalidKacLayout);
    }

    let offset = read_u32(section, offset_field).ok_or(NpdmError::InvalidKacLayout)?;
    let size = read_u32(section, size_field).ok_or(NpdmError::InvalidKacLayout)?;
    if size == 0 || size % 4 != 0 || offset % 4 != 0 {
        return Err(NpdmError::InvalidKacLayout);
    }

    let start = usize::try_from(offset).map_err(|_| NpdmError::InvalidKacLayout)?;
    let length = usize::try_from(size).map_err(|_| NpdmError::InvalidKacLayout)?;
    let end = start.checked_add(length).ok_or(NpdmError::InvalidKacLayout)?;
    let count = length / 4;
    if start < header_size || end > section.len() || count > MAXIMUM_KAC_WORDS {
        return Err(NpdmError::InvalidKacLayout);
    }

    let mut words = Vec::new();
    words
        .try_reserve_exact(count)
        .map_err(|_| NpdmError::AllocationFailure)?;
    for index in 0..count {
        let offset = start
            .checked_add(index.checked_mul(4).ok_or(NpdmError::InvalidKacLayout)?)
            .ok_or(NpdmError::InvalidKacLayout)?;
        words.push(read_u32(section, offset).ok_or(NpdmError::InvalidKacLayout)?);
    }
    Ok(words)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AccessControlRegion {
    start: usize,
    end: usize,
}

fn optional_access_control_region(
    section: &[u8],
    header_size: usize,
    offset_field: usize,
    size_field: usize,
) -> Result<Option<AccessControlRegion>, NpdmError> {
    let offset = read_u32(section, offset_field).ok_or(NpdmError::InvalidAccessControlRegion)?;
    let size = read_u32(section, size_field).ok_or(NpdmError::InvalidAccessControlRegion)?;
    if size == 0 {
        if offset == 0 {
            return Ok(None);
        }
        let start = usize::try_from(offset).map_err(|_| NpdmError::InvalidAccessControlRegion)?;
        if start < header_size || start > section.len() {
            return Err(NpdmError::InvalidAccessControlRegion);
        }
        return Ok(Some(AccessControlRegion { start, end: start }));
    }

    let start = usize::try_from(offset).map_err(|_| NpdmError::InvalidAccessControlRegion)?;
    let length = usize::try_from(size).map_err(|_| NpdmError::InvalidAccessControlRegion)?;
    let end = start.checked_add(length).ok_or(NpdmError::InvalidAccessControlRegion)?;
    if start < header_size || end > section.len() {
        return Err(NpdmError::InvalidAccessControlRegion);
    }
    Ok(Some(AccessControlRegion { start, end }))
}

fn validate_access_control_regions(
    section: &[u8],
    header_size: usize,
    fields: &[(usize, usize)],
) -> Result<Vec<AccessControlRegion>, NpdmError> {
    let mut regions = Vec::new();
    regions
        .try_reserve_exact(fields.len())
        .map_err(|_| NpdmError::AllocationFailure)?;
    for (offset_field, size_field) in fields {
        if let Some(region) = optional_access_control_region(
            section,
            header_size,
            *offset_field,
            *size_field,
        )? {
            if region.start != region.end {
                for prior in &regions {
                    if prior.start != prior.end
                        && region.start < prior.end
                        && prior.start < region.end
                    {
                        return Err(NpdmError::InvalidAccessControlRegion);
                    }
                }
            }
            regions.push(region);
        }
    }
    Ok(regions)
}

fn validate_restriction_kac_layout(restrictions: &[u32]) -> Result<(), NpdmError> {
    let mut index = 0usize;
    while index < restrictions.len() {
        match capability_id(restrictions[index]) {
            CAPABILITY_EMPTY_ID | 3 | 4 | 7 | 10 | 11 | 13 | 14 | 15 | 16 => {}
            6 => {
                let next = *restrictions
                    .get(index + 1)
                    .ok_or(NpdmError::MalformedKernelCapabilityPair)?;
                if capability_id(next) != 6 {
                    return Err(NpdmError::MalformedKernelCapabilityPair);
                }
                index += 1;
            }
            _ => return Err(NpdmError::InvalidKernelCapability),
        }
        index += 1;
    }
    Ok(())
}

fn map_range_is_restricted(
    requested_start: u32,
    requested_size: u32,
    requested_flag0: u32,
    requested_flag1: u32,
    restrictions: &[u32],
) -> bool {
    let Some(requested_end) = requested_start.checked_add(requested_size) else {
        return false;
    };
    if requested_size == 0 || requested_size >= MAP_RANGE_SIZE_LIMIT {
        return false;
    }

    let mut index = 0usize;
    while index < restrictions.len() {
        if capability_id(restrictions[index]) == 6 {
            let Some(next) = restrictions.get(index + 1).copied() else {
                return false;
            };
            if capability_id(next) != 6 {
                return false;
            }

            let allowed_start = (restrictions[index] >> 7) & 0x00ff_ffff;
            let allowed_size = (next >> 7) & 0x00ff_ffff;
            let allowed_flag0 = restrictions[index] >> 31;
            let allowed_flag1 = next >> 31;
            if allowed_size < MAP_RANGE_SIZE_LIMIT
                && allowed_flag0 == requested_flag0
                && allowed_flag1 == requested_flag1
            {
                if let Some(allowed_end) = allowed_start.checked_add(allowed_size) {
                    if allowed_start <= requested_start
                        && requested_start <= allowed_end
                        && requested_end <= allowed_end
                    {
                        return true;
                    }
                }
            }
            index += 2;
        } else {
            index += 1;
        }
    }
    false
}

fn validate_process_kac(
    process: &[u32],
    restrictions: &[u32],
) -> Result<(), NpdmError> {
    validate_restriction_kac_layout(restrictions)?;
    let mut index = 0usize;
    let mut single_use_seen = 0u32;
    let mut syscall_indices = 0u8;

    while index < process.len() {
        let word = process[index];
        let id = capability_id(word);
        match id {
            CAPABILITY_EMPTY_ID => {}
            3 => {
                let bit = 1u32 << 3;
                if single_use_seen & bit != 0 {
                    return Err(NpdmError::DuplicateKernelFlags);
                }
                single_use_seen |= bit;
                let process_min_priority = (word >> 10) & 0x3f;
                let process_max_priority = (word >> 4) & 0x3f;
                let process_min_core = (word >> 16) & 0xff;
                let process_max_core = (word >> 24) & 0xff;
                let restriction = restrictions
                    .iter()
                    .find(|candidate| capability_id(**candidate) == 3)
                    .copied()
                    .ok_or(NpdmError::AciKernelFlagsExceedAcid)?;
                let restriction_min_priority = (restriction >> 10) & 0x3f;
                let restriction_max_priority = (restriction >> 4) & 0x3f;
                let restriction_min_core = (restriction >> 16) & 0xff;
                let restriction_max_core = (restriction >> 24) & 0xff;
                if process_min_priority < HIGHEST_USER_PRIORITY as u32
                    || process_min_priority > process_max_priority
                    || process_max_priority > LOWEST_THREAD_PRIORITY as u32
                    || process_min_core > process_max_core
                    || process_max_core >= VIRTUAL_CORE_COUNT
                    || process_min_priority < restriction_min_priority
                    || process_max_priority > restriction_max_priority
                    || process_min_core < restriction_min_core
                    || process_max_core > restriction_max_core
                {
                    return Err(NpdmError::AciKernelFlagsExceedAcid);
                }
            }
            4 => {
                let mask = (word >> 5) & 0x00ff_ffff;
                let slot = ((word >> 29) & 0x7) as u8;
                if syscall_indices & (1 << slot) != 0 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                syscall_indices |= 1 << slot;
                if !restrictions.iter().any(|candidate| {
                    capability_id(*candidate) == 4
                        && ((*candidate >> 5) & 0x00ff_ffff) == mask
                        && ((*candidate >> 29) & 0x7) as u8 == slot
                }) {
                    return Err(NpdmError::UnauthorizedKernelCapability);
                }
            }
            6 => {
                let next = *process
                    .get(index + 1)
                    .ok_or(NpdmError::MalformedKernelCapabilityPair)?;
                if capability_id(next) != 6 {
                    return Err(NpdmError::MalformedKernelCapabilityPair);
                }
                // The Switch target uses the 36-bit physical-address capability
                // layout, where bits 27..30 in the size word are reserved.
                if next & 0x7800_0000 != 0 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                let start = (word >> 7) & 0x00ff_ffff;
                let size = (next >> 7) & 0x00ff_ffff;
                let flag0 = word >> 31;
                let flag1 = next >> 31;
                if !map_range_is_restricted(start, size, flag0, flag1, restrictions) {
                    return Err(NpdmError::UnauthorizedKernelCapability);
                }
                index += 1;
            }
            7 => {
                if !restrictions.iter().any(|candidate| *candidate == word) {
                    return Err(NpdmError::UnauthorizedKernelCapability);
                }
            }
            10 => {
                let fields = [(11, 6), (18, 6), (25, 6)];
                for (region_shift, width) in fields {
                    let region = (word >> region_shift) & ((1u32 << width) - 1);
                    if region > 3 {
                        return Err(NpdmError::InvalidKernelCapability);
                    }
                    let read_only_shift = region_shift + width;
                    let read_only = ((word >> read_only_shift) & 1) != 0;
                    if region == 0 {
                        continue;
                    }
                    let matched = restrictions.iter().any(|candidate| {
                        if capability_id(*candidate) != 10 {
                            return false;
                        }
                        [(11u32, 17u32), (18, 24), (25, 31)].iter().any(
                            |(candidate_shift, candidate_ro_shift)| {
                                let candidate_region =
                                    (*candidate >> candidate_shift) & 0x3f;
                                let candidate_read_only =
                                    ((*candidate >> candidate_ro_shift) & 1) != 0;
                                candidate_region == region
                                    && (read_only || !candidate_read_only)
                            },
                        )
                    });
                    if !matched {
                        return Err(NpdmError::UnauthorizedKernelCapability);
                    }
                }
            }
            11 => {
                let requested = [((word >> 12) & 0x3ff), ((word >> 22) & 0x3ff)];
                for interrupt in requested {
                    let allowed = restrictions.iter().any(|candidate| {
                        if capability_id(*candidate) != 11 {
                            return false;
                        }
                        let first = (*candidate >> 12) & 0x3ff;
                        let second = (*candidate >> 22) & 0x3ff;
                        (first == 0x3ff && second == 0x3ff)
                            || first == interrupt
                            || second == interrupt
                    });
                    if !allowed {
                        return Err(NpdmError::UnauthorizedKernelCapability);
                    }
                }
            }
            13 | 14 => {
                if id == 13 && word >> 17 != 0 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                let bit = 1u32 << id;
                if single_use_seen & bit != 0 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                single_use_seen |= bit;
                if !restrictions.iter().any(|candidate| *candidate == word) {
                    return Err(NpdmError::UnauthorizedKernelCapability);
                }
            }
            15 => {
                if word >> 26 != 0 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                let bit = 1u32 << 15;
                if single_use_seen & bit != 0 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                single_use_seen |= bit;
                let requested_size = (word >> 16) & 0x3ff;
                let allowed = restrictions.iter().any(|candidate| {
                    capability_id(*candidate) == 15
                        && requested_size <= ((*candidate >> 16) & 0x3ff)
                });
                if !allowed {
                    return Err(NpdmError::UnauthorizedKernelCapability);
                }
            }
            16 => {
                if word >> 20 != 0 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                let bit = 1u32 << 16;
                if single_use_seen & bit != 0 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                single_use_seen |= bit;
                let flags = (word >> 17) & 0x7;
                if flags.count_ones() > 1 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                let allowed = restrictions.iter().any(|candidate| {
                    capability_id(*candidate) == 16
                        && (((*candidate >> 17) & 0x7) & flags) == flags
                });
                if !allowed {
                    return Err(NpdmError::UnauthorizedKernelCapability);
                }
            }
            _ => return Err(NpdmError::InvalidKernelCapability),
        }
        index += 1;
    }

    // A complete process KAC must define its core/priority bounds.
    if single_use_seen & (1 << 3) == 0 {
        return Err(NpdmError::MissingKernelFlags);
    }
    Ok(())
}

fn ranges_contained(allowed: CorePriorityRange, restriction: CorePriorityRange) -> bool {
    allowed.minimum_core >= restriction.minimum_core
        && allowed.maximum_core <= restriction.maximum_core
        && allowed.minimum_priority >= restriction.minimum_priority
        && allowed.maximum_priority <= restriction.maximum_priority
}

fn make_core_mask(minimum_core: u8, maximum_core: u8) -> u32 {
    let mut mask = 0u32;
    for core in minimum_core..=maximum_core {
        mask |= 1u32 << core;
    }
    mask
}

/// Parses the bounded 0x80-byte META header and its ACI0/ACID KAC regions.
/// This is structural validation only; callers must not treat this value as
/// authenticated until authenticate_retail_npdm succeeds.
fn parse_npdm_policy(image: &[u8]) -> Result<(NpdmThreadAffinity, Vec<u32>), NpdmError> {
    if image.len() < NPDM_HEADER_SIZE || image.len() > MAXIMUM_NPDM_SIZE {
        return Err(NpdmError::InvalidImageSize);
    }
    if read_u32(image, 0) != Some(u32::from_le_bytes(*b"META")) {
        return Err(NpdmError::InvalidMetaMagic);
    }

    let aci_offset = read_u32(image, 0x70).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_size = read_u32(image, 0x74).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid_offset = read_u32(image, 0x78).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid_size = read_u32(image, 0x7c).ok_or(NpdmError::SectionOutOfBounds)?;

    if !contains_range(image.len(), aci_offset, aci_size, NPDM_HEADER_SIZE, ACI_HEADER_SIZE)
        || !contains_range(
            image.len(),
            acid_offset,
            acid_size,
            NPDM_HEADER_SIZE,
            ACID_HEADER_SIZE,
        )
    {
        return Err(NpdmError::SectionOutOfBounds);
    }

    let aci_start = usize::try_from(aci_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let aci_len = usize::try_from(aci_size).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let acid_start = usize::try_from(acid_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let acid_len = usize::try_from(acid_size).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let aci_end = aci_start.checked_add(aci_len).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid_end = acid_start.checked_add(acid_len).ok_or(NpdmError::SectionOutOfBounds)?;
    if aci_start < acid_end && acid_start < aci_end {
        return Err(NpdmError::SectionsOverlap);
    }

    let aci = image.get(aci_start..aci_end).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid = image.get(acid_start..acid_end).ok_or(NpdmError::SectionOutOfBounds)?;
    if read_u32(aci, 0) != Some(u32::from_le_bytes(*b"ACI0"))
        || read_u32(acid, 0x200) != Some(u32::from_le_bytes(*b"ACID"))
    {
        return Err(NpdmError::InvalidAciAcidMagic);
    }

    let process_kac = parse_kac_words(aci, ACI_HEADER_SIZE, 0x30, 0x34)?;
    let acid_kac = parse_kac_words(acid, ACID_HEADER_SIZE, 0x230, 0x234)?;
    validate_process_kac(&process_kac, &acid_kac)?;

    let process_range = decode_kernel_flags(aci, ACI_HEADER_SIZE, 0x30, 0x34)?;
    let acid_restriction = decode_kernel_flags(acid, ACID_HEADER_SIZE, 0x230, 0x234)?;
    if !ranges_contained(process_range, acid_restriction) {
        return Err(NpdmError::AciKernelFlagsExceedAcid);
    }

    let default_core = *image.get(0x0f).ok_or(NpdmError::InvalidDefaultCpu)?;
    let main_priority = *image.get(0x0e).ok_or(NpdmError::InvalidMainThreadPriority)?;
    let core_mask = make_core_mask(process_range.minimum_core, process_range.maximum_core);
    if u32::from(default_core) >= VIRTUAL_CORE_COUNT
        || core_mask & (1u32 << default_core) == 0
    {
        return Err(NpdmError::InvalidDefaultCpu);
    }
    if main_priority < process_range.minimum_priority
        || main_priority > process_range.maximum_priority
    {
        return Err(NpdmError::InvalidMainThreadPriority);
    }

    Ok((
        NpdmThreadAffinity {
            core_mask,
            default_core_id: default_core,
            minimum_thread_priority: process_range.minimum_priority,
            maximum_thread_priority: process_range.maximum_priority,
            main_thread_priority: main_priority,
        },
        process_kac,
    ))
}

/// Parses the bounded META/ACI0/ACID layout and validates the complete supported
/// process KAC against the signed ACID KAC restriction list.
pub fn parse_npdm_thread_affinity(image: &[u8]) -> Result<NpdmThreadAffinity, NpdmError> {
    parse_npdm_policy(image).map(|(affinity, _)| affinity)
}

// RSA integers are held in fixed 2048-bit little-endian limbs. The exponent is
// fixed at 65537, so bit-serial modular multiplication is bounded and avoids
// an additional third-party big-integer or C++ dependency.
type U2048 = [u64; 32];

fn big_endian_to_u2048(bytes: &[u8; RSA2048_BYTES]) -> U2048 {
    let mut result = [0u64; 32];
    for index in 0..RSA2048_BYTES {
        let reverse = RSA2048_BYTES - 1 - index;
        result[index / 8] |= u64::from(bytes[reverse]) << ((index % 8) * 8);
    }
    result
}

fn u2048_to_big_endian(value: &U2048) -> [u8; RSA2048_BYTES] {
    let mut result = [0u8; RSA2048_BYTES];
    for index in 0..RSA2048_BYTES {
        let limb_index = index / 8;
        let shift = (index % 8) * 8;
        result[RSA2048_BYTES - 1 - index] = (value[limb_index] >> shift) as u8;
    }
    result
}

fn compare_u2048(lhs: &U2048, rhs: &U2048) -> core::cmp::Ordering {
    for index in (0..32).rev() {
        match lhs[index].cmp(&rhs[index]) {
            core::cmp::Ordering::Equal => {}
            ordering => return ordering,
        }
    }
    core::cmp::Ordering::Equal
}

fn subtract_u2048(lhs: &U2048, rhs: &U2048) -> U2048 {
    debug_assert!(compare_u2048(lhs, rhs) != core::cmp::Ordering::Less);
    let mut result = [0u64; 32];
    let mut borrow = false;
    for index in 0..32 {
        let (first, first_borrow) = lhs[index].overflowing_sub(rhs[index]);
        let (second, second_borrow) = first.overflowing_sub((borrow as u64));
        result[index] = second;
        borrow = first_borrow || second_borrow;
    }
    debug_assert!(!borrow);
    result
}

fn add_without_overflow(lhs: &U2048, rhs: &U2048) -> U2048 {
    let mut result = [0u64; 32];
    let mut carry = false;
    for index in 0..32 {
        let (first, first_carry) = lhs[index].overflowing_add(rhs[index]);
        let (second, second_carry) = first.overflowing_add((carry as u64));
        result[index] = second;
        carry = first_carry || second_carry;
    }
    debug_assert!(!carry);
    result
}

fn add_mod(lhs: &U2048, rhs: &U2048, modulus: &U2048) -> U2048 {
    // Since lhs,rhs < modulus, this avoids a 2049th carry limb:
    // lhs + rhs >= modulus iff lhs >= modulus - rhs.
    let modulus_minus_rhs = subtract_u2048(modulus, rhs);
    if compare_u2048(lhs, &modulus_minus_rhs) != core::cmp::Ordering::Less {
        subtract_u2048(lhs, &modulus_minus_rhs)
    } else {
        add_without_overflow(lhs, rhs)
    }
}

fn multiply_mod(lhs: &U2048, rhs: &U2048, modulus: &U2048) -> U2048 {
    let mut result = [0u64; 32];
    let mut addend = *lhs;
    for bit in 0..2048 {
        if ((rhs[bit / 64] >> (bit % 64)) & 1) != 0 {
            result = add_mod(&result, &addend, modulus);
        }
        if bit != 2047 {
            addend = add_mod(&addend, &addend, modulus);
        }
    }
    result
}

fn rsa_public_operation_65537(signature: &[u8; RSA2048_BYTES], modulus: &[u8; RSA2048_BYTES]) -> Option<[u8; RSA2048_BYTES]> {
    if modulus[0] & 0x80 == 0 || modulus[RSA2048_BYTES - 1] & 1 == 0 {
        return None;
    }
    let n = big_endian_to_u2048(modulus);
    let s = big_endian_to_u2048(signature);
    if compare_u2048(&s, &n) != core::cmp::Ordering::Less {
        return None;
    }

    let mut result = s;
    for _ in 0..16 {
        result = multiply_mod(&result, &result, &n);
    }
    result = multiply_mod(&result, &s, &n);
    Some(u2048_to_big_endian(&result))
}

fn constant_time_equal_32(lhs: &[u8; SHA256_BYTES], rhs: &[u8; SHA256_BYTES]) -> bool {
    let mut difference = 0u8;
    for index in 0..SHA256_BYTES {
        difference |= lhs[index] ^ rhs[index];
    }
    difference == 0
}

/// Verifies an RSA-2048 signature using exponent 65537 and EMSA-PSS/SHA-256.
/// The signature and modulus are 256-byte big-endian integers. PSS salt length
/// follows the encoded delimiter, matching the existing retail verifier.
pub fn verify_rsa2048_pss_sha256(
    signature: &[u8],
    modulus: &[u8],
    message: &[u8],
) -> bool {
    if signature.len() != RSA2048_BYTES
        || modulus.len() != RSA2048_BYTES
        || message.len() > MAXIMUM_NPDM_SIZE
    {
        return false;
    }
    let Ok(signature) = <&[u8; RSA2048_BYTES]>::try_from(signature) else {
        return false;
    };
    let Ok(modulus) = <&[u8; RSA2048_BYTES]>::try_from(modulus) else {
        return false;
    };

    let Some(encoded) = rsa_public_operation_65537(signature, modulus) else {
        return false;
    };
    if encoded[255] != 0xbc || encoded[0] & 0x80 != 0 {
        return false;
    }

    const DATABASE_SIZE: usize = RSA2048_BYTES - SHA256_BYTES - 1;
    let mut database = [0u8; DATABASE_SIZE];
    database.copy_from_slice(&encoded[..DATABASE_SIZE]);
    let mut h = [0u8; SHA256_BYTES];
    h.copy_from_slice(&encoded[DATABASE_SIZE..DATABASE_SIZE + SHA256_BYTES]);

    let message_hash = sha256::digest(message);
    let mut mgf_input = [0u8; SHA256_BYTES + 4];
    mgf_input[..SHA256_BYTES].copy_from_slice(&h);
    let mut mask = [0u8; DATABASE_SIZE];
    let mut offset = 0usize;
    let mut counter = 0u32;
    while offset < DATABASE_SIZE {
        mgf_input[SHA256_BYTES..].copy_from_slice(&counter.to_be_bytes());
        let block = sha256::digest(&mgf_input);
        let amount = (DATABASE_SIZE - offset).min(block.len());
        mask[offset..offset + amount].copy_from_slice(&block[..amount]);
        offset += amount;
        counter = match counter.checked_add(1) {
            Some(value) => value,
            None => return false,
        };
    }
    for index in 0..DATABASE_SIZE {
        database[index] ^= mask[index];
    }
    database[0] &= 0x7f;

    let Some(separator) = database.iter().position(|byte| *byte != 0) else {
        return false;
    };
    if database[separator] != 1 || separator + 1 >= DATABASE_SIZE {
        return false;
    }

    let salt = &database[separator + 1..];
    let mut hash_input = [0u8; 8 + SHA256_BYTES + DATABASE_SIZE - 1];
    hash_input[8..8 + SHA256_BYTES].copy_from_slice(&message_hash);
    let hash_input_size = 8 + SHA256_BYTES + salt.len();
    hash_input[8 + SHA256_BYTES..hash_input_size].copy_from_slice(salt);
    let calculated_hash = sha256::digest(&hash_input[..hash_input_size]);
    constant_time_equal_32(&calculated_hash, &h)
}

fn parse_hex_256(input: &str) -> Result<[u8; RSA2048_BYTES], NpdmError> {
    if input.len() != RSA2048_BYTES * 2 {
        return Err(NpdmError::InvalidTrustAnchor);
    }
    let mut result = [0u8; RSA2048_BYTES];
    for index in 0..RSA2048_BYTES {
        let high = hex_nibble(input.as_bytes()[index * 2]).ok_or(NpdmError::InvalidTrustAnchor)?;
        let low = hex_nibble(input.as_bytes()[index * 2 + 1]).ok_or(NpdmError::InvalidTrustAnchor)?;
        result[index] = (high << 4) | low;
    }
    Ok(result)
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn authenticate_with_modulus(
    image: &[u8],
    trust_modulus: &[u8],
    expected_key_generation: u32,
) -> Result<AuthenticatedNpdmMetadata, NpdmError> {
    if image.len() < NPDM_HEADER_SIZE || image.len() > MAXIMUM_NPDM_SIZE {
        return Err(NpdmError::InvalidImageSize);
    }
    if expected_key_generation > MAXIMUM_RETAIL_KEY_GENERATION {
        return Err(NpdmError::UnsupportedKeyGeneration);
    }
    if trust_modulus.len() != RSA2048_BYTES {
        return Err(NpdmError::InvalidTrustAnchor);
    }

    // All subsequent checks consume this single bounded snapshot.
    let mut stable_image = Vec::new();
    stable_image
        .try_reserve_exact(image.len())
        .map_err(|_| NpdmError::AllocationFailure)?;
    stable_image.extend_from_slice(image);

    let actual_generation = read_u32(&stable_image, 0x04).ok_or(NpdmError::InvalidImageSize)?;
    if actual_generation != expected_key_generation {
        return Err(NpdmError::SignatureKeyGenerationMismatch);
    }

    let (affinity, kernel_capabilities) = parse_npdm_policy(&stable_image)?;
    let aci_offset = read_u32(&stable_image, 0x70).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid_offset = read_u32(&stable_image, 0x78).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid_size = read_u32(&stable_image, 0x7c).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_start = usize::try_from(aci_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let acid_start = usize::try_from(acid_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let acid_len = usize::try_from(acid_size).map_err(|_| NpdmError::SectionOutOfBounds)?;
    if acid_len < ACID_HEADER_SIZE {
        return Err(NpdmError::SectionOutOfBounds);
    }
    let acid_end = acid_start.checked_add(acid_len).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid = stable_image.get(acid_start..acid_end).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_program_id = read_u64(&stable_image, aci_start + 0x10)
        .ok_or(NpdmError::SectionOutOfBounds)?;

    let signed_size = read_u32(acid, 0x204).ok_or(NpdmError::AcidSignedExtentInvalid)?;
    let signed_size_usize = usize::try_from(signed_size).map_err(|_| NpdmError::AcidSignedExtentInvalid)?;
    if signed_size_usize < 0x140 || signed_size_usize > acid_len - 0x100 {
        return Err(NpdmError::AcidSignedExtentInvalid);
    }
    let signed_end = 0x100usize.checked_add(signed_size_usize).ok_or(NpdmError::AcidSignedExtentInvalid)?;
    let acid_fac_sac_regions = validate_access_control_regions(
        acid,
        ACID_HEADER_SIZE,
        &[(0x220, 0x224), (0x228, 0x22c)],
    )?;
    if acid_fac_sac_regions.iter().any(|region| region.end > signed_end) {
        return Err(NpdmError::AcidAccessControlNotSigned);
    }

    let acid_kac_region = optional_access_control_region(
        acid,
        ACID_HEADER_SIZE,
        0x230,
        0x234,
    )?
    .ok_or(NpdmError::InvalidKacLayout)?;
    if acid_kac_region.end > signed_end {
        return Err(NpdmError::AcidKernelFlagsNotSigned);
    }
    if acid_kac_region.start != acid_kac_region.end
        && acid_fac_sac_regions.iter().any(|region| {
            region.start != region.end
                && acid_kac_region.start < region.end
                && region.start < acid_kac_region.end
        })
    {
        return Err(NpdmError::InvalidAccessControlRegion);
    }

    let aci_len = read_u32(&stable_image, 0x74)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(NpdmError::SectionOutOfBounds)?;
    let aci = stable_image
        .get(aci_start..aci_start.checked_add(aci_len).ok_or(NpdmError::SectionOutOfBounds)?)
        .ok_or(NpdmError::SectionOutOfBounds)?;
    validate_access_control_regions(
        aci,
        ACI_HEADER_SIZE,
        &[(0x20, 0x24), (0x28, 0x2c), (0x30, 0x34)],
    )?;

    let acid_flags = read_u32(acid, 0x20c).ok_or(NpdmError::SectionOutOfBounds)?;
    if acid_flags & PRODUCTION_FLAG == 0 {
        return Err(NpdmError::NonProductionAcid);
    }
    let minimum_program_id = read_u64(acid, 0x210).ok_or(NpdmError::SectionOutOfBounds)?;
    let maximum_program_id = read_u64(acid, 0x218).ok_or(NpdmError::SectionOutOfBounds)?;
    if minimum_program_id > maximum_program_id
        || aci_program_id < minimum_program_id
        || aci_program_id > maximum_program_id
    {
        return Err(NpdmError::ProgramIdOutsideAcidRange);
    }

    let signature = acid.get(..RSA2048_BYTES).ok_or(NpdmError::SectionOutOfBounds)?;
    let signed_message = acid
        .get(0x100..0x100 + signed_size_usize)
        .ok_or(NpdmError::AcidSignedExtentInvalid)?;
    if !verify_rsa2048_pss_sha256(signature, trust_modulus, signed_message) {
        return Err(NpdmError::SignatureVerificationFailed);
    }

    Ok(AuthenticatedNpdmMetadata {
        thread_affinity: affinity,
        program_id: aci_program_id,
        signature_key_generation: actual_generation,
        kernel_capabilities,
    })
}

/// Authenticates a retail NPDM using the Atmosphère production ACID roots for
/// generations zero and one. Development signatures and unknown generations
/// fail closed. The resulting object is opaque and cannot be caller-fabricated.
pub fn authenticate_retail_npdm(image: &[u8]) -> Result<AuthenticatedNpdmMetadata, NpdmError> {
    if image.len() < NPDM_HEADER_SIZE {
        return Err(NpdmError::InvalidImageSize);
    }
    let key_generation = read_u32(image, 0x04).ok_or(NpdmError::InvalidImageSize)?;
    let root = match key_generation {
        0 => parse_hex_256(RETAIL_ROOT_GENERATION_0_HEX)?,
        1 => parse_hex_256(RETAIL_ROOT_GENERATION_1_HEX)?,
        _ => return Err(NpdmError::UnsupportedKeyGeneration),
    };
    authenticate_with_modulus(image, &root, key_generation)
}

/// Fixed contract check for NPDM format bounds, RSA sizes and supported retail
/// key generations.
pub fn abi_self_check() -> bool {
    NPDM_HEADER_SIZE == 0x80
        && ACI_HEADER_SIZE == 0x40
        && ACID_HEADER_SIZE == 0x240
        && MAXIMUM_NPDM_SIZE == 0x8000
        && RSA2048_BYTES == 256
        && SHA256_BYTES == 32
        && MAXIMUM_RETAIL_KEY_GENERATION == 1
}

#[cfg(test)]
pub(crate) fn authenticate_npdm_with_trust_modulus_for_tests(
    image: &[u8],
    trust_modulus: &[u8],
    expected_key_generation: u32,
) -> Result<AuthenticatedNpdmMetadata, NpdmError> {
    authenticate_with_modulus(image, trust_modulus, expected_key_generation)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_TRUST_MODULUS_HEX: &str = "c83e3dd52983dcf76cd20ecdadb60541d1ad10086a5ed3bc2d479eb4831e3f86c7994fa23343bc52241751b3fc28f6f81e7d665b1c1350d8d79568dc1ea23bb7e3d9efb6e028dfa02c732c03c52dfbc9227cb866425d08b1644ec204219f76de08474ac2672601ccf9ea51676afcef42fdc5600e69258262864202d81a2efd0cf3d72220a09eb4abbacd83741f6a9d1bfacc6d3c70a54cb1ff9366ce71312f1e1e22911157d4d571d55b04fb6bb6e88445015e1f69223c912f5aacaf0ca5ba476de8e9368e5071d06c7bc6077a9b178c7752d4000bc06fe6d022c4817f507c9c87c168c62773d8a8861fc63337b6f60ad46ef3dfc116cd423950fad3b6ab6ee3";
    const TEST_SIGNATURE_HEX: &str = "98cc8ffbdd84540ba315c363e768d4fbd64659074a4310cf9948941890a6bd8ea3f0e66ca3f3bef5afc821e7a96eff8da261dacb072f00d816eb48445f027ffa5f19484c3b7915d7f39edcc5ee57375bfda694e9b13a2e2cf10394d58c6fcc8895560684b4f3fe2e231430a553da98d6a2a1b105f2332a165c0837cc92391f0856e0d0bb6e0b4601f9692b3ef3a26567911243a35db48fce7ffd492bc67749e775d902be12ade2c40839da47ad16588dab24c3a97856014afe7257d83426853c326d0f795a20f3e6bee1692edda1f6cb8b02e2286b2271049a9fec5c2face7ed4099e2218196f75ff09ca4ffe38fe4db05fca379e7416bc942b23226195aade0";

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn decode_hex<const N: usize>(hex: &str) -> [u8; N] {
        assert_eq!(hex.len(), N * 2);
        let mut result = [0u8; N];
        for index in 0..N {
            result[index] = (hex_nibble(hex.as_bytes()[index * 2]).unwrap() << 4)
                | hex_nibble(hex.as_bytes()[index * 2 + 1]).unwrap();
        }
        result
    }

    fn kernel_flags(
        minimum_priority: u32,
        maximum_priority: u32,
        minimum_core: u32,
        maximum_core: u32,
    ) -> u32 {
        0x7 | (maximum_priority << 4)
            | (minimum_priority << 10)
            | (minimum_core << 16)
            | (maximum_core << 24)
    }

    fn capability_tag(id: u32) -> u32 {
        (1u32 << id) - 1
    }

    fn syscall_mask(mask: u32, slot: u32) -> u32 {
        capability_tag(4) | ((mask & 0x00ff_ffff) << 5) | ((slot & 7) << 29)
    }

    fn map_range_word(address_size: u32, flag: bool) -> u32 {
        capability_tag(6)
            | ((address_size & 0x00ff_ffff) << 7)
            | (u32::from(flag) << 31)
    }

    fn map_page(address: u32) -> u32 {
        capability_tag(7) | ((address & 0x00ff_ffff) << 8)
    }

    fn map_region(
        region0: u32,
        read_only0: bool,
        region1: u32,
        read_only1: bool,
        region2: u32,
        read_only2: bool,
    ) -> u32 {
        capability_tag(10)
            | ((region0 & 0x3f) << 11)
            | (u32::from(read_only0) << 17)
            | ((region1 & 0x3f) << 18)
            | (u32::from(read_only1) << 24)
            | ((region2 & 0x3f) << 25)
            | (u32::from(read_only2) << 31)
    }

    fn interrupt_pair(first: u32, second: u32) -> u32 {
        capability_tag(11)
            | ((first & 0x3ff) << 12)
            | ((second & 0x3ff) << 22)
    }

    fn application_type(value: u32) -> u32 {
        capability_tag(13) | ((value & 7) << 14)
    }

    fn kernel_version(major: u32, minor: u32) -> u32 {
        capability_tag(14) | ((minor & 0xf) << 15) | ((major & 0x1fff) << 19)
    }

    fn handle_table(size: u32) -> u32 {
        capability_tag(15) | ((size & 0x3ff) << 16)
    }

    fn debug_flags(allow_debug: bool, force_debug_prod: bool, force_debug: bool) -> u32 {
        capability_tag(16)
            | (u32::from(allow_debug) << 17)
            | (u32::from(force_debug_prod) << 18)
            | (u32::from(force_debug) << 19)
    }


    pub(super) fn signed_npdm_fixture() -> Vec<u8> {
        const ACID_OFFSET: usize = 0x80;
        const ACID_SIZE: usize = 0x244;
        const ACI_OFFSET: usize = ACID_OFFSET + ACID_SIZE;
        const ACI_SIZE: usize = 0x44;

        let mut image = vec![0u8; ACI_OFFSET + ACI_SIZE];
        put32(&mut image, 0x00, u32::from_le_bytes(*b"META"));
        put32(&mut image, 0x04, 0);
        image[0x0e] = 20;
        image[0x0f] = 2;
        put32(&mut image, 0x70, ACI_OFFSET as u32);
        put32(&mut image, 0x74, ACI_SIZE as u32);
        put32(&mut image, 0x78, ACID_OFFSET as u32);
        put32(&mut image, 0x7c, ACID_SIZE as u32);

        for index in 0..256 {
            image[ACID_OFFSET + 0x100 + index] = (index * 7 + 3) as u8;
        }
        put32(&mut image, ACID_OFFSET + 0x200, u32::from_le_bytes(*b"ACID"));
        put32(&mut image, ACID_OFFSET + 0x204, 0x144);
        image[ACID_OFFSET + 0x208] = 1;
        put32(&mut image, ACID_OFFSET + 0x20c, PRODUCTION_FLAG);
        put64(&mut image, ACID_OFFSET + 0x210, 0x0100_0000_0000_1000);
        put64(&mut image, ACID_OFFSET + 0x218, 0x0100_0000_0000_2000);
        put32(&mut image, ACID_OFFSET + 0x230, 0x240);
        put32(&mut image, ACID_OFFSET + 0x234, 4);
        put32(
            &mut image,
            ACID_OFFSET + 0x240,
            kernel_flags(4, 63, 0, 3),
        );

        put32(&mut image, ACI_OFFSET, u32::from_le_bytes(*b"ACI0"));
        put64(&mut image, ACI_OFFSET + 0x10, 0x0100_0000_0000_1234);
        put32(&mut image, ACI_OFFSET + 0x30, 0x40);
        put32(&mut image, ACI_OFFSET + 0x34, 4);
        put32(
            &mut image,
            ACI_OFFSET + 0x40,
            kernel_flags(10, 30, 1, 2),
        );

        let signature = decode_hex::<RSA2048_BYTES>(TEST_SIGNATURE_HEX);
        image[ACID_OFFSET..ACID_OFFSET + RSA2048_BYTES].copy_from_slice(&signature);
        image
    }

    pub(super) fn test_modulus() -> [u8; RSA2048_BYTES] {
        decode_hex::<RSA2048_BYTES>(TEST_TRUST_MODULUS_HEX)
    }

    #[test]
    fn validates_all_supported_process_kac_capabilities_against_acid() {
        let process_kac = [
            kernel_flags(10, 30, 1, 2),
            syscall_mask(0x12345, 2),
            map_range_word(0x100, true),
            map_range_word(0x20, false),
            map_page(0x12345),
            map_region(1, true, 2, false, 0, false),
            interrupt_pair(5, 7),
            application_type(1),
            kernel_version(15, 2),
            handle_table(4),
            debug_flags(true, false, false),
        ];
        let acid_kacd = [
            kernel_flags(4, 63, 0, 3),
            syscall_mask(0x12345, 2),
            map_range_word(0x80, true),
            map_range_word(0x200, false),
            map_page(0x12345),
            map_region(1, true, 2, false, 0, false),
            interrupt_pair(0x3ff, 0x3ff),
            application_type(1),
            kernel_version(15, 2),
            handle_table(8),
            debug_flags(true, false, false),
        ];

        assert_eq!(validate_process_kac(&process_kac, &acid_kacd), Ok(()));
    }

    #[test]
    fn rejects_each_unauthorized_kac_capability_family() {
        let restriction = [
            kernel_flags(4, 63, 0, 3),
            syscall_mask(0x12345, 2),
            map_range_word(0x80, true),
            map_range_word(0x200, false),
            map_page(0x12345),
            map_region(1, false, 2, true, 0, false),
            interrupt_pair(5, 7),
            application_type(1),
            kernel_version(15, 2),
            handle_table(8),
            debug_flags(true, false, false),
        ];
        let kflags = kernel_flags(10, 30, 1, 2);

        let rejected = [
            syscall_mask(0x12346, 2),
            map_page(0x12346),
            map_region(1, false, 2, false, 0, false),
            interrupt_pair(5, 8),
            application_type(2),
            kernel_version(15, 3),
            handle_table(9),
        ];
        for unauthorized in rejected {
            assert_eq!(
                validate_process_kac(&[kflags, unauthorized], &restriction),
                Err(NpdmError::UnauthorizedKernelCapability),
                "unexpectedly accepted capability id {}",
                capability_id(unauthorized)
            );
        }

        assert_eq!(
            validate_process_kac(
                &[kflags, debug_flags(true, true, false)],
                &restriction
            ),
            Err(NpdmError::InvalidKernelCapability)
        );
        assert_eq!(
            validate_process_kac(
                &[kflags, map_range_word(0x1000, true), map_range_word(0x20, false)],
                &restriction
            ),
            Err(NpdmError::UnauthorizedKernelCapability)
        );

        assert_eq!(
            validate_process_kac(
                &[kflags, map_range_word(1 << 20, true), map_range_word(0x20, false)],
                &restriction
            ),
            Err(NpdmError::InvalidKernelCapability)
        );
        assert_eq!(
            validate_process_kac(
                &[kflags, application_type(1) | (1 << 17)],
                &restriction
            ),
            Err(NpdmError::InvalidKernelCapability)
        );
        assert_eq!(
            validate_process_kac(
                &[kflags, handle_table(4) | (1 << 26)],
                &restriction
            ),
            Err(NpdmError::InvalidKernelCapability)
        );
        assert_eq!(
            validate_process_kac(
                &[kflags, debug_flags(true, false, false) | (1 << 20)],
                &restriction
            ),
            Err(NpdmError::InvalidKernelCapability)
        );
    }

    #[test]
    fn rejects_malformed_unknown_and_duplicate_kac_descriptors() {
        let kflags = kernel_flags(10, 30, 1, 2);
        let restrictions = [kernel_flags(4, 63, 0, 3)];

        assert_eq!(
            validate_process_kac(&[kflags, map_range_word(0x10, true)], &restrictions),
            Err(NpdmError::MalformedKernelCapabilityPair)
        );
        assert_eq!(
            validate_process_kac(&[kflags, capability_tag(5)], &restrictions),
            Err(NpdmError::InvalidKernelCapability)
        );
        assert_eq!(
            validate_process_kac(
                &[kflags, syscall_mask(1, 1)],
                &[kernel_flags(4, 63, 0, 3), map_range_word(0x10, true)]
            ),
            Err(NpdmError::MalformedKernelCapabilityPair)
        );
        assert_eq!(
            validate_process_kac(&[kflags, kflags], &restrictions),
            Err(NpdmError::DuplicateKernelFlags)
        );
        assert_eq!(
            validate_process_kac(&[syscall_mask(1, 1)], &restrictions),
            Err(NpdmError::MissingKernelFlags)
        );
    }

    #[test]
    fn map_range_descriptor_pairs_do_not_overlap_each_other() {
        let first_start = map_range_word(0x100, true);
        let first_size = map_range_word(0x10, false);
        let second_start = map_range_word(0x200, true);
        let second_size = map_range_word(0x10, false);
        let restrictions = [
            kernel_flags(4, 63, 0, 3),
            first_start,
            first_size,
            second_start,
            second_size,
        ];

        assert!(map_range_is_restricted(0x100, 0x10, 1, 0, &restrictions));
        assert!(map_range_is_restricted(0x200, 0x10, 1, 0, &restrictions));

        // This would only match if the last word of the first pair could be
        // reused as the first word of an overlapping descriptor pair.
        let overlapping = [
            kernel_flags(4, 63, 0, 3),
            map_range_word(0x100, true),
            map_range_word(0x10, false),
            map_range_word(0x200, true),
            map_range_word(0x10, false),
        ];
        // Correct pairs use flags (1,0). An overlapping (size,start) window
        // would appear to authorize (0,1), but is not a real descriptor pair.
        assert!(!map_range_is_restricted(0x100, 0x10, 0, 1, &overlapping));
    }

    #[test]
    fn rejects_unaligned_and_out_of_bounds_kac_word_arrays() {
        let mut section = [0u8; 0x250];
        put32(&mut section, 0x30, 0x241);
        put32(&mut section, 0x34, 4);
        assert_eq!(
            parse_kac_words(&section, ACI_HEADER_SIZE, 0x30, 0x34),
            Err(NpdmError::InvalidKacLayout)
        );

        put32(&mut section, 0x30, 0x24c);
        put32(&mut section, 0x34, 8);
        assert_eq!(
            parse_kac_words(&section, ACI_HEADER_SIZE, 0x30, 0x34),
            Err(NpdmError::InvalidKacLayout)
        );
    }

    #[test]
    fn validates_optional_fac_sac_kac_extents_and_rejects_overlap() {
        let mut section = [0u8; 0x280];
        put32(&mut section, 0x220, 0x240);
        put32(&mut section, 0x224, 0x10);
        put32(&mut section, 0x228, 0x250);
        put32(&mut section, 0x22c, 0x10);
        put32(&mut section, 0x230, 0x260);
        put32(&mut section, 0x234, 0x10);
        let valid = validate_access_control_regions(
            &section,
            ACID_HEADER_SIZE,
            &[(0x220, 0x224), (0x228, 0x22c), (0x230, 0x234)],
        );
        assert!(valid.is_ok());

        put32(&mut section, 0x228, 0x248);
        assert_eq!(
            validate_access_control_regions(
                &section,
                ACID_HEADER_SIZE,
                &[(0x220, 0x224), (0x228, 0x22c), (0x230, 0x234)],
            ),
            Err(NpdmError::InvalidAccessControlRegion)
        );

        put32(&mut section, 0x228, 0x250);
        put32(&mut section, 0x230, 0x258);
        assert_eq!(
            validate_access_control_regions(
                &section,
                ACID_HEADER_SIZE,
                &[(0x220, 0x224), (0x228, 0x22c), (0x230, 0x234)],
            ),
            Err(NpdmError::InvalidAccessControlRegion)
        );
    }

    #[test]
    fn parses_thread_affinity_from_bounded_meta_aci0_and_acid() {
        let image = signed_npdm_fixture();
        let profile = parse_npdm_thread_affinity(&image).unwrap();
        assert_eq!(profile.core_mask(), 0b0110);
        assert_eq!(profile.default_core_id(), 2);
        assert_eq!(profile.minimum_thread_priority(), 10);
        assert_eq!(profile.maximum_thread_priority(), 30);
        assert_eq!(profile.main_thread_priority(), 20);
    }

    #[test]
    fn verifies_signed_acid_and_returns_opaque_authenticated_metadata() {
        let image = signed_npdm_fixture();
        let modulus = test_modulus();

        assert!(verify_rsa2048_pss_sha256(
            &image[0x80..0x80 + RSA2048_BYTES],
            &modulus,
            &image[0x180..0x180 + 0x144],
        ));

        let authenticated =
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).unwrap();
        assert_eq!(authenticated.signature_key_generation(), 0);
        assert_eq!(authenticated.program_id(), 0x0100_0000_0000_1234);
        assert_eq!(authenticated.thread_affinity().core_mask(), 0b0110);
        assert_eq!(authenticated.thread_affinity().default_core_id(), 2);
        assert_eq!(authenticated.thread_affinity().minimum_thread_priority(), 10);
        assert_eq!(authenticated.thread_affinity().maximum_thread_priority(), 30);
        assert_eq!(authenticated.thread_affinity().main_thread_priority(), 20);
        assert_eq!(authenticated.kernel_capabilities(), &[kernel_flags(10, 30, 1, 2)]);
    }

    #[test]
    fn rejects_tampered_signature_and_signed_acid_bytes() {
        let modulus = test_modulus();
        let mut image = signed_npdm_fixture();
        image[0x80 + 7] ^= 0x80;
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::SignatureVerificationFailed)
        );

        let mut image = signed_npdm_fixture();
        image[0x80 + 0x110] ^= 1;
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::SignatureVerificationFailed)
        );
    }

    #[test]
    fn rejects_program_id_escalation_and_key_generation_mismatch() {
        let modulus = test_modulus();
        let mut image = signed_npdm_fixture();
        let aci_offset = read_u32(&image, 0x70).unwrap() as usize;
        put64(&mut image, aci_offset + 0x10, 0x0100_0000_0000_3000);
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::ProgramIdOutsideAcidRange)
        );

        let mut image = signed_npdm_fixture();
        put32(&mut image, 0x04, 1);
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::SignatureKeyGenerationMismatch)
        );
    }

    #[test]
    fn rejects_nonproduction_acid_bad_signed_extent_and_unsigned_kernel_flags() {
        let modulus = test_modulus();

        let mut image = signed_npdm_fixture();
        put32(&mut image, 0x80 + 0x20c, 0);
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::NonProductionAcid)
        );

        let mut image = signed_npdm_fixture();
        put32(&mut image, 0x80 + 0x204, 0x1000);
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::AcidSignedExtentInvalid)
        );

        let mut image = signed_npdm_fixture();
        let old_aci_offset = 0x80 + 0x244;
        image.splice(old_aci_offset..old_aci_offset, [0u8; 4]);
        put32(&mut image, 0x70, (old_aci_offset + 4) as u32);
        put32(&mut image, 0x7c, 0x248);
        put32(&mut image, 0x80 + 0x230, 0x244);
        put32(&mut image, 0x80 + 0x244, kernel_flags(4, 63, 0, 3));
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::AcidKernelFlagsNotSigned)
        );

        // A valid, in-bounds FAC region must also be covered by the ACID
        // signature extent before authenticated metadata can be returned.
        let mut image = signed_npdm_fixture();
        let old_aci_offset = 0x80 + 0x244;
        image.splice(old_aci_offset..old_aci_offset, [0u8; 4]);
        put32(&mut image, 0x70, (old_aci_offset + 4) as u32);
        put32(&mut image, 0x7c, 0x248);
        put32(&mut image, 0x80 + 0x220, 0x244);
        put32(&mut image, 0x80 + 0x224, 4);
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::AcidAccessControlNotSigned)
        );
    }

    #[test]
    fn rejects_invalid_npdm_sections_kernel_flags_and_trust_anchors() {
        let mut image = signed_npdm_fixture();
        assert_eq!(
            parse_npdm_thread_affinity(&image[..NPDM_HEADER_SIZE - 1]).err(),
            Some(NpdmError::InvalidImageSize)
        );

        put32(&mut image, 0x70, 0xffff_fff0);
        assert_eq!(
            parse_npdm_thread_affinity(&image).err(),
            Some(NpdmError::SectionOutOfBounds)
        );

        let mut image = signed_npdm_fixture();
        put32(&mut image, 0x70, 0x90);
        assert_eq!(
            parse_npdm_thread_affinity(&image).err(),
            Some(NpdmError::SectionsOverlap)
        );

        let mut image = signed_npdm_fixture();
        let aci_offset = read_u32(&image, 0x70).unwrap() as usize;
        put32(&mut image, aci_offset + 0x30, 0x200);
        assert!(matches!(
            parse_npdm_thread_affinity(&image),
            Err(NpdmError::InvalidKacLayout)
                | Err(NpdmError::MissingKernelFlags)
                | Err(NpdmError::InvalidKernelFlags)
        ));

        let image = signed_npdm_fixture();
        let modulus = test_modulus();
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus[..255], 0).err(),
            Some(NpdmError::InvalidTrustAnchor)
        );

        let zero_modulus = [0u8; RSA2048_BYTES];
        assert!(!verify_rsa2048_pss_sha256(
            &image[0x80..0x80 + RSA2048_BYTES],
            &zero_modulus,
            &image[0x180..0x180 + 0x144],
        ));
    }

    #[test]
    fn retail_authenticator_rejects_the_synthetic_test_trust_anchor() {
        let image = signed_npdm_fixture();
        assert_eq!(
            authenticate_retail_npdm(&image).err(),
            Some(NpdmError::SignatureVerificationFailed)
        );
    }
}


#[cfg(test)]
pub(crate) fn signed_npdm_fixture_for_tests() -> Vec<u8> {
    tests::signed_npdm_fixture()
}

#[cfg(test)]
pub(crate) fn test_npdm_trust_modulus_for_tests() -> [u8; RSA2048_BYTES] {
    tests::test_modulus()
}
