//! Bounded Rust NPDM parsing and ACID authentication.
//!
//! The structural parser extracts thread policy and validates ACI0 Kernel
//! Access Control (KAC) descriptors against the ACID restriction list. The
//! retail authenticator additionally verifies the ACID RSA-2048/PSS/SHA-256
//! signature, production flag, signed KAC extent, and ACI0 program-ID range.
//!
//! The returned AuthenticatedNpdmMetadata is an opaque capability: its fields
//! are private and the only production constructor is authenticate_retail_npdm.
//! It carries the validated ACI0 KAC policy only after its ACID restriction list
//! is covered by the verified signature. FAC/SAC parsing, NCA/ticket authenticity
//! and complete Horizon process creation remain separate work.

use crate::sha256;

const NPDM_HEADER_SIZE: usize = 0x80;
const ACI_HEADER_SIZE: usize = 0x40;
const ACID_HEADER_SIZE: usize = 0x240;
const MAXIMUM_NPDM_SIZE: usize = 0x8000;
const RSA2048_BYTES: usize = 256;
const SHA256_BYTES: usize = 32;
const KERNEL_FLAGS_TAG: u32 = 0x7;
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
    AcidKernelCapabilitiesNotSigned,
    NonProductionAcid,
    ProgramIdOutsideAcidRange,
    SignatureVerificationFailed,
    AciCapabilityExceedsAcid,
    UnknownKernelCapability,
    InvalidCapabilityPair,
    InvalidCapabilityValue,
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
    kernel_capabilities: NpdmKernelCapabilities,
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

    pub fn kernel_capabilities(&self) -> &NpdmKernelCapabilities {
        &self.kernel_capabilities
    }
}

/// The process KAC descriptors which have been checked against the
/// corresponding signed ACID restrictions. The words are kept in their
/// original order because MapRange uses consecutive descriptor pairs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NpdmKernelCapabilities {
    descriptors: Vec<u32>,
}

impl NpdmKernelCapabilities {
    /// Validated ACI0 descriptors, in their original order.
    pub fn descriptors(&self) -> &[u32] {
        &self.descriptors
    }

    /// Tests the process's effective SVC mask. Switch KAC syscall masks cover
    /// 24 syscall IDs per index; the descriptor must also have passed the
    /// signed ACID subset check before this method is available on an
    /// authenticated NPDM result.
    pub fn allows_svc_id(&self, svc_id: u16) -> bool {
        if svc_id >= 192 {
            return false;
        }
        let index = u32::from(svc_id / 24);
        let bit = u32::from(svc_id % 24);
        self.descriptors.iter().any(|word| {
            capability_id(*word) == CAPABILITY_SYSCALL_MASK
                && ((*word >> 29) & 0x7) == index
                && ((*word >> (5 + bit)) & 1) != 0
        })
    }

    /// Returns true only for an explicitly authorized, non-sentinel IRQ ID.
    pub fn allows_interrupt_id(&self, interrupt_id: u16) -> bool {
        let id = u32::from(interrupt_id);
        if id >= EMPTY_INTERRUPT_ID {
            return false;
        }
        self.descriptors.iter().any(|word| {
            if capability_id(*word) != CAPABILITY_INTERRUPT_PAIR {
                return false;
            }
            let first = (word >> 12) & 0x3ff;
            let second = (word >> 22) & 0x3ff;
            (first == id) || (second == id)
        })
    }

    /// Returns the authenticated process handle-table limit, if present.
    /// Returns true only when the authenticated KAC explicitly grants debug
    /// access. This is metadata, not a request to enable a debugger.
    pub fn allows_debug(&self) -> bool {
        self.descriptors.iter().any(|word| {
            capability_id(*word) == CAPABILITY_DEBUG_FLAGS && ((*word >> 17) & 1) != 0
        })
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

fn ranges_contained(allowed: CorePriorityRange, restriction: CorePriorityRange) -> bool {
    allowed.minimum_core >= restriction.minimum_core
        && allowed.maximum_core <= restriction.maximum_core
        && allowed.minimum_priority >= restriction.minimum_priority
        && allowed.maximum_priority <= restriction.maximum_priority
}

const CAPABILITY_KERNEL_FLAGS: u32 = 3;
const CAPABILITY_SYSCALL_MASK: u32 = 4;
const CAPABILITY_MAP_RANGE: u32 = 6;
const CAPABILITY_MAP_PAGE: u32 = 7;
const CAPABILITY_MAP_REGION: u32 = 10;
const CAPABILITY_INTERRUPT_PAIR: u32 = 11;
const CAPABILITY_APPLICATION_TYPE: u32 = 13;
const CAPABILITY_KERNEL_VERSION: u32 = 14;
const CAPABILITY_HANDLE_TABLE: u32 = 15;
const CAPABILITY_DEBUG_FLAGS: u32 = 16;
const CAPABILITY_EMPTY: u32 = 32;
const MAXIMUM_MAP_RANGE_SIZE: u32 = 0x10_0000;
const EMPTY_INTERRUPT_ID: u32 = 0x3ff;

fn capability_id(word: u32) -> u32 {
    (!word).trailing_zeros()
}

fn read_kac_words(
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
    if size == 0
        || size % 4 != 0
        || offset % 4 != 0
        || !contains_range(section.len(), offset, size, header_size, 4)
    {
        return Err(NpdmError::InvalidKacLayout);
    }

    let start = usize::try_from(offset).map_err(|_| NpdmError::InvalidKacLayout)?;
    let count = usize::try_from(size / 4).map_err(|_| NpdmError::InvalidKacLayout)?;
    let mut words = Vec::new();
    words
        .try_reserve_exact(count)
        .map_err(|_| NpdmError::AllocationFailure)?;
    for index in 0..count {
        let at = start
            .checked_add(index.checked_mul(4).ok_or(NpdmError::InvalidKacLayout)?)
            .ok_or(NpdmError::InvalidKacLayout)?;
        words.push(read_u32(section, at).ok_or(NpdmError::InvalidKacLayout)?);
    }
    Ok(words)
}

fn decode_kernel_flags_word(word: u32) -> CorePriorityRange {
    CorePriorityRange {
        maximum_priority: ((word >> 4) & 0x3f) as u8,
        minimum_priority: ((word >> 10) & 0x3f) as u8,
        minimum_core: ((word >> 16) & 0xff) as u8,
        maximum_core: ((word >> 24) & 0xff) as u8,
    }
}

fn unique_kernel_flags(words: &[u32]) -> Result<CorePriorityRange, NpdmError> {
    let mut found = None;
    for word in words.iter().copied() {
        if capability_id(word) != CAPABILITY_KERNEL_FLAGS {
            continue;
        }
        if found.is_some() {
            return Err(NpdmError::DuplicateKernelFlags);
        }
        found = Some(decode_kernel_flags_word(word));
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

fn find_matching_word(words: &[u32], candidate: u32) -> bool {
    words.iter().any(|word| *word == candidate)
}

fn validate_kac_descriptor_stream(words: &[u32]) -> Result<(), NpdmError> {
    let mut singleton_seen = 0u32;
    let mut syscall_banks_seen = 0u8;
    let mut index = 0usize;

    while index < words.len() {
        let word = words[index];
        let id = capability_id(word);

        match id {
            CAPABILITY_KERNEL_FLAGS
            | CAPABILITY_APPLICATION_TYPE
            | CAPABILITY_KERNEL_VERSION
            | CAPABILITY_HANDLE_TABLE
            | CAPABILITY_DEBUG_FLAGS => {
                let flag = 1u32.checked_shl(id).ok_or(NpdmError::UnknownKernelCapability)?;
                if singleton_seen & flag != 0 {
                    return Err(if id == CAPABILITY_KERNEL_FLAGS {
                        NpdmError::DuplicateKernelFlags
                    } else {
                        NpdmError::InvalidCapabilityValue
                    });
                }
                singleton_seen |= flag;

                match id {
                    CAPABILITY_APPLICATION_TYPE => {
                        if word & 0xfffe_0000 != 0 {
                            return Err(NpdmError::InvalidCapabilityValue);
                        }
                    }
                    CAPABILITY_KERNEL_VERSION => {
                        if ((word >> 19) & 0x1fff) == 0 {
                            return Err(NpdmError::InvalidCapabilityValue);
                        }
                    }
                    CAPABILITY_HANDLE_TABLE => {
                        if word & 0xfc00_0000 != 0 {
                            return Err(NpdmError::InvalidCapabilityValue);
                        }
                    }
                    CAPABILITY_DEBUG_FLAGS => {
                        if word & 0xfff0_0000 != 0 || ((word >> 17) & 0x7).count_ones() > 1 {
                            return Err(NpdmError::InvalidCapabilityValue);
                        }
                    }
                    _ => {}
                }
            }
            CAPABILITY_SYSCALL_MASK => {
                let bank = ((word >> 29) & 0x7) as u8;
                let flag = 1u8 << bank;
                if syscall_banks_seen & flag != 0 {
                    return Err(NpdmError::InvalidCapabilityValue);
                }
                syscall_banks_seen |= flag;
            }
            CAPABILITY_MAP_RANGE => {
                let size_word = words
                    .get(index + 1)
                    .copied()
                    .ok_or(NpdmError::InvalidCapabilityPair)?;
                if capability_id(size_word) != CAPABILITY_MAP_RANGE {
                    return Err(NpdmError::InvalidCapabilityPair);
                }
                let start = (word >> 7) & 0x00ff_ffff;
                let pages = (size_word >> 7) & 0x000f_ffff;
                // Bits 27..30 are reserved in the range-size descriptor.
                if pages == 0
                    || pages >= MAXIMUM_MAP_RANGE_SIZE
                    || size_word & 0x7800_0000 != 0
                {
                    return Err(NpdmError::InvalidCapabilityValue);
                }
                let end = start
                    .checked_add(pages)
                    .ok_or(NpdmError::InvalidCapabilityValue)?;
                if end > 0x0100_0000 {
                    return Err(NpdmError::InvalidCapabilityValue);
                }
                index += 1;
            }
            CAPABILITY_MAP_PAGE => {}
            CAPABILITY_MAP_REGION => {
                if decode_map_region(word).iter().any(|(region, _)| *region > 3) {
                    return Err(NpdmError::InvalidCapabilityValue);
                }
            }
            CAPABILITY_INTERRUPT_PAIR => {}
            CAPABILITY_EMPTY => {
                if word != u32::MAX {
                    return Err(NpdmError::UnknownKernelCapability);
                }
            }
            _ => return Err(NpdmError::UnknownKernelCapability),
        }
        index += 1;
    }

    Ok(())
}

fn decode_map_region(word: u32) -> [(u8, bool); 3] {
    [
        (((word >> 11) & 0x3f) as u8, ((word >> 17) & 1) != 0),
        (((word >> 18) & 0x3f) as u8, ((word >> 24) & 1) != 0),
        (((word >> 25) & 0x3f) as u8, ((word >> 31) & 1) != 0),
    ]
}

fn map_region_is_allowed(candidate: u32, restrictions: &[u32]) -> bool {
    for (region, read_only) in decode_map_region(candidate) {
        if region == 0 {
            continue;
        }
        let mut allowed = false;
        for restriction in restrictions.iter().copied() {
            if capability_id(restriction) != CAPABILITY_MAP_REGION {
                continue;
            }
            for (allowed_region, allowed_read_only) in decode_map_region(restriction) {
                if allowed_region == region && (read_only || !allowed_read_only) {
                    allowed = true;
                    break;
                }
            }
            if allowed {
                break;
            }
        }
        if !allowed {
            return false;
        }
    }
    true
}

fn interrupt_id_is_allowed(id: u32, restrictions: &[u32]) -> bool {
    // 0x3ff in an ACI0 pair means that this slot requests no interrupt.
    // It is not an ACID wildcard and must never grant arbitrary IRQ access.
    if id == EMPTY_INTERRUPT_ID {
        return true;
    }
    restrictions.iter().copied().any(|restriction| {
        if capability_id(restriction) != CAPABILITY_INTERRUPT_PAIR {
            return false;
        }
        let first = (restriction >> 12) & 0x3ff;
        let second = (restriction >> 22) & 0x3ff;
        (first != EMPTY_INTERRUPT_ID && first == id)
            || (second != EMPTY_INTERRUPT_ID && second == id)
    })
}

fn map_range_is_allowed(
    start_word: u32,
    size_word: u32,
    restrictions: &[u32],
) -> bool {
    let start = (start_word >> 7) & 0x00ff_ffff;
    let size = (size_word >> 7) & 0x00ff_ffff;
    let start_flag = (start_word >> 31) & 1;
    let size_flag = (size_word >> 31) & 1;

    if size == 0 || size >= MAXIMUM_MAP_RANGE_SIZE {
        return false;
    }
    let Some(end) = start.checked_add(size) else {
        return false;
    };

    let mut index = 0usize;
    while index < restrictions.len() {
        let restriction_start_word = restrictions[index];
        if capability_id(restriction_start_word) != CAPABILITY_MAP_RANGE {
            index += 1;
            continue;
        }

        let Some(restriction_size_word) = restrictions.get(index + 1).copied() else {
            return false;
        };
        if capability_id(restriction_size_word) != CAPABILITY_MAP_RANGE {
            return false;
        }

        let restriction_start = (restriction_start_word >> 7) & 0x00ff_ffff;
        let restriction_size = (restriction_size_word >> 7) & 0x00ff_ffff;
        if restriction_size < MAXIMUM_MAP_RANGE_SIZE {
            if let Some(restriction_end) = restriction_start.checked_add(restriction_size) {
                let restriction_read_only = (restriction_start_word >> 31) & 1;
                let restriction_normal_memory = (restriction_size_word >> 31) & 1;
                // A read/write mapping cannot exceed an ACID read-only grant.
                // A read-only request is safe under either ACID permission.
                let permission_is_subset = start_flag == 1 || restriction_read_only == 0;
                if permission_is_subset
                    && size_flag == restriction_normal_memory
                    && restriction_start <= start
                    && start < restriction_end
                    && end <= restriction_end
                {
                    return true;
                }
            }
        }
        index += 2;
    }
    false
}

fn validate_kac_subset(
    process_words: &[u32],
    restriction_words: &[u32],
) -> Result<(), NpdmError> {
    validate_kac_descriptor_stream(process_words)?;
    validate_kac_descriptor_stream(restriction_words)?;
    let process_flags = unique_kernel_flags(process_words)?;
    let acid_flags = unique_kernel_flags(restriction_words)?;
    if !ranges_contained(process_flags, acid_flags) {
        return Err(NpdmError::AciKernelFlagsExceedAcid);
    }

    let mut index = 0usize;
    while index < process_words.len() {
        let word = process_words[index];
        let id = capability_id(word);
        match id {
            CAPABILITY_KERNEL_FLAGS => {}
            CAPABILITY_SYSCALL_MASK => {
                let syscall_index = (word >> 29) & 0x7;
                let syscall_mask = (word >> 5) & 0x00ff_ffff;
                let allowed_mask = restriction_words.iter().copied()
                    .find(|restriction| {
                        capability_id(*restriction) == CAPABILITY_SYSCALL_MASK
                            && ((restriction >> 29) & 0x7) == syscall_index
                    })
                    .map(|restriction| (restriction >> 5) & 0x00ff_ffff)
                    .unwrap_or(0);
                if syscall_mask & !allowed_mask != 0 {
                    return Err(NpdmError::AciCapabilityExceedsAcid);
                }
            }
            CAPABILITY_MAP_RANGE => {
                let next = process_words
                    .get(index + 1)
                    .copied()
                    .ok_or(NpdmError::InvalidCapabilityPair)?;
                if capability_id(next) != CAPABILITY_MAP_RANGE {
                    return Err(NpdmError::InvalidCapabilityPair);
                }
                if !map_range_is_allowed(word, next, restriction_words) {
                    return Err(NpdmError::AciCapabilityExceedsAcid);
                }
                index += 1;
            }
            CAPABILITY_MAP_PAGE => {
                if !find_matching_word(restriction_words, word) {
                    return Err(NpdmError::AciCapabilityExceedsAcid);
                }
            }
            CAPABILITY_MAP_REGION => {
                if !map_region_is_allowed(word, restriction_words) {
                    return Err(NpdmError::AciCapabilityExceedsAcid);
                }
            }
            CAPABILITY_INTERRUPT_PAIR => {
                let first = (word >> 12) & 0x3ff;
                let second = (word >> 22) & 0x3ff;
                if !interrupt_id_is_allowed(first, restriction_words)
                    || !interrupt_id_is_allowed(second, restriction_words)
                {
                    return Err(NpdmError::AciCapabilityExceedsAcid);
                }
            }
            CAPABILITY_APPLICATION_TYPE | CAPABILITY_KERNEL_VERSION => {
                if !find_matching_word(restriction_words, word) {
                    return Err(NpdmError::AciCapabilityExceedsAcid);
                }
            }
            CAPABILITY_HANDLE_TABLE => {
                let requested = (word >> 16) & 0x3ff;
                let allowed = restriction_words.iter().copied().any(|restriction| {
                    capability_id(restriction) == CAPABILITY_HANDLE_TABLE
                        && requested <= ((restriction >> 16) & 0x3ff)
                });
                if !allowed {
                    return Err(NpdmError::AciCapabilityExceedsAcid);
                }
            }
            CAPABILITY_DEBUG_FLAGS => {
                let requested_flags = (word >> 17) & 0x7;
                if requested_flags.count_ones() > 1 {
                    return Err(NpdmError::InvalidCapabilityValue);
                }
                let allowed = restriction_words.iter().copied().any(|restriction| {
                    capability_id(restriction) == CAPABILITY_DEBUG_FLAGS
                        && (restriction & word) == word
                });
                if !allowed {
                    return Err(NpdmError::AciCapabilityExceedsAcid);
                }
            }
            CAPABILITY_EMPTY => {}
            _ => return Err(NpdmError::UnknownKernelCapability),
        }
        index += 1;
    }
    Ok(())
}

fn parse_npdm_sections(image: &[u8]) -> Result<(&[u8], &[u8]), NpdmError> {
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
        || !contains_range(image.len(), acid_offset, acid_size, NPDM_HEADER_SIZE, ACID_HEADER_SIZE)
    {
        return Err(NpdmError::SectionOutOfBounds);
    }

    let aci_start = usize::try_from(aci_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let aci_end = aci_start.checked_add(usize::try_from(aci_size).map_err(|_| NpdmError::SectionOutOfBounds)?)
        .ok_or(NpdmError::SectionOutOfBounds)?;
    let acid_start = usize::try_from(acid_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let acid_end = acid_start.checked_add(usize::try_from(acid_size).map_err(|_| NpdmError::SectionOutOfBounds)?)
        .ok_or(NpdmError::SectionOutOfBounds)?;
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
    Ok((aci, acid))
}

/// Parses the process KAC list and validates every ACI0 descriptor against
/// the ACID restriction list. This is private so production callers can obtain
/// the capability set only through the retail-authenticated NPDM result.
fn parse_npdm_kernel_capabilities(
    image: &[u8],
) -> Result<NpdmKernelCapabilities, NpdmError> {
    let (aci, acid) = parse_npdm_sections(image)?;
    let process_words = read_kac_words(aci, ACI_HEADER_SIZE, 0x30, 0x34)?;
    let restriction_words = read_kac_words(acid, ACID_HEADER_SIZE, 0x230, 0x234)?;
    validate_kac_subset(&process_words, &restriction_words)?;
    Ok(NpdmKernelCapabilities {
        descriptors: process_words,
    })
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
pub fn parse_npdm_thread_affinity(image: &[u8]) -> Result<NpdmThreadAffinity, NpdmError> {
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

    Ok(NpdmThreadAffinity {
        core_mask,
        default_core_id: default_core,
        minimum_thread_priority: process_range.minimum_priority,
        maximum_thread_priority: process_range.maximum_priority,
        main_thread_priority: main_priority,
    })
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

    let affinity = parse_npdm_thread_affinity(&stable_image)?;
    let kernel_capabilities = parse_npdm_kernel_capabilities(&stable_image)?;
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
    let acid_kac_offset = read_u32(acid, 0x230).ok_or(NpdmError::InvalidKacLayout)?;
    let acid_kac_size = read_u32(acid, 0x234).ok_or(NpdmError::InvalidKacLayout)?;
    let acid_kac_end = u64::from(acid_kac_offset)
        .checked_add(u64::from(acid_kac_size))
        .ok_or(NpdmError::InvalidKacLayout)?;
    if acid_kac_end > signed_end as u64 {
        return Err(NpdmError::AcidKernelCapabilitiesNotSigned);
    }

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
        && MAXIMUM_MAP_RANGE_SIZE == 0x10_0000
        && CAPABILITY_DEBUG_FLAGS == 16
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

    fn syscall_mask(index: u32, mask: u32) -> u32 {
        0x0f | ((mask & 0x00ff_ffff) << 5) | ((index & 0x7) << 29)
    }

    fn map_range_with_flags(
        start: u32,
        size: u32,
        read_only: bool,
        normal_memory: bool,
    ) -> (u32, u32) {
        let read_only = if read_only { 1u32 } else { 0u32 };
        let normal_memory = if normal_memory { 1u32 } else { 0u32 };
        (
            0x3f | ((start & 0x00ff_ffff) << 7) | (read_only << 31),
            0x3f | ((size & 0x00ff_ffff) << 7) | (normal_memory << 31),
        )
    }

    fn map_range(start: u32, size: u32, flag: bool) -> (u32, u32) {
        map_range_with_flags(start, size, flag, flag)
    }

    fn map_page(address: u32) -> u32 {
        0x7f | ((address & 0x00ff_ffff) << 8)
    }

    fn map_region(
        region0: u32, read_only0: bool,
        region1: u32, read_only1: bool,
        region2: u32, read_only2: bool,
    ) -> u32 {
        0x3ff
            | ((region0 & 0x3f) << 11)
            | ((if read_only0 { 1u32 } else { 0u32 }) << 17)
            | ((region1 & 0x3f) << 18)
            | ((if read_only1 { 1u32 } else { 0u32 }) << 24)
            | ((region2 & 0x3f) << 25)
            | ((if read_only2 { 1u32 } else { 0u32 }) << 31)
    }

    fn interrupt_pair(first: u32, second: u32) -> u32 {
        0x7ff | ((first & 0x3ff) << 12) | ((second & 0x3ff) << 22)
    }

    fn application_type(value: u32) -> u32 {
        0x1fff | ((value & 0x7) << 14)
    }

    fn kernel_version(minor: u32, major: u32) -> u32 {
        0x3fff | ((minor & 0xf) << 15) | ((major & 0x1fff) << 19)
    }

    fn handle_table(size: u32) -> u32 {
        0x7fff | ((size & 0x3ff) << 16)
    }

    fn debug_flags(allow_debug: bool, force_debug_prod: bool, force_debug: bool) -> u32 {
        0xffff
            | ((if allow_debug { 1u32 } else { 0u32 }) << 17)
            | ((if force_debug_prod { 1u32 } else { 0u32 }) << 18)
            | ((if force_debug { 1u32 } else { 0u32 }) << 19)
    }

    fn structural_npdm_fixture(process: &[u32], restrictions: &[u32]) -> Vec<u8> {
        const ACID_OFFSET: usize = 0x80;
        const ACID_HEADER: usize = 0x240;
        const ACI_HEADER: usize = 0x40;
        let acid_size = ACID_HEADER + restrictions.len() * 4;
        let aci_offset = ACID_OFFSET + acid_size;
        let aci_size = ACI_HEADER + process.len() * 4;
        let mut image = vec![0u8; aci_offset + aci_size];

        put32(&mut image, 0, u32::from_le_bytes(*b"META"));
        image[0x0e] = 20;
        image[0x0f] = 2;
        put32(&mut image, 0x70, aci_offset as u32);
        put32(&mut image, 0x74, aci_size as u32);
        put32(&mut image, 0x78, ACID_OFFSET as u32);
        put32(&mut image, 0x7c, acid_size as u32);

        put32(&mut image, ACID_OFFSET + 0x200, u32::from_le_bytes(*b"ACID"));
        put32(&mut image, ACID_OFFSET + 0x230, ACID_HEADER as u32);
        put32(&mut image, ACID_OFFSET + 0x234, (restrictions.len() * 4) as u32);
        for (index, word) in restrictions.iter().copied().enumerate() {
            put32(&mut image, ACID_OFFSET + ACID_HEADER + index * 4, word);
        }

        put32(&mut image, aci_offset, u32::from_le_bytes(*b"ACI0"));
        put64(&mut image, aci_offset + 0x10, 0x0100_0000_0000_1234);
        put32(&mut image, aci_offset + 0x30, ACI_HEADER as u32);
        put32(&mut image, aci_offset + 0x34, (process.len() * 4) as u32);
        for (index, word) in process.iter().copied().enumerate() {
            put32(&mut image, aci_offset + ACI_HEADER + index * 4, word);
        }
        image
    }

    fn all_capability_fixture() -> (Vec<u32>, Vec<u32>) {
        let (process_range_start, process_range_size) = map_range(0x2000, 0x1000, false);
        let (acid_range_start, acid_range_size) = map_range(0x1000, 0x4000, false);
        let process = vec![
            kernel_flags(10, 30, 1, 2),
            syscall_mask(2, 1 << 5),
            process_range_start,
            process_range_size,
            map_page(0x1234),
            map_region(2, true, 3, true, 0, false),
            interrupt_pair(12, 13),
            application_type(2),
            kernel_version(3, 20),
            handle_table(256),
            debug_flags(true, false, false),
        ];
        let acid = vec![
            kernel_flags(4, 63, 0, 3),
            syscall_mask(2, 1 << 5),
            acid_range_start,
            acid_range_size,
            map_page(0x1234),
            map_region(3, true, 2, false, 0, false),
            interrupt_pair(12, 13),
            application_type(2),
            kernel_version(3, 20),
            handle_table(512),
            debug_flags(true, false, false),
        ];
        (process, acid)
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
    fn validates_all_supported_kac_classes_and_exposes_authenticated_policy() {
        let (process, restrictions) = all_capability_fixture();
        let image = structural_npdm_fixture(&process, &restrictions);
        let capabilities = parse_npdm_kernel_capabilities(&image).unwrap();

        assert_eq!(capabilities.descriptors(), process.as_slice());
        assert!(capabilities.allows_svc_id(53));
        assert!(!capabilities.allows_svc_id(52));
        assert!(!capabilities.allows_svc_id(192));
        assert!(capabilities.descriptors().iter().any(|word| capability_id(*word) == CAPABILITY_HANDLE_TABLE));
        assert!(capabilities.descriptors().iter().any(|word| capability_id(*word) == CAPABILITY_APPLICATION_TYPE));
        assert!(capabilities.allows_debug());
    }

    #[test]
    fn accepts_narrower_syscall_masks_than_signed_acid_allows() {
        let (process, mut restrictions) = all_capability_fixture();
        restrictions[1] = syscall_mask(2, (1 << 5) | (1 << 6));
        let image = structural_npdm_fixture(&process, &restrictions);
        let capabilities = parse_npdm_kernel_capabilities(&image).unwrap();
        assert!(capabilities.allows_svc_id(53));
        assert!(!capabilities.allows_svc_id(54));
    }

    #[test]
    fn rejects_interrupt_sentinel_as_an_acid_wildcard() {
        let (mut process, mut restrictions) = all_capability_fixture();
        process[6] = interrupt_pair(12, EMPTY_INTERRUPT_ID);
        restrictions[6] = interrupt_pair(EMPTY_INTERRUPT_ID, EMPTY_INTERRUPT_ID);
        let image = structural_npdm_fixture(&process, &restrictions);
        assert_eq!(
            parse_npdm_kernel_capabilities(&image).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        process[6] = interrupt_pair(EMPTY_INTERRUPT_ID, EMPTY_INTERRUPT_ID);
        let image = structural_npdm_fixture(&process, &restrictions);
        let capabilities = parse_npdm_kernel_capabilities(&image).unwrap();
        assert!(!capabilities.allows_interrupt_id(12));
    }

    #[test]
    fn enforces_map_range_read_only_subset_and_nonzero_size() {
        let (mut process, mut restrictions) = all_capability_fixture();
        let (start_ro, size_ro) = map_range_with_flags(0x2000, 0x1000, true, false);
        process[2] = start_ro;
        process[3] = size_ro;
        let image = structural_npdm_fixture(&process, &restrictions);
        assert!(parse_npdm_kernel_capabilities(&image).is_ok());

        let (start_rw, size_rw) = map_range_with_flags(0x2000, 0x1000, false, false);
        process[2] = start_rw;
        process[3] = size_rw;
        let (acid_start_ro, acid_size_ro) = map_range_with_flags(0x1000, 0x4000, true, false);
        restrictions[2] = acid_start_ro;
        restrictions[3] = acid_size_ro;
        let image = structural_npdm_fixture(&process, &restrictions);
        assert_eq!(
            parse_npdm_kernel_capabilities(&image).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        let (start, zero_size) = map_range(0x2000, 0, false);
        process[2] = start;
        process[3] = zero_size;
        let image = structural_npdm_fixture(&process, &restrictions);
        assert_eq!(
            parse_npdm_kernel_capabilities(&image).err(),
            Some(NpdmError::InvalidCapabilityValue)
        );
    }

    #[test]
    fn rejects_duplicate_banks_reserved_bits_and_invalid_region_types() {
        let (process, restrictions) = all_capability_fixture();

        let mut duplicate_bank = process.clone();
        duplicate_bank.push(syscall_mask(2, 1));
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&duplicate_bank, &restrictions)).err(),
            Some(NpdmError::InvalidCapabilityValue)
        );

        let mut duplicate_singleton = process.clone();
        duplicate_singleton.push(handle_table(128));
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&duplicate_singleton, &restrictions)).err(),
            Some(NpdmError::InvalidCapabilityValue)
        );

        let mut bad_handle_table = process.clone();
        bad_handle_table[9] |= 1 << 26;
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&bad_handle_table, &restrictions)).err(),
            Some(NpdmError::InvalidCapabilityValue)
        );

        let mut bad_application_type = process.clone();
        bad_application_type[7] |= 1 << 17;
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&bad_application_type, &restrictions)).err(),
            Some(NpdmError::InvalidCapabilityValue)
        );

        let mut bad_region = process.clone();
        bad_region[5] = map_region(4, false, 0, false, 0, false);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&bad_region, &restrictions)).err(),
            Some(NpdmError::InvalidCapabilityValue)
        );

        let mut bad_range_reserved = process.clone();
        bad_range_reserved[3] |= 1 << 27;
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&bad_range_reserved, &restrictions)).err(),
            Some(NpdmError::InvalidCapabilityValue)
        );
    }

    #[test]
    fn rejects_kac_escalation_for_each_restriction_family() {
        let (process, restrictions) = all_capability_fixture();

        let mut changed = process.clone();
        changed[1] = syscall_mask(2, (1 << 5) | (1 << 6));
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&changed, &restrictions)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        let mut changed = process.clone();
        let (start, size) = map_range(0x8000, 0x1000, false);
        changed[2] = start;
        changed[3] = size;
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&changed, &restrictions)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        let mut changed = process.clone();
        changed[4] = map_page(0x1235);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&changed, &restrictions)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        let mut changed = process.clone();
        changed[5] = map_region(2, true, 3, false, 0, false);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&changed, &restrictions)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        let mut changed = process.clone();
        changed[6] = interrupt_pair(12, 14);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&changed, &restrictions)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        let mut changed = process.clone();
        changed[7] = application_type(3);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&changed, &restrictions)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        let mut changed = process.clone();
        changed[8] = kernel_version(4, 20);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&changed, &restrictions)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        let mut changed = process.clone();
        changed[9] = handle_table(513);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&changed, &restrictions)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );

        let mut changed = process.clone();
        changed[10] = debug_flags(false, true, false);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&changed, &restrictions)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
        );
    }

    #[test]
    fn rejects_unknown_debug_and_malformed_paired_kac_descriptors() {
        let (process, restrictions) = all_capability_fixture();

        let mut unknown = process.clone();
        unknown.push((1 << 17) - 1);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&unknown, &restrictions)).err(),
            Some(NpdmError::UnknownKernelCapability)
        );

        let mut invalid_debug = process.clone();
        invalid_debug[10] = debug_flags(true, true, false);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&invalid_debug, &restrictions)).err(),
            Some(NpdmError::InvalidCapabilityValue)
        );

        let mut missing_map_range_word = process.clone();
        missing_map_range_word.remove(3);
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&missing_map_range_word, &restrictions)).err(),
            Some(NpdmError::InvalidCapabilityPair)
        );

        let mut malformed_restriction = restrictions.clone();
        malformed_restriction.pop();
        assert_eq!(
            parse_npdm_kernel_capabilities(&structural_npdm_fixture(&process, &malformed_restriction)).err(),
            Some(NpdmError::AciCapabilityExceedsAcid)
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
        assert_eq!(authenticated.kernel_capabilities().descriptors().len(), 1);
        assert!(!authenticated.kernel_capabilities().allows_svc_id(0));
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
    fn rejects_nonproduction_acid_bad_signed_extent_and_unsigned_kac() {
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
            Some(NpdmError::AcidKernelCapabilitiesNotSigned)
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
