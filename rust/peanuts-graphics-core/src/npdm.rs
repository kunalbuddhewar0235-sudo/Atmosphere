//! Bounded Rust NPDM parsing and ACID authentication.
//!
//! The structural parser extracts the process core/priority policy from META,
//! ACI0 and ACID KernelFlags. The retail authenticator additionally verifies
//! the ACID RSA-2048/PSS/SHA-256 signature, production flag, signed KernelFlags
//! extent, and ACI0 program ID authorization against the signed ACID range.
//!
//! The returned AuthenticatedNpdmMetadata is an opaque capability: its fields
//! are private and the only production constructor is authenticate_retail_npdm.
//! It authenticates ACID metadata only. It does not authenticate the containing
//! NCA, ticket, all NPDM capability classes, or a complete Horizon process.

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
    UnknownKernelCapability(u8),
    InvalidKernelCapability,
    KernelCapabilityNotAuthorized,
    InvalidMapRangeCapability,
    InvalidFacLayout,
    UnsupportedFacOwnerPolicy,
    InvalidSacLayout,
    DuplicateServiceAccess,
    AciServiceNotAuthorized { index: usize },
    AcidAccessControlNotSigned,
}

/// A service requested by ACI0 and authorized by the signed ACID SAC.
/// This is policy metadata for the guest service manager, not a host service
/// handle or permission to bypass the emulator's service allow-list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NpdmServiceAccess {
    name: String,
    is_server: bool,
}

impl NpdmServiceAccess {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_server(&self) -> bool {
        self.is_server
    }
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

/// Memory region identifiers defined by the retail kernel capability encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum KernelMemoryRegion {
    None = 0,
    KernelTraceBuffer = 1,
    OnMemoryBootImage = 2,
    DeviceTreeBlob = 3,
}

/// One authorized memory-region mapping policy carried by a MapRegion descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelMemoryRegionGrant {
    pub region: KernelMemoryRegion,
    pub read_only: bool,
}

/// A decoded ACI0 kernel-capability descriptor that has been validated against
/// the signed ACID restrictions. This is policy metadata, not a grant to map
/// arbitrary host memory or bypass the emulator's own safety checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KernelCapability {
    KernelFlags {
        minimum_thread_priority: u8,
        maximum_thread_priority: u8,
        minimum_core_id: u8,
        maximum_core_id: u8,
    },
    SyscallMask {
        index: u8,
        mask: u32,
    },
    MapRange {
        address_size: u32,
        flag: bool,
        next_address_size: u32,
        next_flag: bool,
    },
    MapPage {
        address: u32,
    },
    MapRegion {
        regions: [KernelMemoryRegionGrant; 3],
    },
    InterruptPair {
        first: u16,
        second: u16,
    },
    ApplicationType(u8),
    KernelVersion {
        major: u16,
        minor: u8,
    },
    HandleTableSize(u16),
    DebugFlags {
        allow_debug: bool,
        force_debug_prod: bool,
        force_debug: bool,
    },
}

/// Opaque result proving that a supported retail ACID signature and the
/// relevant signed authorization checks passed. It cannot be fabricated by
/// constructing raw affinity fields outside this module.
pub struct AuthenticatedNpdmMetadata {
    thread_affinity: NpdmThreadAffinity,
    program_id: u64,
    signature_key_generation: u32,
    kernel_capabilities: Vec<KernelCapability>,
    filesystem_permissions: u64,
    services: Vec<NpdmServiceAccess>,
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

    /// Kernel capabilities requested by ACI0 and authorized by the signed ACID.
    pub fn kernel_capabilities(&self) -> &[KernelCapability] {
        &self.kernel_capabilities
    }

    /// ACI0 filesystem rights intersected with the signed ACID maximum.
    /// These bits are policy input; the runtime must still apply its own
    /// platform and debug-mode restrictions before servicing filesystem APIs.
    pub fn filesystem_permissions(&self) -> u64 {
        self.filesystem_permissions
    }

    /// Only the service requests in ACI0 which matched signed ACID SAC entries.
    pub fn services(&self) -> &[NpdmServiceAccess] {
        &self.services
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


const ACI_FAC_HEADER_SIZE: usize = 0x1c;
const ACID_FAC_HEADER_SIZE: usize = 0x2c;
const ACI_FAC_OFFSET_FIELD: usize = 0x20;
const ACI_FAC_SIZE_FIELD: usize = 0x24;
const ACI_SAC_OFFSET_FIELD: usize = 0x28;
const ACI_SAC_SIZE_FIELD: usize = 0x2c;
const ACID_FAC_OFFSET_FIELD: usize = 0x220;
const ACID_FAC_SIZE_FIELD: usize = 0x224;
const ACID_SAC_OFFSET_FIELD: usize = 0x228;
const ACID_SAC_SIZE_FIELD: usize = 0x22c;
const ACID_KAC_OFFSET_FIELD: usize = 0x230;
const ACID_KAC_SIZE_FIELD: usize = 0x234;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedAccessPolicy {
    filesystem_permissions: u64,
    services: Vec<NpdmServiceAccess>,
}

/// Resolve one bounded section-relative region. An offset/size pair of zero
/// represents an absent optional region; partially specified pairs are invalid.
fn checked_region<'a>(
    section: &'a [u8],
    offset_field: usize,
    size_field: usize,
    minimum_offset: usize,
    error: NpdmError,
) -> Result<&'a [u8], NpdmError> {
    let offset = read_u32(section, offset_field).ok_or(error)?;
    let size = read_u32(section, size_field).ok_or(error)?;
    if offset == 0 && size == 0 {
        return Ok(&[]);
    }
    if offset == 0 || size == 0 {
        return Err(error);
    }
    let start = usize::try_from(offset).map_err(|_| error)?;
    let length = usize::try_from(size).map_err(|_| error)?;
    if start < minimum_offset || start > section.len() || length > section.len() - start {
        return Err(error);
    }
    section.get(start..start + length).ok_or(error)
}

/// Parse the fixed ACI0 filesystem-access data header. Owner records are
/// rejected until the owner-ID/accessibility intersection is fully modelled.
/// Empty optional FAC means no filesystem rights.
fn parse_aci_fac(bytes: &[u8]) -> Result<u64, NpdmError> {
    if bytes.is_empty() {
        return Ok(0);
    }
    if bytes.len() != ACI_FAC_HEADER_SIZE
        || bytes[0] != 1
        || bytes[1..4].iter().any(|value| *value != 0)
    {
        return Err(NpdmError::InvalidFacLayout);
    }

    let permissions = read_u64(bytes, 4).ok_or(NpdmError::InvalidFacLayout)?;
    let content_owner_offset =
        read_u32(bytes, 0x0c).ok_or(NpdmError::InvalidFacLayout)?;
    let content_owner_size =
        read_u32(bytes, 0x10).ok_or(NpdmError::InvalidFacLayout)?;
    let save_owner_offset =
        read_u32(bytes, 0x14).ok_or(NpdmError::InvalidFacLayout)?;
    let save_owner_size =
        read_u32(bytes, 0x18).ok_or(NpdmError::InvalidFacLayout)?;

    if content_owner_size != 0
        || save_owner_size != 0
        || (content_owner_offset != 0
            && content_owner_offset as usize != ACI_FAC_HEADER_SIZE)
        || (save_owner_offset != 0
            && save_owner_offset as usize != ACI_FAC_HEADER_SIZE)
    {
        return Err(NpdmError::UnsupportedFacOwnerPolicy);
    }
    Ok(permissions)
}

/// Parse the signed ACID filesystem-access descriptor. The header supports
/// ranges or explicit owner IDs, but this stage intentionally rejects nonempty
/// owner-ID lists rather than granting rights without implementing their
/// intersection with the ACI0 owner records.
fn parse_acid_fac(bytes: &[u8]) -> Result<u64, NpdmError> {
    if bytes.is_empty() {
        return Ok(0);
    }
    if bytes.len() < ACID_FAC_HEADER_SIZE || bytes[0] != 1 || bytes[3] != 0 {
        return Err(NpdmError::InvalidFacLayout);
    }

    let content_count = usize::from(bytes[1]);
    let save_count = usize::from(bytes[2]);
    let content_bytes = content_count
        .checked_mul(8)
        .ok_or(NpdmError::InvalidFacLayout)?;
    let save_bytes = save_count
        .checked_mul(8)
        .ok_or(NpdmError::InvalidFacLayout)?;
    let expected_size = ACID_FAC_HEADER_SIZE
        .checked_add(content_bytes)
        .and_then(|size| size.checked_add(save_bytes))
        .ok_or(NpdmError::InvalidFacLayout)?;
    if bytes.len() != expected_size {
        return Err(NpdmError::InvalidFacLayout);
    }
    if content_count != 0 || save_count != 0 {
        return Err(NpdmError::UnsupportedFacOwnerPolicy);
    }

    let minimum_content_id =
        read_u64(bytes, 0x0c).ok_or(NpdmError::InvalidFacLayout)?;
    let maximum_content_id =
        read_u64(bytes, 0x14).ok_or(NpdmError::InvalidFacLayout)?;
    let minimum_save_id =
        read_u64(bytes, 0x1c).ok_or(NpdmError::InvalidFacLayout)?;
    let maximum_save_id =
        read_u64(bytes, 0x24).ok_or(NpdmError::InvalidFacLayout)?;
    if minimum_content_id > maximum_content_id || minimum_save_id > maximum_save_id {
        return Err(NpdmError::InvalidFacLayout);
    }

    read_u64(bytes, 4).ok_or(NpdmError::InvalidFacLayout)
}

/// Decode bounded SAC records. The control byte stores name-length minus one
/// in bits 0..2, reserves bits 3..6, and stores IsServer in bit 7.
fn parse_sac(bytes: &[u8]) -> Result<Vec<NpdmServiceAccess>, NpdmError> {
    let mut result = Vec::new();
    let mut cursor = 0usize;

    while cursor < bytes.len() {
        let control = bytes[cursor];
        cursor += 1;
        if control & 0x78 != 0 {
            return Err(NpdmError::InvalidSacLayout);
        }

        let name_length = usize::from(control & 0x07) + 1;
        let end = cursor
            .checked_add(name_length)
            .ok_or(NpdmError::InvalidSacLayout)?;
        let name_bytes = bytes
            .get(cursor..end)
            .ok_or(NpdmError::InvalidSacLayout)?;
        if name_bytes.iter().any(|byte| !(0x21..=0x7e).contains(byte)) {
            return Err(NpdmError::InvalidSacLayout);
        }
        let name_str =
            core::str::from_utf8(name_bytes).map_err(|_| NpdmError::InvalidSacLayout)?;
        let is_server = control & 0x80 != 0;

        if result.iter().any(|entry: &NpdmServiceAccess| {
            entry.name.as_bytes() == name_bytes && entry.is_server == is_server
        }) {
            return Err(NpdmError::DuplicateServiceAccess);
        }

        let mut name = String::new();
        name.try_reserve_exact(name_length)
            .map_err(|_| NpdmError::AllocationFailure)?;
        name.push_str(name_str);
        result
            .try_reserve(1)
            .map_err(|_| NpdmError::AllocationFailure)?;
        result.push(NpdmServiceAccess { name, is_server });
        cursor = end;
    }

    Ok(result)
}

/// Match an ACID service pattern against one ACI0 request. '*' matches any
/// (possibly empty) sequence. The pattern and request are bounded printable
/// ASCII because they originate in the size-limited NPDM SAC sections.
fn service_pattern_matches(pattern: &str, requested: &str) -> bool {
    let pattern = pattern.as_bytes();
    let requested = requested.as_bytes();
    if !pattern.contains(&b'*') {
        return pattern == requested;
    }

    let mut cursor = 0usize;
    let mut first = true;
    let mut preceding_wildcard = false;
    for part in pattern.split(|byte| *byte == b'*') {
        if part.is_empty() {
            preceding_wildcard = true;
            first = false;
            continue;
        }
        let Some(relative) = requested
            .get(cursor..)
            .and_then(|tail| tail.windows(part.len()).position(|window| window == part))
        else {
            return false;
        };
        if first && !preceding_wildcard && relative != 0 {
            return false;
        }
        cursor += relative + part.len();
        first = false;
        preceding_wildcard = false;
    }

    pattern.last() == Some(&b'*') || cursor == requested.len()
}

/// Intersect the ACI0 filesystem flags with the signed ACID maximum, and
/// retain only explicitly requested services covered by ACID SAC patterns.
/// ACID owner-ID lists remain unsupported and fail closed.
fn parse_access_policy(
    aci: &[u8],
    acid: &[u8],
) -> Result<ParsedAccessPolicy, NpdmError> {
    let aci_fac = checked_region(
        aci,
        ACI_FAC_OFFSET_FIELD,
        ACI_FAC_SIZE_FIELD,
        ACI_HEADER_SIZE,
        NpdmError::InvalidFacLayout,
    )?;
    let acid_fac = checked_region(
        acid,
        ACID_FAC_OFFSET_FIELD,
        ACID_FAC_SIZE_FIELD,
        ACID_HEADER_SIZE,
        NpdmError::InvalidFacLayout,
    )?;
    let requested_permissions = parse_aci_fac(aci_fac)?;
    let allowed_permissions = parse_acid_fac(acid_fac)?;

    let aci_sac = checked_region(
        aci,
        ACI_SAC_OFFSET_FIELD,
        ACI_SAC_SIZE_FIELD,
        ACI_HEADER_SIZE,
        NpdmError::InvalidSacLayout,
    )?;
    let acid_sac = checked_region(
        acid,
        ACID_SAC_OFFSET_FIELD,
        ACID_SAC_SIZE_FIELD,
        ACID_HEADER_SIZE,
        NpdmError::InvalidSacLayout,
    )?;
    let requested_services = parse_sac(aci_sac)?;
    let allowed_services = parse_sac(acid_sac)?;

    for (index, requested) in requested_services.iter().enumerate() {
        let authorized = allowed_services.iter().any(|allowed| {
            service_pattern_matches(&allowed.name, &requested.name)
                && (!requested.is_server || allowed.is_server)
        });
        if !authorized {
            return Err(NpdmError::AciServiceNotAuthorized { index });
        }
    }

    Ok(ParsedAccessPolicy {
        filesystem_permissions: requested_permissions & allowed_permissions,
        services: requested_services,
    })
}

fn make_core_mask(minimum_core: u8, maximum_core: u8) -> u32 {
    let mut mask = 0u32;
    for core in minimum_core..=maximum_core {
        mask |= 1u32 << core;
    }
    mask
}

const KERNEL_CAPABILITY_ID_KERNEL_FLAGS: u32 = 3;
const KERNEL_CAPABILITY_ID_SYSCALL_MASK: u32 = 4;
const KERNEL_CAPABILITY_ID_MAP_RANGE: u32 = 6;
const KERNEL_CAPABILITY_ID_MAP_PAGE: u32 = 7;
const KERNEL_CAPABILITY_ID_MAP_REGION: u32 = 10;
const KERNEL_CAPABILITY_ID_INTERRUPT_PAIR: u32 = 11;
const KERNEL_CAPABILITY_ID_APPLICATION_TYPE: u32 = 13;
const KERNEL_CAPABILITY_ID_KERNEL_VERSION: u32 = 14;
const KERNEL_CAPABILITY_ID_HANDLE_TABLE: u32 = 15;
const KERNEL_CAPABILITY_ID_DEBUG_FLAGS: u32 = 16;
const KERNEL_CAPABILITY_ID_EMPTY: u32 = 32;
const KERNEL_CAPABILITY_MAP_RANGE_SIZE_MAX: u32 = 0x10_0000;
const KERNEL_CAPABILITY_EMPTY_INTERRUPT_ID: u32 = 0x3ff;

fn kernel_capability_id(value: u32) -> u32 {
    (!value).trailing_zeros()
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
    if start < header_size || end > section.len() {
        return Err(NpdmError::InvalidKacLayout);
    }

    let count = length / 4;
    let mut words = Vec::new();
    words.try_reserve_exact(count).map_err(|_| NpdmError::AllocationFailure)?;
    for index in 0..count {
        let position = start
            .checked_add(index.checked_mul(4).ok_or(NpdmError::InvalidKacLayout)?)
            .ok_or(NpdmError::InvalidKacLayout)?;
        words.push(read_u32(section, position).ok_or(NpdmError::InvalidKacLayout)?);
    }
    Ok(words)
}

fn decode_memory_region(value: u32, read_only: bool) -> Result<KernelMemoryRegionGrant, NpdmError> {
    let region = match value {
        0 => KernelMemoryRegion::None,
        1 => KernelMemoryRegion::KernelTraceBuffer,
        2 => KernelMemoryRegion::OnMemoryBootImage,
        3 => KernelMemoryRegion::DeviceTreeBlob,
        _ => return Err(NpdmError::InvalidKernelCapability),
    };
    Ok(KernelMemoryRegionGrant { region, read_only })
}

fn restriction_allows_region(
    restrictions: &[u32],
    region: KernelMemoryRegionGrant,
) -> bool {
    if region.region == KernelMemoryRegion::None {
        return true;
    }
    restrictions.iter().any(|word| {
        if kernel_capability_id(*word) != KERNEL_CAPABILITY_ID_MAP_REGION {
            return false;
        }
        let fields = *word >> 11;
        let candidates = [
            ((fields & 0x3f), ((fields >> 6) & 1) != 0),
            (((fields >> 7) & 0x3f), ((fields >> 13) & 1) != 0),
            (((fields >> 14) & 0x3f), ((fields >> 20) & 1) != 0),
        ];
        candidates.iter().any(|(kind, restriction_read_only)| {
            *kind == region.region as u32 && (region.read_only || !*restriction_read_only)
        })
    })
}

fn validate_kernel_capability_words(
    process_words: &[u32],
    restriction_words: &[u32],
) -> Result<Vec<KernelCapability>, NpdmError> {
    let mut decoded = Vec::new();
    decoded.try_reserve_exact(process_words.len())
        .map_err(|_| NpdmError::AllocationFailure)?;

    let mut index = 0usize;
    while index < process_words.len() {
        let value = process_words[index];
        let id = kernel_capability_id(value);
        let descriptor = match id {
            KERNEL_CAPABILITY_ID_KERNEL_FLAGS => {
                let requested = CorePriorityRange {
                    maximum_priority: ((value >> 4) & 0x3f) as u8,
                    minimum_priority: ((value >> 10) & 0x3f) as u8,
                    minimum_core: ((value >> 16) & 0xff) as u8,
                    maximum_core: ((value >> 24) & 0xff) as u8,
                };
                let valid = restriction_words.iter().any(|restriction| {
                    if kernel_capability_id(*restriction) != KERNEL_CAPABILITY_ID_KERNEL_FLAGS {
                        return false;
                    }
                    let allowed = CorePriorityRange {
                        maximum_priority: ((*restriction >> 4) & 0x3f) as u8,
                        minimum_priority: ((*restriction >> 10) & 0x3f) as u8,
                        minimum_core: ((*restriction >> 16) & 0xff) as u8,
                        maximum_core: ((*restriction >> 24) & 0xff) as u8,
                    };
                    // ACI0's requested limits must be contained by
                    // the corresponding signed ACID restriction.
                    ranges_contained(requested, allowed)
                });
                if requested.minimum_core > requested.maximum_core
                    || requested.minimum_priority > requested.maximum_priority
                {
                    return Err(NpdmError::InvalidKernelFlags);
                }
                if !valid {
                    return Err(NpdmError::AciKernelFlagsExceedAcid);
                }
                KernelCapability::KernelFlags {
                    minimum_thread_priority: requested.minimum_priority,
                    maximum_thread_priority: requested.maximum_priority,
                    minimum_core_id: requested.minimum_core,
                    maximum_core_id: requested.maximum_core,
                }
            }
            KERNEL_CAPABILITY_ID_SYSCALL_MASK => {
                let mask = (value >> 5) & 0x00ff_ffff;
                let capability_index = ((value >> 29) & 0x7) as u8;
                let valid = restriction_words.iter().any(|restriction| {
                    kernel_capability_id(*restriction) == KERNEL_CAPABILITY_ID_SYSCALL_MASK
                        && ((restriction >> 5) & 0x00ff_ffff) == mask
                        && ((restriction >> 29) & 0x7) as u8 == capability_index
                });
                if !valid {
                    return Err(NpdmError::KernelCapabilityNotAuthorized);
                }
                KernelCapability::SyscallMask { index: capability_index, mask }
            }
            KERNEL_CAPABILITY_ID_MAP_RANGE => {
                let next = *process_words.get(index + 1)
                    .ok_or(NpdmError::InvalidMapRangeCapability)?;
                if kernel_capability_id(next) != KERNEL_CAPABILITY_ID_MAP_RANGE {
                    return Err(NpdmError::InvalidMapRangeCapability);
                }
                let start = (value >> 7) & 0x00ff_ffff;
                let start_flag = (value >> 31) != 0;
                let size = (next >> 7) & 0x00ff_ffff;
                let end = start.checked_add(size)
                    .ok_or(NpdmError::InvalidMapRangeCapability)?;
                if size >= KERNEL_CAPABILITY_MAP_RANGE_SIZE_MAX {
                    return Err(NpdmError::InvalidMapRangeCapability);
                }
                let mut authorized = false;
                let mut restriction_index = 0usize;
                while restriction_index < restriction_words.len() {
                    if kernel_capability_id(restriction_words[restriction_index])
                        == KERNEL_CAPABILITY_ID_MAP_RANGE
                    {
                        let Some(&restriction_next) = restriction_words.get(restriction_index + 1) else {
                            return Err(NpdmError::InvalidMapRangeCapability);
                        };
                        if kernel_capability_id(restriction_next) != KERNEL_CAPABILITY_ID_MAP_RANGE {
                            return Err(NpdmError::InvalidMapRangeCapability);
                        }

                        let restriction_start_word = restriction_words[restriction_index];
                        let restriction_start = (restriction_start_word >> 7) & 0x00ff_ffff;
                        let restriction_start_flag = (restriction_start_word >> 31) != 0;
                        let restriction_size = (restriction_next >> 7) & 0x00ff_ffff;
                        let restriction_end = restriction_start.checked_add(restriction_size);
                        let restriction_end_flag = (restriction_next >> 31) != 0;

                        if let Some(restriction_end) = restriction_end {
                            authorized |= restriction_size < KERNEL_CAPABILITY_MAP_RANGE_SIZE_MAX
                                && start_flag == restriction_start_flag
                                && ((next >> 31) != 0) == restriction_end_flag
                                && restriction_start <= start
                                && start <= restriction_end
                                && end <= restriction_end;
                        }
                        restriction_index += 2;
                    } else {
                        restriction_index += 1;
                    }
                }
                if !authorized {
                    return Err(NpdmError::KernelCapabilityNotAuthorized);
                }
                let next_flag = (next >> 31) != 0;
                index += 1;
                KernelCapability::MapRange {
                    address_size: start,
                    flag: start_flag,
                    next_address_size: size,
                    next_flag,
                }
            }
            KERNEL_CAPABILITY_ID_MAP_PAGE => {
                let address = (value >> 8) & 0x00ff_ffff;
                if !restriction_words.iter().any(|restriction| {
                    kernel_capability_id(*restriction) == KERNEL_CAPABILITY_ID_MAP_PAGE
                        && *restriction == value
                }) {
                    return Err(NpdmError::KernelCapabilityNotAuthorized);
                }
                KernelCapability::MapPage { address }
            }
            KERNEL_CAPABILITY_ID_MAP_REGION => {
                let fields = value >> 11;
                let regions = [
                    decode_memory_region(fields & 0x3f, ((fields >> 6) & 1) != 0)?,
                    decode_memory_region((fields >> 7) & 0x3f, ((fields >> 13) & 1) != 0)?,
                    decode_memory_region((fields >> 14) & 0x3f, ((fields >> 20) & 1) != 0)?,
                ];
                if !regions.iter().copied().all(|grant| restriction_allows_region(restriction_words, grant)) {
                    return Err(NpdmError::KernelCapabilityNotAuthorized);
                }
                KernelCapability::MapRegion { regions }
            }
            KERNEL_CAPABILITY_ID_INTERRUPT_PAIR => {
                let first = ((value >> 12) & 0x3ff) as u16;
                let second = ((value >> 22) & 0x3ff) as u16;
                let allowed = |interrupt: u16| restriction_words.iter().any(|restriction| {
                    if kernel_capability_id(*restriction) != KERNEL_CAPABILITY_ID_INTERRUPT_PAIR {
                        return false;
                    }
                    let left = ((*restriction >> 12) & 0x3ff) as u16;
                    let right = ((*restriction >> 22) & 0x3ff) as u16;
                    (left == KERNEL_CAPABILITY_EMPTY_INTERRUPT_ID as u16
                        && right == KERNEL_CAPABILITY_EMPTY_INTERRUPT_ID as u16)
                        || left == interrupt || right == interrupt
                });
                if !allowed(first) || !allowed(second) {
                    return Err(NpdmError::KernelCapabilityNotAuthorized);
                }
                KernelCapability::InterruptPair { first, second }
            }
            KERNEL_CAPABILITY_ID_APPLICATION_TYPE => {
                if !restriction_words.iter().any(|restriction| {
                    kernel_capability_id(*restriction) == KERNEL_CAPABILITY_ID_APPLICATION_TYPE
                        && *restriction == value
                }) {
                    return Err(NpdmError::KernelCapabilityNotAuthorized);
                }
                KernelCapability::ApplicationType((value >> 14) as u8 & 0x7)
            }
            KERNEL_CAPABILITY_ID_KERNEL_VERSION => {
                if !restriction_words.iter().any(|restriction| {
                    kernel_capability_id(*restriction) == KERNEL_CAPABILITY_ID_KERNEL_VERSION
                        && *restriction == value
                }) {
                    return Err(NpdmError::KernelCapabilityNotAuthorized);
                }
                KernelCapability::KernelVersion {
                    minor: ((value >> 15) & 0xf) as u8,
                    major: ((value >> 19) & 0x1fff) as u16,
                }
            }
            KERNEL_CAPABILITY_ID_HANDLE_TABLE => {
                let size = ((value >> 16) & 0x3ff) as u16;
                if !restriction_words.iter().any(|restriction| {
                    kernel_capability_id(*restriction) == KERNEL_CAPABILITY_ID_HANDLE_TABLE
                        && size <= ((restriction >> 16) & 0x3ff) as u16
                }) {
                    return Err(NpdmError::KernelCapabilityNotAuthorized);
                }
                KernelCapability::HandleTableSize(size)
            }
            KERNEL_CAPABILITY_ID_DEBUG_FLAGS => {
                let allow_debug = ((value >> 17) & 1) != 0;
                let force_debug_prod = ((value >> 18) & 1) != 0;
                let force_debug = ((value >> 19) & 1) != 0;
                let requested_count = allow_debug as u8 + force_debug_prod as u8 + force_debug as u8;
                if requested_count > 1 {
                    return Err(NpdmError::InvalidKernelCapability);
                }
                if !restriction_words.iter().any(|restriction| {
                    kernel_capability_id(*restriction) == KERNEL_CAPABILITY_ID_DEBUG_FLAGS
                        && (*restriction & value) == value
                }) {
                    return Err(NpdmError::KernelCapabilityNotAuthorized);
                }
                KernelCapability::DebugFlags { allow_debug, force_debug_prod, force_debug }
            }
            KERNEL_CAPABILITY_ID_EMPTY => {
                if value != u32::MAX {
                    return Err(NpdmError::UnknownKernelCapability(u8::MAX));
                }
                index += 1;
                continue;
            }
            other => return Err(NpdmError::UnknownKernelCapability(other.min(255) as u8)),
        };
        decoded.push(descriptor);
        index += 1;
    }
    Ok(decoded)
}

fn validate_kernel_capabilities(
    aci: &[u8],
    acid: &[u8],
) -> Result<Vec<KernelCapability>, NpdmError> {
    let process_words = parse_kac_words(aci, ACI_HEADER_SIZE, 0x30, 0x34)?;
    let restriction_words = parse_kac_words(acid, ACID_HEADER_SIZE, 0x230, 0x234)?;
    validate_kernel_capability_words(&process_words, &restriction_words)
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

    let _kernel_capabilities = validate_kernel_capabilities(aci, acid)?;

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
    let aci_offset = read_u32(&stable_image, 0x70).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_size = read_u32(&stable_image, 0x74).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid_offset = read_u32(&stable_image, 0x78).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid_size = read_u32(&stable_image, 0x7c).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_start = usize::try_from(aci_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let aci_len = usize::try_from(aci_size).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let acid_start = usize::try_from(acid_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let acid_len = usize::try_from(acid_size).map_err(|_| NpdmError::SectionOutOfBounds)?;
    if acid_len < ACID_HEADER_SIZE {
        return Err(NpdmError::SectionOutOfBounds);
    }
    let acid_end = acid_start.checked_add(acid_len).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid = stable_image.get(acid_start..acid_end).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_end = aci_start.checked_add(aci_len).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci = stable_image.get(aci_start..aci_end).ok_or(NpdmError::SectionOutOfBounds)?;
    let kernel_capabilities = validate_kernel_capabilities(aci, acid)?;
    let aci_program_id = read_u64(aci, 0x10)
        .ok_or(NpdmError::SectionOutOfBounds)?;

    let signed_size = read_u32(acid, 0x204).ok_or(NpdmError::AcidSignedExtentInvalid)?;
    let signed_size_usize = usize::try_from(signed_size).map_err(|_| NpdmError::AcidSignedExtentInvalid)?;
    if signed_size_usize < 0x140 || signed_size_usize > acid_len - 0x100 {
        return Err(NpdmError::AcidSignedExtentInvalid);
    }
    let signed_end = 0x100usize.checked_add(signed_size_usize).ok_or(NpdmError::AcidSignedExtentInvalid)?;
    // Every ACID restriction region that affects runtime policy must be
    // wholly covered by the signed extent. This prevents unsigned FAC/SAC/KAC
    // data from being used to expand filesystem, service or kernel authority.
    for (offset_field, size_field, error) in [
        (
            ACID_FAC_OFFSET_FIELD,
            ACID_FAC_SIZE_FIELD,
            NpdmError::AcidAccessControlNotSigned,
        ),
        (
            ACID_SAC_OFFSET_FIELD,
            ACID_SAC_SIZE_FIELD,
            NpdmError::AcidAccessControlNotSigned,
        ),
        (
            ACID_KAC_OFFSET_FIELD,
            ACID_KAC_SIZE_FIELD,
            NpdmError::AcidKernelFlagsNotSigned,
        ),
    ] {
        let offset = read_u32(acid, offset_field).ok_or(error)?;
        let size = read_u32(acid, size_field).ok_or(error)?;
        if offset == 0 && size == 0 {
            continue;
        }
        let end = u64::from(offset)
            .checked_add(u64::from(size))
            .ok_or(error)?;
        if offset < ACID_HEADER_SIZE as u32 || size == 0 || end > signed_end as u64 {
            return Err(error);
        }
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

    // Do not expose filesystem or service policy until its ACID restrictions
    // have been covered by the RSA-verified signed extent above.
    let access_policy = parse_access_policy(aci, acid)?;

    Ok(AuthenticatedNpdmMetadata {
        thread_affinity: affinity,
        program_id: aci_program_id,
        signature_key_generation: actual_generation,
        kernel_capabilities,
        filesystem_permissions: access_policy.filesystem_permissions,
        services: access_policy.services,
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
        && KERNEL_CAPABILITY_ID_KERNEL_FLAGS == 3
        && KERNEL_CAPABILITY_ID_DEBUG_FLAGS == 16
        && KERNEL_CAPABILITY_ID_EMPTY == 32
        && KERNEL_CAPABILITY_MAP_RANGE_SIZE_MAX == 0x10_0000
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

    fn sac_record(name: &str, is_server: bool) -> Vec<u8> {
        assert!(!name.is_empty() && name.len() <= 8);
        let mut record = Vec::with_capacity(name.len() + 1);
        record.push(((name.len() - 1) as u8) | if is_server { 0x80 } else { 0 });
        record.extend_from_slice(name.as_bytes());
        record
    }

    fn make_aci_access_section(filesystem_permissions: u64, sac: &[u8]) -> Vec<u8> {
        const KAC_OFFSET: usize = 0x40;
        const FAC_OFFSET: usize = 0x44;
        const SAC_OFFSET: usize = 0x60;
        let sac_offset = if sac.is_empty() { 0 } else { SAC_OFFSET };
        let mut aci = vec![0u8; SAC_OFFSET + sac.len()];

        put32(&mut aci, 0, u32::from_le_bytes(*b"ACI0"));
        put32(&mut aci, ACI_FAC_OFFSET_FIELD, FAC_OFFSET as u32);
        put32(&mut aci, ACI_FAC_SIZE_FIELD, ACI_FAC_HEADER_SIZE as u32);
        put32(&mut aci, ACI_SAC_OFFSET_FIELD, sac_offset as u32);
        put32(&mut aci, ACI_SAC_SIZE_FIELD, sac.len() as u32);
        put32(&mut aci, 0x30, KAC_OFFSET as u32);
        put32(&mut aci, 0x34, 4);
        put32(&mut aci, KAC_OFFSET, kernel_flags(10, 30, 1, 2));

        aci[FAC_OFFSET] = 1;
        put64(&mut aci, FAC_OFFSET + 4, filesystem_permissions);
        put32(&mut aci, FAC_OFFSET + 0x0c, ACI_FAC_HEADER_SIZE as u32);
        put32(&mut aci, FAC_OFFSET + 0x10, 0);
        put32(&mut aci, FAC_OFFSET + 0x14, ACI_FAC_HEADER_SIZE as u32);
        put32(&mut aci, FAC_OFFSET + 0x18, 0);

        if !sac.is_empty() {
            aci[SAC_OFFSET..SAC_OFFSET + sac.len()].copy_from_slice(sac);
        }
        aci
    }

    fn make_acid_access_section(
        filesystem_permissions: Option<u64>,
        sac: &[u8],
    ) -> Vec<u8> {
        const KAC_OFFSET: usize = 0x240;
        const FAC_OFFSET: usize = 0x244;
        const SAC_AFTER_FAC_OFFSET: usize = FAC_OFFSET + ACID_FAC_HEADER_SIZE;
        let fac_offset = if filesystem_permissions.is_some() {
            FAC_OFFSET
        } else {
            0
        };
        let fac_size = if filesystem_permissions.is_some() {
            ACID_FAC_HEADER_SIZE
        } else {
            0
        };
        let sac_offset = if sac.is_empty() {
            0
        } else if filesystem_permissions.is_some() {
            SAC_AFTER_FAC_OFFSET
        } else {
            KAC_OFFSET + 4
        };
        let minimum_size = if filesystem_permissions.is_some() {
            if sac.is_empty() {
                FAC_OFFSET + ACID_FAC_HEADER_SIZE
            } else {
                SAC_AFTER_FAC_OFFSET + sac.len()
            }
        } else if sac.is_empty() {
            KAC_OFFSET + 4
        } else {
            KAC_OFFSET + 4 + sac.len()
        };
        let mut acid = vec![0u8; minimum_size];

        put32(&mut acid, 0x200, u32::from_le_bytes(*b"ACID"));
        put32(&mut acid, ACID_FAC_OFFSET_FIELD, fac_offset as u32);
        put32(&mut acid, ACID_FAC_SIZE_FIELD, fac_size as u32);
        put32(&mut acid, ACID_SAC_OFFSET_FIELD, sac_offset as u32);
        put32(&mut acid, ACID_SAC_SIZE_FIELD, sac.len() as u32);
        put32(&mut acid, ACID_KAC_OFFSET_FIELD, KAC_OFFSET as u32);
        put32(&mut acid, ACID_KAC_SIZE_FIELD, 4);
        put32(&mut acid, KAC_OFFSET, kernel_flags(4, 63, 0, 3));

        if let Some(permissions) = filesystem_permissions {
            acid[FAC_OFFSET] = 1;
            put64(&mut acid, FAC_OFFSET + 4, permissions);
        }
        if !sac.is_empty() {
            acid[sac_offset..sac_offset + sac.len()].copy_from_slice(sac);
        }
        acid
    }

    pub(super) fn test_modulus() -> [u8; RSA2048_BYTES] {
        decode_hex::<RSA2048_BYTES>(TEST_TRUST_MODULUS_HEX)
    }

    #[test]
    fn intersects_aci0_filesystem_flags_with_signed_acid_maximum() {
        let aci = make_aci_access_section(0b111, &[]);
        let acid = make_acid_access_section(Some(0b101), &[]);
        let policy = parse_access_policy(&aci, &acid).unwrap();
        assert_eq!(policy.filesystem_permissions, 0b101);
        assert!(policy.services.is_empty());

        // A missing ACID FAC is the equivalent of no authorized filesystem
        // flags: a nonzero ACI0 request must not acquire rights by itself.
        let acid_without_fac = make_acid_access_section(None, &[]);
        let policy = parse_access_policy(&aci, &acid_without_fac).unwrap();
        assert_eq!(policy.filesystem_permissions, 0);
    }

    #[test]
    fn accepts_only_service_requests_matched_by_signed_acid_patterns() {
        let mut requested = sac_record("fsp-srv", false);
        requested.extend_from_slice(&sac_record("set:sys", true));

        let mut allowed = sac_record("fsp-*", false);
        allowed.extend_from_slice(&sac_record("set:*", true));

        let aci = make_aci_access_section(0, &requested);
        let acid = make_acid_access_section(None, &allowed);
        let policy = parse_access_policy(&aci, &acid).unwrap();

        assert_eq!(policy.services.len(), 2);
        assert_eq!(policy.services[0].name(), "fsp-srv");
        assert!(!policy.services[0].is_server());
        assert_eq!(policy.services[1].name(), "set:sys");
        assert!(policy.services[1].is_server());
    }

    #[test]
    fn rejects_unauthorized_services_and_server_privilege_escalation() {
        let request = sac_record("fsp-srv", false);
        let aci = make_aci_access_section(0, &request);
        let acid = make_acid_access_section(None, &sac_record("set:*", false));
        assert_eq!(
            parse_access_policy(&aci, &acid).err(),
            Some(NpdmError::AciServiceNotAuthorized { index: 0 })
        );

        let server_request = sac_record("fsp-srv", true);
        let aci = make_aci_access_section(0, &server_request);
        let acid = make_acid_access_section(None, &sac_record("fsp-*", false));
        assert_eq!(
            parse_access_policy(&aci, &acid).err(),
            Some(NpdmError::AciServiceNotAuthorized { index: 0 })
        );
    }

    #[test]
    fn rejects_malformed_fac_sac_and_duplicate_service_entries() {
        let mut aci = make_aci_access_section(1, &[]);
        let fac_offset = read_u32(&aci, ACI_FAC_OFFSET_FIELD).unwrap() as usize;
        aci[fac_offset] = 2;
        let acid = make_acid_access_section(Some(1), &[]);
        assert_eq!(
            parse_access_policy(&aci, &acid).err(),
            Some(NpdmError::InvalidFacLayout)
        );

        let mut owner_list = make_aci_access_section(1, &[]);
        put32(&mut owner_list, fac_offset + 0x10, 8);
        assert_eq!(
            parse_access_policy(&owner_list, &acid).err(),
            Some(NpdmError::UnsupportedFacOwnerPolicy)
        );

        let mut invalid_sac = sac_record("fsp", false);
        invalid_sac[0] |= 0x08;
        let aci = make_aci_access_section(0, &invalid_sac);
        let acid = make_acid_access_section(None, &[]);
        assert_eq!(
            parse_access_policy(&aci, &acid).err(),
            Some(NpdmError::InvalidSacLayout)
        );

        let duplicate = [sac_record("fsp", false), sac_record("fsp", false)].concat();
        let aci = make_aci_access_section(0, &duplicate);
        let acid = make_acid_access_section(None, &sac_record("fsp", false));
        assert_eq!(
            parse_access_policy(&aci, &acid).err(),
            Some(NpdmError::DuplicateServiceAccess)
        );
    }

    #[test]
    fn retail_authenticator_rejects_aci0_services_not_authorized_by_acid() {
        let modulus = test_modulus();
        let mut image = signed_npdm_fixture();
        let aci_offset = read_u32(&image, 0x70).unwrap() as usize;
        let service = sac_record("fsp-srv", false);
        let service_offset = 0x44;
        image.resize(aci_offset + service_offset + service.len(), 0);
        put32(
            &mut image,
            0x74,
            (service_offset + service.len()) as u32,
        );
        put32(&mut image, aci_offset + ACI_SAC_OFFSET_FIELD, service_offset as u32);
        put32(&mut image, aci_offset + ACI_SAC_SIZE_FIELD, service.len() as u32);
        image[aci_offset + service_offset..aci_offset + service_offset + service.len()]
            .copy_from_slice(&service);

        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::AciServiceNotAuthorized { index: 0 })
        );
    }

    #[test]
    fn rejects_acid_fac_and_sac_data_outside_the_signed_extent() {
        let modulus = test_modulus();

        let mut image = signed_npdm_fixture();
        put32(&mut image, 0x80 + ACID_FAC_OFFSET_FIELD, 0x244);
        put32(&mut image, 0x80 + ACID_FAC_SIZE_FIELD, ACID_FAC_HEADER_SIZE as u32);
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::AcidAccessControlNotSigned)
        );

        let mut image = signed_npdm_fixture();
        put32(&mut image, 0x80 + ACID_SAC_OFFSET_FIELD, 0x244);
        put32(&mut image, 0x80 + ACID_SAC_SIZE_FIELD, 1);
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::AcidAccessControlNotSigned)
        );
    }

    #[test]
    fn service_pattern_matching_handles_exact_prefix_suffix_and_multiple_wildcards() {
        assert!(service_pattern_matches("fsp-srv", "fsp-srv"));
        assert!(service_pattern_matches("fsp-*", "fsp-srv"));
        assert!(service_pattern_matches("*", "set:sys"));
        assert!(service_pattern_matches("*sys", "set:sys"));
        assert!(service_pattern_matches("fsp-*-v*", "fsp-srv-v2"));
        assert!(!service_pattern_matches("fsp-*", "set:sys"));
        assert!(!service_pattern_matches("fsp-srv", "fsp"));
        assert!(!service_pattern_matches("fsp-*", "fsp"));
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
            authenticated.kernel_capabilities()[0],
            KernelCapability::KernelFlags {
                minimum_thread_priority: 10,
                maximum_thread_priority: 30,
                minimum_core_id: 1,
                maximum_core_id: 2,
            }
        );
        assert_eq!(authenticated.filesystem_permissions(), 0);
        assert!(authenticated.services().is_empty());
    }

    fn encode_capability(id: u32, payload: u32) -> u32 {
        ((1u32 << id) - 1) | (payload << (id + 1))
    }

    fn encode_kernel_flags(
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

    fn encode_map_range(address_size: u32, flag: bool) -> u32 {
        encode_capability(
            KERNEL_CAPABILITY_ID_MAP_RANGE,
            (address_size & 0x00ff_ffff) | ((flag as u32) << 24),
        )
    }

    #[test]
    fn validates_all_supported_kernel_capability_classes_against_signed_restrictions() {
        let process = [
            encode_kernel_flags(10, 30, 1, 2),
            encode_capability(KERNEL_CAPABILITY_ID_SYSCALL_MASK, 0x12345 | (2 << 24)),
            encode_map_range(0x1000, true),
            encode_map_range(0x1000, false),
            encode_capability(KERNEL_CAPABILITY_ID_MAP_PAGE, 0x123456),
            encode_capability(KERNEL_CAPABILITY_ID_MAP_REGION, 1),
            encode_capability(KERNEL_CAPABILITY_ID_INTERRUPT_PAIR, 20 | (30 << 10)),
            encode_capability(KERNEL_CAPABILITY_ID_APPLICATION_TYPE, 2),
            encode_capability(KERNEL_CAPABILITY_ID_KERNEL_VERSION, 2 | (100 << 4)),
            encode_capability(KERNEL_CAPABILITY_ID_HANDLE_TABLE, 100),
            encode_capability(KERNEL_CAPABILITY_ID_DEBUG_FLAGS, 1),
            u32::MAX,
        ];
        let restrictions = [
            encode_kernel_flags(4, 63, 0, 3),
            encode_capability(KERNEL_CAPABILITY_ID_SYSCALL_MASK, 0x12345 | (2 << 24)),
            encode_map_range(0x0800, true),
            encode_map_range(0x4000, false),
            encode_capability(KERNEL_CAPABILITY_ID_MAP_PAGE, 0x123456),
            encode_capability(KERNEL_CAPABILITY_ID_MAP_REGION, 1),
            encode_capability(KERNEL_CAPABILITY_ID_INTERRUPT_PAIR, 20 | (30 << 10)),
            encode_capability(KERNEL_CAPABILITY_ID_APPLICATION_TYPE, 2),
            encode_capability(KERNEL_CAPABILITY_ID_KERNEL_VERSION, 2 | (100 << 4)),
            encode_capability(KERNEL_CAPABILITY_ID_HANDLE_TABLE, 200),
            encode_capability(KERNEL_CAPABILITY_ID_DEBUG_FLAGS, 1),
            u32::MAX,
        ];

        let decoded = validate_kernel_capability_words(&process, &restrictions).unwrap();
        assert_eq!(decoded.len(), 10);
        assert!(matches!(decoded[0], KernelCapability::KernelFlags { .. }));
        assert_eq!(
            decoded[1],
            KernelCapability::SyscallMask { index: 2, mask: 0x12345 }
        );
        assert_eq!(
            decoded[2],
            KernelCapability::MapRange {
                address_size: 0x1000,
                flag: true,
                next_address_size: 0x1000,
                next_flag: false,
            }
        );
        assert_eq!(decoded[3], KernelCapability::MapPage { address: 0x123456 });
        assert!(matches!(decoded[4], KernelCapability::MapRegion { .. }));
        assert_eq!(
            decoded[5],
            KernelCapability::InterruptPair { first: 20, second: 30 }
        );
        assert_eq!(decoded[6], KernelCapability::ApplicationType(2));
        assert_eq!(
            decoded[7],
            KernelCapability::KernelVersion { minor: 2, major: 100 }
        );
        assert_eq!(decoded[8], KernelCapability::HandleTableSize(100));
        assert_eq!(
            decoded[9],
            KernelCapability::DebugFlags {
                allow_debug: true,
                force_debug_prod: false,
                force_debug: false,
            }
        );
    }

    #[test]
    fn rejects_kernel_capability_escalation_and_unknown_descriptors() {
        let restriction = [
            encode_kernel_flags(4, 63, 0, 3),
            encode_capability(KERNEL_CAPABILITY_ID_SYSCALL_MASK, 0x01 | (1 << 24)),
            encode_capability(KERNEL_CAPABILITY_ID_MAP_PAGE, 0x111),
            encode_capability(KERNEL_CAPABILITY_ID_MAP_REGION, 1 | (1 << 6)),
            encode_capability(KERNEL_CAPABILITY_ID_INTERRUPT_PAIR, 20 | (30 << 10)),
            encode_capability(KERNEL_CAPABILITY_ID_APPLICATION_TYPE, 2),
            encode_capability(KERNEL_CAPABILITY_ID_KERNEL_VERSION, 1 | (100 << 4)),
            encode_capability(KERNEL_CAPABILITY_ID_HANDLE_TABLE, 100),
            encode_capability(KERNEL_CAPABILITY_ID_DEBUG_FLAGS, 1),
        ];

        let changed_syscall =
            [encode_capability(KERNEL_CAPABILITY_ID_SYSCALL_MASK, 0x03 | (1 << 24))];
        assert_eq!(
            validate_kernel_capability_words(&changed_syscall, &restriction).err(),
            Some(NpdmError::KernelCapabilityNotAuthorized)
        );

        let bad_map_page = [encode_capability(KERNEL_CAPABILITY_ID_MAP_PAGE, 0x112)];
        assert_eq!(
            validate_kernel_capability_words(&bad_map_page, &restriction).err(),
            Some(NpdmError::KernelCapabilityNotAuthorized)
        );

        let requested_rw_region =
            [encode_capability(KERNEL_CAPABILITY_ID_MAP_REGION, 1)];
        assert_eq!(
            validate_kernel_capability_words(&requested_rw_region, &restriction).err(),
            Some(NpdmError::KernelCapabilityNotAuthorized)
        );

        let bad_interrupt =
            [encode_capability(KERNEL_CAPABILITY_ID_INTERRUPT_PAIR, 20 | (31 << 10))];
        assert_eq!(
            validate_kernel_capability_words(&bad_interrupt, &restriction).err(),
            Some(NpdmError::KernelCapabilityNotAuthorized)
        );

        let too_many_handles = [encode_capability(KERNEL_CAPABILITY_ID_HANDLE_TABLE, 101)];
        assert_eq!(
            validate_kernel_capability_words(&too_many_handles, &restriction).err(),
            Some(NpdmError::KernelCapabilityNotAuthorized)
        );

        let unknown = [encode_capability(17, 1)];
        assert_eq!(
            validate_kernel_capability_words(&unknown, &restriction).err(),
            Some(NpdmError::UnknownKernelCapability(17))
        );
    }

    #[test]
    fn rejects_invalid_map_range_pairs_and_conflicting_debug_flags() {
        let restriction = [
            encode_map_range(0x1000, false),
            encode_map_range(0x4000, false),
            encode_capability(KERNEL_CAPABILITY_ID_DEBUG_FLAGS, 1),
        ];

        assert_eq!(
            validate_kernel_capability_words(
                &[encode_map_range(0x2000, false)],
                &restriction
            )
            .err(),
            Some(NpdmError::InvalidMapRangeCapability)
        );

        assert_eq!(
            validate_kernel_capability_words(
                &[
                    encode_map_range(0x1000, false),
                    encode_map_range(0x4000, false),
                ],
                &restriction
            )
            .unwrap()
            .len(),
            1
        );

        let conflicting_debug = [encode_capability(KERNEL_CAPABILITY_ID_DEBUG_FLAGS, 0b011)];
        assert_eq!(
            validate_kernel_capability_words(&conflicting_debug, &restriction).err(),
            Some(NpdmError::InvalidKernelCapability)
        );
    }

    #[test]
    fn rejects_unaligned_kernel_capability_array_offsets() {
        let mut aci = vec![0u8; ACI_HEADER_SIZE + 8];
        put32(&mut aci, 0, u32::from_le_bytes(*b"ACI0"));
        put32(&mut aci, 0x30, (ACI_HEADER_SIZE + 1) as u32);
        put32(&mut aci, 0x34, 4);
        let acid = vec![0u8; ACID_HEADER_SIZE + 8];
        assert_eq!(
            validate_kernel_capabilities(&aci, &acid).err(),
            Some(NpdmError::InvalidKacLayout)
        );
    }

    #[test]
    fn rejects_malformed_kernel_capability_array_bounds() {
        let mut aci = vec![0u8; ACI_HEADER_SIZE + 4];
        put32(&mut aci, 0, u32::from_le_bytes(*b"ACI0"));
        put32(&mut aci, 0x30, (ACI_HEADER_SIZE + 1) as u32);
        put32(&mut aci, 0x34, 4);
        let acid = vec![0u8; ACID_HEADER_SIZE + 4];
        assert_eq!(
            validate_kernel_capabilities(&aci, &acid).err(),
            Some(NpdmError::InvalidKacLayout)
        );

        put32(&mut aci, 0x30, ACI_HEADER_SIZE as u32);
        put32(&mut aci, 0x34, 3);
        assert_eq!(
            validate_kernel_capabilities(&aci, &acid).err(),
            Some(NpdmError::InvalidKacLayout)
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
