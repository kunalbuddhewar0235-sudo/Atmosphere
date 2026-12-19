//! Bounded Rust NPDM parsing and ACID authentication.
//!
//! The structural parser extracts the process core/priority policy from META,
//! ACI0 and ACID KernelFlags. The retail authenticator additionally verifies
//! the ACID RSA-2048/PSS/SHA-256 signature, production flag, signed KAC extent,
//! ACI0 program-ID authorization, and all supported ACI0 KAC permissions
//! against the signed ACID capability restrictions. Unknown ACI0 capabilities
//! fail closed instead of being silently ignored.
//!
//! The returned AuthenticatedNpdmMetadata is an opaque capability: its fields
//! are private and the only production constructor is authenticate_retail_npdm.
//! It authenticates ACID metadata and validates every supported ACI0 kernel
//! capability against signed ACID KAC policy. It does not authenticate the
//! containing NCA or ticket, validate FAC/SAC access lists, or create a process.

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
    AcidKernelFlagsNotSigned,
    NonProductionAcid,
    ProgramIdOutsideAcidRange,
    SignatureVerificationFailed,
    UnknownKernelCapability,
    KernelCapabilityExceedsAcid,
    DuplicateKernelCapability,
    DuplicateSyscallMask,
    InvalidMapRangeCapability,
    InvalidMapRegionCapability,
    InvalidDebugFlagsCapability,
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

/// Kernel capability descriptor kinds understood by the Rust guest policy
/// validator. Unknown ACI0 descriptors fail closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NpdmKernelCapabilityKind {
    CorePriority = 3,
    SyscallMask = 4,
    MapRange = 6,
    MapPage = 7,
    MapRegion = 10,
    InterruptPair = 11,
    ApplicationType = 13,
    KernelVersion = 14,
    HandleTable = 15,
    DebugFlags = 16,
}

/// An ACI0 kernel capability validated as a subset of signed ACID KAC policy.
/// Its fields are private; it can only be obtained through retail NPDM auth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthenticatedKernelCapability {
    kind: NpdmKernelCapabilityKind,
    raw_value: u32,
}

impl AuthenticatedKernelCapability {
    pub fn kind(&self) -> NpdmKernelCapabilityKind {
        self.kind
    }

    pub fn raw_value(&self) -> u32 {
        self.raw_value
    }
}

/// Opaque result proving that a supported retail ACID signature and the
/// relevant signed authorization checks passed. It cannot be fabricated by
/// constructing raw affinity fields outside this module.
pub struct AuthenticatedNpdmMetadata {
    thread_affinity: NpdmThreadAffinity,
    program_id: u64,
    signature_key_generation: u32,
    kernel_capabilities: Vec<AuthenticatedKernelCapability>,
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

    /// Returns only ACI0 KAC descriptors proven to be authorized by the
    /// signed ACID restrictions. MapRange pairs appear as two adjacent entries.
    pub fn kernel_capabilities(&self) -> &[AuthenticatedKernelCapability] {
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


const KAC_CAPABILITY_PADDING: u32 = u32::MAX;
const KAC_CAPABILITY_MAP_RANGE: u32 = 6;
const KAC_CAPABILITY_CORE_PRIORITY: u32 = 3;
const KAC_CAPABILITY_SYSCALL_MASK: u32 = 4;
const KAC_CAPABILITY_MAP_PAGE: u32 = 7;
const KAC_CAPABILITY_MAP_REGION: u32 = 10;
const KAC_CAPABILITY_INTERRUPT_PAIR: u32 = 11;
const KAC_CAPABILITY_APPLICATION_TYPE: u32 = 13;
const KAC_CAPABILITY_KERNEL_VERSION: u32 = 14;
const KAC_CAPABILITY_HANDLE_TABLE: u32 = 15;
const KAC_CAPABILITY_DEBUG_FLAGS: u32 = 16;
const KAC_MAP_RANGE_MAXIMUM_PAGES: u32 = 1 << 20;
const KAC_PHYSICAL_ADDRESS_PAGE_LIMIT: u32 = 1 << 24;
const KAC_EMPTY_INTERRUPT_ID: u32 = 0x3ff;

/// Atmosphere encodes the capability ID as the number of consecutive low
/// one-bits. A full all-ones word is the padding descriptor (ID 32).
fn kernel_capability_id(raw: u32) -> u32 {
    (!raw).trailing_zeros()
}

fn kernel_capability_kind(raw: u32) -> Option<NpdmKernelCapabilityKind> {
    match kernel_capability_id(raw) {
        KAC_CAPABILITY_CORE_PRIORITY => Some(NpdmKernelCapabilityKind::CorePriority),
        KAC_CAPABILITY_SYSCALL_MASK => Some(NpdmKernelCapabilityKind::SyscallMask),
        KAC_CAPABILITY_MAP_RANGE => Some(NpdmKernelCapabilityKind::MapRange),
        KAC_CAPABILITY_MAP_PAGE => Some(NpdmKernelCapabilityKind::MapPage),
        KAC_CAPABILITY_MAP_REGION => Some(NpdmKernelCapabilityKind::MapRegion),
        KAC_CAPABILITY_INTERRUPT_PAIR => Some(NpdmKernelCapabilityKind::InterruptPair),
        KAC_CAPABILITY_APPLICATION_TYPE => Some(NpdmKernelCapabilityKind::ApplicationType),
        KAC_CAPABILITY_KERNEL_VERSION => Some(NpdmKernelCapabilityKind::KernelVersion),
        KAC_CAPABILITY_HANDLE_TABLE => Some(NpdmKernelCapabilityKind::HandleTable),
        KAC_CAPABILITY_DEBUG_FLAGS => Some(NpdmKernelCapabilityKind::DebugFlags),
        _ => None,
    }
}

fn parse_kac_words(
    section: &[u8],
    header_size: usize,
    offset_field: usize,
    size_field: usize,
) -> Result<Vec<u32>, NpdmError> {
    if section.len() < header_size
        || offset_field > header_size
        || header_size - offset_field < 4
        || size_field > header_size
        || header_size - size_field < 4
    {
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
    let mut words = Vec::new();
    words.try_reserve_exact(count).map_err(|_| NpdmError::AllocationFailure)?;
    for index in 0..count {
        let at = start
            .checked_add(index.checked_mul(4).ok_or(NpdmError::InvalidKacLayout)?)
            .ok_or(NpdmError::InvalidKacLayout)?;
        words.push(read_u32(section, at).ok_or(NpdmError::InvalidKacLayout)?);
    }
    Ok(words)
}

fn validate_map_range_pair_layout(words: &[u32]) -> Result<(), NpdmError> {
    let mut index = 0usize;
    while index < words.len() {
        if kernel_capability_id(words[index]) == KAC_CAPABILITY_MAP_RANGE {
            if index + 1 >= words.len()
                || kernel_capability_id(words[index + 1]) != KAC_CAPABILITY_MAP_RANGE
            {
                return Err(NpdmError::InvalidMapRangeCapability);
            }
            index += 2;
        } else {
            index += 1;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct MapRangeDescriptor {
    start_page: u32,
    read_only: bool,
    page_count: u32,
    normal_memory: bool,
}

fn decode_map_range_pair(
    first: u32,
    second: u32,
    validate_request: bool,
) -> Result<MapRangeDescriptor, NpdmError> {
    let start_page = (first >> 7) & 0x00ff_ffff;
    let read_only = (first >> 31) != 0;
    let page_count = (second >> 7) & 0x000f_ffff;
    let reserved = (second >> 27) & 0x0f;
    let normal_memory = (second >> 31) != 0;

    if reserved != 0 || (validate_request && page_count == 0) {
        return Err(NpdmError::InvalidMapRangeCapability);
    }
    let end_page = start_page
        .checked_add(page_count)
        .ok_or(NpdmError::InvalidMapRangeCapability)?;
    if validate_request && end_page > KAC_PHYSICAL_ADDRESS_PAGE_LIMIT {
        return Err(NpdmError::InvalidMapRangeCapability);
    }

    Ok(MapRangeDescriptor {
        start_page,
        read_only,
        page_count,
        normal_memory,
    })
}

fn map_range_is_authorized(
    first: u32,
    second: u32,
    acid_words: &[u32],
) -> Result<bool, NpdmError> {
    let requested = decode_map_range_pair(first, second, true)?;
    let requested_end = requested
        .start_page
        .checked_add(requested.page_count)
        .ok_or(NpdmError::InvalidMapRangeCapability)?;

    let mut index = 0usize;
    while index < acid_words.len() {
        if kernel_capability_id(acid_words[index]) != KAC_CAPABILITY_MAP_RANGE {
            index += 1;
            continue;
        }
        if index + 1 >= acid_words.len()
            || kernel_capability_id(acid_words[index + 1]) != KAC_CAPABILITY_MAP_RANGE
        {
            return Err(NpdmError::InvalidMapRangeCapability);
        }

        let restriction = decode_map_range_pair(
            acid_words[index],
            acid_words[index + 1],
            false,
        )?;
        let restriction_end = restriction
            .start_page
            .checked_add(restriction.page_count)
            .ok_or(NpdmError::InvalidMapRangeCapability)?;

        // Match Atmosphère's loader policy: the mapping mode and read-only
        // state must be identical, and the requested interval must be wholly
        // contained in one signed ACID interval.
        if restriction.page_count < KAC_MAP_RANGE_MAXIMUM_PAGES
            && requested.read_only == restriction.read_only
            && requested.normal_memory == restriction.normal_memory
            && restriction.start_page <= requested.start_page
            && requested.start_page <= restriction_end
            && requested_end <= restriction_end
        {
            return Ok(true);
        }
        index += 2;
    }
    Ok(false)
}

fn decode_map_region_slot(raw: u32, slot: usize) -> Result<(u32, bool), NpdmError> {
    let shift = 11usize
        .checked_add(slot.checked_mul(7).ok_or(NpdmError::InvalidMapRegionCapability)?)
        .ok_or(NpdmError::InvalidMapRegionCapability)?;
    let region = (raw >> shift) & 0x3f;
    let read_only = ((raw >> (shift + 6)) & 1) != 0;
    if region > 3 {
        return Err(NpdmError::InvalidMapRegionCapability);
    }
    Ok((region, read_only))
}

fn map_region_is_authorized(
    requested: u32,
    acid_words: &[u32],
) -> Result<bool, NpdmError> {
    for requested_slot in 0..3 {
        let (region, read_only) = decode_map_region_slot(requested, requested_slot)?;
        if region == 0 {
            continue;
        }

        let mut allowed = false;
        for &restriction in acid_words {
            if kernel_capability_id(restriction) != KAC_CAPABILITY_MAP_REGION {
                continue;
            }
            for restriction_slot in 0..3 {
                let (restriction_region, restriction_read_only) =
                    decode_map_region_slot(restriction, restriction_slot)?;
                if restriction_region == region && (read_only || !restriction_read_only) {
                    allowed = true;
                    break;
                }
            }
            if allowed {
                break;
            }
        }
        if !allowed {
            return Ok(false);
        }
    }
    Ok(true)
}

fn interrupt_id_is_authorized(id: u32, acid_words: &[u32]) -> bool {
    acid_words.iter().any(|&restriction| {
        if kernel_capability_id(restriction) != KAC_CAPABILITY_INTERRUPT_PAIR {
            return false;
        }
        let first = (restriction >> 12) & 0x3ff;
        let second = (restriction >> 22) & 0x3ff;
        (first == KAC_EMPTY_INTERRUPT_ID && second == KAC_EMPTY_INTERRUPT_ID)
            || first == id
            || second == id
    })
}

fn capability_has_exact_value(raw: u32, kind: u32, acid_words: &[u32]) -> bool {
    acid_words.iter().any(|&restriction| {
        kernel_capability_id(restriction) == kind && restriction == raw
    })
}

/// Validates every ACI0 KAC descriptor against the signed ACID KAC policy.
/// The result is retained only inside AuthenticatedNpdmMetadata and is exposed
/// read-only after retail ACID signature verification.
fn validate_kernel_capabilities(
    aci_words: &[u32],
    acid_words: &[u32],
) -> Result<Vec<AuthenticatedKernelCapability>, NpdmError> {
    validate_map_range_pair_layout(aci_words)?;
    validate_map_range_pair_layout(acid_words)?;

    let mut authenticated = Vec::new();
    authenticated
        .try_reserve_exact(aci_words.len())
        .map_err(|_| NpdmError::AllocationFailure)?;

    let mut initialize_once = 0u32;
    let mut syscall_indices = 0u8;
    let initialize_once_ids = (1u32 << KAC_CAPABILITY_CORE_PRIORITY)
        | (1u32 << KAC_CAPABILITY_APPLICATION_TYPE)
        | (1u32 << KAC_CAPABILITY_KERNEL_VERSION)
        | (1u32 << KAC_CAPABILITY_HANDLE_TABLE)
        | (1u32 << KAC_CAPABILITY_DEBUG_FLAGS);

    let mut index = 0usize;
    while index < aci_words.len() {
        let raw = aci_words[index];
        let id = kernel_capability_id(raw);
        if id == 32 {
            index += 1;
            continue;
        }

        let kind = kernel_capability_kind(raw).ok_or(NpdmError::UnknownKernelCapability)?;
        if (initialize_once_ids & (1u32 << id)) != 0 {
            let bit = 1u32 << id;
            if (initialize_once & bit) != 0 {
                return Err(NpdmError::DuplicateKernelCapability);
            }
            initialize_once |= bit;
        }

        match id {
            KAC_CAPABILITY_CORE_PRIORITY => {
                let requested = CorePriorityRange {
                    maximum_priority: ((raw >> 4) & 0x3f) as u8,
                    minimum_priority: ((raw >> 10) & 0x3f) as u8,
                    minimum_core: ((raw >> 16) & 0xff) as u8,
                    maximum_core: ((raw >> 24) & 0xff) as u8,
                };
                let restriction = acid_words
                    .iter()
                    .copied()
                    .find(|value| kernel_capability_id(*value) == KAC_CAPABILITY_CORE_PRIORITY)
                    .ok_or(NpdmError::KernelCapabilityExceedsAcid)?;
                let allowed = CorePriorityRange {
                    maximum_priority: ((restriction >> 4) & 0x3f) as u8,
                    minimum_priority: ((restriction >> 10) & 0x3f) as u8,
                    minimum_core: ((restriction >> 16) & 0xff) as u8,
                    maximum_core: ((restriction >> 24) & 0xff) as u8,
                };
                if !ranges_contained(requested, allowed) {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
            }
            KAC_CAPABILITY_SYSCALL_MASK => {
                let mask = (raw >> 5) & 0x00ff_ffff;
                let syscall_index = ((raw >> 29) & 0x7) as u8;
                let index_flag = 1u8 << syscall_index;
                if (syscall_indices & index_flag) != 0 {
                    return Err(NpdmError::DuplicateSyscallMask);
                }
                syscall_indices |= index_flag;
                let exact_match = acid_words.iter().any(|&restriction| {
                    kernel_capability_id(restriction) == KAC_CAPABILITY_SYSCALL_MASK
                        && ((restriction >> 5) & 0x00ff_ffff) == mask
                        && ((restriction >> 29) & 0x7) as u8 == syscall_index
                });
                if !exact_match {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
            }
            KAC_CAPABILITY_MAP_RANGE => {
                let second = *aci_words
                    .get(index + 1)
                    .ok_or(NpdmError::InvalidMapRangeCapability)?;
                if !map_range_is_authorized(raw, second, acid_words)? {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
                authenticated.push(AuthenticatedKernelCapability { kind, raw_value: raw });
                let second_kind = NpdmKernelCapabilityKind::MapRange;
                authenticated.push(AuthenticatedKernelCapability {
                    kind: second_kind,
                    raw_value: second,
                });
                index += 2;
                continue;
            }
            KAC_CAPABILITY_MAP_PAGE => {
                if !capability_has_exact_value(raw, KAC_CAPABILITY_MAP_PAGE, acid_words) {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
            }
            KAC_CAPABILITY_MAP_REGION => {
                if !map_region_is_authorized(raw, acid_words)? {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
            }
            KAC_CAPABILITY_INTERRUPT_PAIR => {
                let first = (raw >> 12) & 0x3ff;
                let second = (raw >> 22) & 0x3ff;
                if !interrupt_id_is_authorized(first, acid_words)
                    || !interrupt_id_is_authorized(second, acid_words)
                {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
            }
            KAC_CAPABILITY_APPLICATION_TYPE => {
                if raw >> 17 != 0
                    || !capability_has_exact_value(raw, KAC_CAPABILITY_APPLICATION_TYPE, acid_words)
                {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
            }
            KAC_CAPABILITY_KERNEL_VERSION => {
                let major = (raw >> 19) & 0x1fff;
                if major == 0
                    || !capability_has_exact_value(raw, KAC_CAPABILITY_KERNEL_VERSION, acid_words)
                {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
            }
            KAC_CAPABILITY_HANDLE_TABLE => {
                if ((raw >> 26) & 0x3f) != 0 {
                    return Err(NpdmError::InvalidKacLayout);
                }
                let requested_size = (raw >> 16) & 0x3ff;
                let allowed = acid_words.iter().any(|&restriction| {
                    kernel_capability_id(restriction) == KAC_CAPABILITY_HANDLE_TABLE
                        && requested_size <= ((restriction >> 16) & 0x3ff)
                });
                if !allowed {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
            }
            KAC_CAPABILITY_DEBUG_FLAGS => {
                if raw >> 20 != 0 {
                    return Err(NpdmError::InvalidDebugFlagsCapability);
                }
                let flags = (raw >> 17) & 0x7;
                if flags.count_ones() > 1 {
                    return Err(NpdmError::InvalidDebugFlagsCapability);
                }
                let allowed = acid_words.iter().any(|&restriction| {
                    if kernel_capability_id(restriction) != KAC_CAPABILITY_DEBUG_FLAGS {
                        return false;
                    }
                    let allowed_flags = (restriction >> 17) & 0x7;
                    (flags & !allowed_flags) == 0
                });
                if !allowed {
                    return Err(NpdmError::KernelCapabilityExceedsAcid);
                }
            }
            _ => return Err(NpdmError::UnknownKernelCapability),
        }

        authenticated.push(AuthenticatedKernelCapability { kind, raw_value: raw });
        index += 1;
    }

    Ok(authenticated)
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
        return Err(NpdmError::AcidKernelFlagsNotSigned);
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

    let aci_size = read_u32(&stable_image, 0x74).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_len = usize::try_from(aci_size).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let aci_end = aci_start.checked_add(aci_len).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci = stable_image
        .get(aci_start..aci_end)
        .ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_kac = parse_kac_words(aci, ACI_HEADER_SIZE, 0x30, 0x34)?;
    let acid_kac = parse_kac_words(acid, ACID_HEADER_SIZE, 0x230, 0x234)?;
    let kernel_capabilities = validate_kernel_capabilities(&aci_kac, &acid_kac)?;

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


    fn capability_tag(id: u32) -> u32 {
        (1u32 << id) - 1
    }

    fn syscall_capability(index: u32, mask: u32) -> u32 {
        capability_tag(KAC_CAPABILITY_SYSCALL_MASK) | ((mask & 0x00ff_ffff) << 5) | ((index & 7) << 29)
    }

    fn map_range_start(start: u32, read_only: bool) -> u32 {
        capability_tag(KAC_CAPABILITY_MAP_RANGE)
            | ((start & 0x00ff_ffff) << 7)
            | ((if read_only { 1u32 } else { 0u32 }) << 31)
    }

    fn map_range_size(pages: u32, normal: bool) -> u32 {
        capability_tag(KAC_CAPABILITY_MAP_RANGE)
            | ((pages & 0x000f_ffff) << 7)
            | ((if normal { 1u32 } else { 0u32 }) << 31)
    }

    fn map_page_capability(address: u32) -> u32 {
        capability_tag(KAC_CAPABILITY_MAP_PAGE) | ((address & 0x00ff_ffff) << 8)
    }

    fn map_region_capability(regions: [(u32, bool); 3]) -> u32 {
        let mut raw = capability_tag(KAC_CAPABILITY_MAP_REGION);
        for (slot, (region, read_only)) in regions.into_iter().enumerate() {
            let shift = 11 + slot as u32 * 7;
            raw |= (region & 0x3f) << shift;
            raw |= (if read_only { 1u32 } else { 0u32 }) << (shift + 6);
        }
        raw
    }

    fn interrupt_pair_capability(first: u32, second: u32) -> u32 {
        capability_tag(KAC_CAPABILITY_INTERRUPT_PAIR)
            | ((first & 0x3ff) << 12)
            | ((second & 0x3ff) << 22)
    }

    fn application_type_capability(value: u32) -> u32 {
        capability_tag(KAC_CAPABILITY_APPLICATION_TYPE) | ((value & 7) << 14)
    }

    fn kernel_version_capability(major: u32, minor: u32) -> u32 {
        capability_tag(KAC_CAPABILITY_KERNEL_VERSION)
            | ((minor & 0xf) << 15)
            | ((major & 0x1fff) << 19)
    }

    fn handle_table_capability(size: u32) -> u32 {
        capability_tag(KAC_CAPABILITY_HANDLE_TABLE) | ((size & 0x3ff) << 16)
    }

    fn debug_flags_capability(flags: u32) -> u32 {
        capability_tag(KAC_CAPABILITY_DEBUG_FLAGS) | ((flags & 7) << 17)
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
        assert_eq!(authenticated.kernel_capabilities().len(), 1);
        assert_eq!(
            authenticated.kernel_capabilities()[0].kind(),
            NpdmKernelCapabilityKind::CorePriority
        );
        assert_eq!(
            authenticated.kernel_capabilities()[0].raw_value(),
            kernel_flags(10, 30, 1, 2)
        );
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
    fn authorizes_supported_kernel_capabilities_only_within_signed_acid() {
        let core = kernel_flags(4, 63, 0, 3);
        let aci = vec![
            core,
            syscall_capability(0, 0b1011),
            map_range_start(0x180, true),
            map_range_size(0x10, false),
            map_page_capability(0x1234),
            map_region_capability([(1, true), (0, false), (0, false)]),
            interrupt_pair_capability(5, 6),
            application_type_capability(3),
            kernel_version_capability(13, 2),
            handle_table_capability(64),
            debug_flags_capability(1),
        ];
        let acid = vec![
            kernel_flags(4, 63, 0, 3),
            syscall_capability(0, 0b1011),
            map_range_start(0x100, true),
            map_range_size(0x100, false),
            map_page_capability(0x1234),
            map_region_capability([(1, false), (2, true), (0, false)]),
            interrupt_pair_capability(5, 6),
            application_type_capability(3),
            kernel_version_capability(13, 2),
            handle_table_capability(128),
            debug_flags_capability(1),
        ];

        let authenticated = validate_kernel_capabilities(&aci, &acid).unwrap();
        assert_eq!(authenticated.len(), aci.len());
        assert_eq!(authenticated[0].kind(), NpdmKernelCapabilityKind::CorePriority);
        assert_eq!(authenticated[1].kind(), NpdmKernelCapabilityKind::SyscallMask);
        assert_eq!(authenticated[2].kind(), NpdmKernelCapabilityKind::MapRange);
        assert_eq!(authenticated[3].raw_value(), aci[3]);
        assert_eq!(authenticated[9].kind(), NpdmKernelCapabilityKind::HandleTable);
    }

    #[test]
    fn rejects_kernel_capability_escalation_across_all_supported_classes() {
        let core = kernel_flags(4, 63, 0, 3);
        let acid = vec![
            core,
            syscall_capability(0, 0b0011),
            map_range_start(0x100, true),
            map_range_size(0x20, false),
            map_page_capability(0x1234),
            map_region_capability([(1, true), (0, false), (0, false)]),
            interrupt_pair_capability(5, 6),
            application_type_capability(2),
            kernel_version_capability(13, 2),
            handle_table_capability(32),
            debug_flags_capability(1),
        ];

        let requests = [
            vec![core, syscall_capability(0, 0b0111)],
            vec![core, map_range_start(0x100, true), map_range_size(0x21, false)],
            vec![core, map_page_capability(0x1235)],
            vec![core, map_region_capability([(1, false), (0, false), (0, false)])],
            vec![core, interrupt_pair_capability(5, 7)],
            vec![core, application_type_capability(3)],
            vec![core, kernel_version_capability(14, 2)],
            vec![core, handle_table_capability(33)],
            vec![core, debug_flags_capability(2)],
        ];
        for request in requests {
            assert_eq!(
                validate_kernel_capabilities(&request, &acid).err(),
                Some(NpdmError::KernelCapabilityExceedsAcid)
            );
        }
    }

    #[test]
    fn rejects_malformed_and_duplicate_kernel_capability_descriptors() {
        let core = kernel_flags(4, 63, 0, 3);
        let acid = vec![core];

        assert_eq!(
            validate_kernel_capabilities(&[core, 0x1], &acid).err(),
            Some(NpdmError::UnknownKernelCapability)
        );
        assert_eq!(
            validate_kernel_capabilities(&[core, core], &acid).err(),
            Some(NpdmError::DuplicateKernelCapability)
        );
        assert_eq!(
            validate_kernel_capabilities(
                &[core, syscall_capability(0, 1), syscall_capability(0, 2)],
                &[
                    core,
                    syscall_capability(0, 1),
                    syscall_capability(0, 2),
                ],
            )
            .err(),
            Some(NpdmError::DuplicateSyscallMask)
        );
        assert_eq!(
            validate_kernel_capabilities(&[core, map_range_start(0x100, false)], &acid).err(),
            Some(NpdmError::InvalidMapRangeCapability)
        );
        assert_eq!(
            validate_kernel_capabilities(
                &[core, map_range_start(0x100, false), map_range_size(0, true)],
                &[core, map_range_start(0x100, false), map_range_size(0x100, true)],
            )
            .err(),
            Some(NpdmError::InvalidMapRangeCapability)
        );
        assert_eq!(
            validate_kernel_capabilities(&[core, map_region_capability([(4, false), (0, false), (0, false)])], &acid).err(),
            Some(NpdmError::InvalidMapRegionCapability)
        );
        assert_eq!(
            validate_kernel_capabilities(&[core, debug_flags_capability(3)], &[core, debug_flags_capability(7)]).err(),
            Some(NpdmError::InvalidDebugFlagsCapability)
        );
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
