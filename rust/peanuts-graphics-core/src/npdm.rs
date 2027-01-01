//! Bounded Rust NPDM parsing and ACID authentication.
//!
//! The structural parser extracts process core/priority policy and supported
//! kernel capabilities. The retail authenticator additionally verifies the
//! ACID RSA-2048/PSS/SHA-256 signature, production flag, signed FAC/SAC/KAC
//! extents, and ACI0 requests against their signed ACID restrictions.
//!
//! The returned AuthenticatedNpdmMetadata is an opaque capability: its fields
//! are private and the only production constructor is authenticate_retail_npdm.
//! It authenticates ACID metadata only. It does not authenticate the containing
//! NCA or ticket, implement every NPDM permission family, or create a Horizon
//! process.

use crate::guest_memory_pools::{GuestMemoryPools, PoolReservation};
use crate::sha256;
use std::collections::HashSet;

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
const FS_ACCESS_CONTROL_VERSION: u8 = 1;
const FS_ACCESS_CONTROL_DATA_HEADER_SIZE: usize = 0x1c;
const FS_ACCESS_CONTROL_DESCRIPTOR_SIZE: usize = 0x2c;
const FS_ACCESS_DEBUG_FLAG: u64 = 1u64 << 62;
const FS_ACCESS_FULL_PERMISSION_FLAG: u64 = 1u64 << 63;
const SERVICE_ACCESS_CONTROL_MAXIMUM_ACI_SIZE: usize = 0x200;
const MAXIMUM_NPDM_SERVICE_ENTRIES: usize = 1024;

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
    SystemMemoryBudgetExceeded,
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
    InvalidFsAccessControlLayout,
    UnsupportedFsAccessControlVersion,
    InvalidServiceAccessControl,
    ServiceAccessControlNotAuthorized,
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

/// Filesystem accessibility for one save-data owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FsSaveDataOwnerPermission {
    owner_id: u64,
    accessibility: u8,
}

impl FsSaveDataOwnerPermission {
    pub fn owner_id(&self) -> u64 {
        self.owner_id
    }

    pub fn can_read(&self) -> bool {
        self.accessibility & 1 != 0
    }

    pub fn can_write(&self) -> bool {
        self.accessibility & 2 != 0
    }
}

/// Parsed ACID FAC data intersected with the ACI0 FAH descriptor.
/// Only owner IDs authorized by the signed descriptor are retained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsAccessControlPolicy {
    flag_bits: u64,
    content_owner_ids: Vec<u64>,
    save_data_owner_permissions: Vec<FsSaveDataOwnerPermission>,
}

impl FsAccessControlPolicy {
    pub fn flag_bits(&self) -> u64 {
        self.flag_bits
    }

    /// Tests a filesystem access-control bit by its bit index (0..64).
    /// Retail construction strips the Debug bit. FullPermission allows all bits.
    pub fn allows_flag(&self, bit_index: u8) -> bool {
        if bit_index >= 64 {
            return false;
        }
        let requested_flag = 1u64 << bit_index;
        if requested_flag & FS_ACCESS_DEBUG_FLAG != 0 {
            return false;
        }
        self.flag_bits & FS_ACCESS_FULL_PERMISSION_FLAG != 0
            || self.flag_bits & requested_flag != 0
    }

    pub fn content_owner_ids(&self) -> &[u64] {
        &self.content_owner_ids
    }

    pub fn has_content_owner_id(&self, owner_id: u64) -> bool {
        self.content_owner_ids.iter().any(|id| *id == owner_id)
    }

    pub fn save_data_owner_permissions(&self) -> &[FsSaveDataOwnerPermission] {
        &self.save_data_owner_permissions
    }

    pub fn save_data_accessibility(&self, owner_id: u64) -> Option<FsSaveDataOwnerPermission> {
        self.save_data_owner_permissions
            .iter()
            .copied()
            .find(|permission| permission.owner_id == owner_id)
    }
}

/// One service named by ACI0 SAC and checked against signed ACID SAC.
/// Names remain byte strings to preserve the eight-byte Switch ServiceName.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceAccessEntry {
    name: [u8; 8],
    name_len: u8,
    is_host: bool,
    is_wildcard: bool,
}

impl ServiceAccessEntry {
    pub fn name_bytes(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }

    pub fn is_host(&self) -> bool {
        self.is_host
    }

    pub fn is_wildcard(&self) -> bool {
        self.is_wildcard
    }
}

/// An ACI0 service request authorized by the signed ACID SAC pattern list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NpdmServiceAccess {
    name: String,
    is_server: bool,
}

impl NpdmServiceAccess {
    pub fn name(&self) -> &str { &self.name }
    pub fn is_server(&self) -> bool { self.is_server }
}

/// Opaque result proving that a supported retail ACID signature and all
/// represented access-control checks passed. It cannot be caller-fabricated.
/// KernelCapabilities are the validated ACI0 KAC requests; filesystem rights
/// are the ACI0/ACID FAC intersection; services are the ACI0 SAC requests
/// authorized by the signed ACID SAC allowlist.
pub struct AuthenticatedNpdmMetadata {
    thread_affinity: NpdmThreadAffinity,
    program_id: u64,
    signature_key_generation: u32,
    nca_header_signature2_modulus: [u8; RSA2048_BYTES],
    kernel_capabilities: Vec<KernelCapability>,
    filesystem_permissions: u64,
    services: Vec<NpdmServiceAccess>,
    fs_access_control: Option<FsAccessControlPolicy>,
    service_access_control: Vec<ServiceAccessEntry>,
    /// Persistent System-pool accounting for the authenticated policy retained
    /// with the title process.
    _memory_reservation: Option<PoolReservation>,
}

impl AuthenticatedNpdmMetadata {
    pub fn thread_affinity(&self) -> &NpdmThreadAffinity { &self.thread_affinity }
    pub fn program_id(&self) -> u64 { self.program_id }
    pub fn signature_key_generation(&self) -> u32 { self.signature_key_generation }

    /// RSA-2048 modulus embedded in the authenticated ACID descriptor for
    /// verifying the containing NCA's second header signature.
    pub fn nca_header_signature2_modulus(&self) -> &[u8; RSA2048_BYTES] {
        &self.nca_header_signature2_modulus
    }

    pub fn kernel_capabilities(&self) -> &[KernelCapability] { &self.kernel_capabilities }
    pub fn filesystem_permissions(&self) -> u64 { self.filesystem_permissions }
    pub fn services(&self) -> &[NpdmServiceAccess] { &self.services }

    pub fn fs_access_control(&self) -> Option<&FsAccessControlPolicy> {
        self.fs_access_control.as_ref()
    }

    pub fn service_access_control(&self) -> &[ServiceAccessEntry] {
        &self.service_access_control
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

#[derive(Clone, Copy)]
struct DataRegion {
    start: usize,
    end: usize,
}

fn checked_npdm_subregion<'a>(
    section: &'a [u8],
    offset_field: usize,
    size_field: usize,
    minimum_offset: usize,
    error: NpdmError,
) -> Result<Option<&'a [u8]>, NpdmError> {
    let offset = usize::try_from(read_u32(section, offset_field).ok_or(error)?)
        .map_err(|_| error)?;
    let size = usize::try_from(read_u32(section, size_field).ok_or(error)?)
        .map_err(|_| error)?;
    if size == 0 {
        return if offset == 0 { Ok(None) } else { Err(error) };
    }
    if offset < minimum_offset {
        return Err(error);
    }
    let end = offset.checked_add(size).ok_or(error)?;
    let bytes = section.get(offset..end).ok_or(error)?;
    Ok(Some(bytes))
}

fn checked_signed_acid_subregion<'a>(
    acid: &'a [u8],
    offset_field: usize,
    size_field: usize,
    signed_end: usize,
    error: NpdmError,
) -> Result<Option<&'a [u8]>, NpdmError> {
    let offset = usize::try_from(read_u32(acid, offset_field).ok_or(error)?)
        .map_err(|_| error)?;
    let size = usize::try_from(read_u32(acid, size_field).ok_or(error)?)
        .map_err(|_| error)?;
    if size == 0 {
        return if offset == 0 { Ok(None) } else { Err(error) };
    }
    if offset < ACID_HEADER_SIZE {
        return Err(error);
    }
    let end = offset.checked_add(size).ok_or(error)?;
    if end > signed_end {
        return Err(error);
    }
    Ok(Some(acid.get(offset..end).ok_or(error)?))
}

fn checked_data_region(
    data: &[u8],
    offset: u32,
    size: u32,
) -> Result<Option<DataRegion>, NpdmError> {
    let start = usize::try_from(offset)
        .map_err(|_| NpdmError::InvalidFsAccessControlLayout)?;
    let length = usize::try_from(size)
        .map_err(|_| NpdmError::InvalidFsAccessControlLayout)?;
    let end = start
        .checked_add(length)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    if end > data.len() {
        return Err(NpdmError::InvalidFsAccessControlLayout);
    }
    if length == 0 {
        return if start == 0 {
            Ok(None)
        } else {
            Err(NpdmError::InvalidFsAccessControlLayout)
        };
    }
    if start < FS_ACCESS_CONTROL_DATA_HEADER_SIZE {
        return Err(NpdmError::InvalidFsAccessControlLayout);
    }
    Ok(Some(DataRegion { start, end }))
}

fn regions_overlap(lhs: DataRegion, rhs: DataRegion) -> bool {
    lhs.start < rhs.end && rhs.start < lhs.end
}

fn descriptor_allows_owner(
    owner_id: u64,
    allowed_ids: &[u64],
    minimum: u64,
    maximum: u64,
) -> bool {
    if !allowed_ids.is_empty() {
        return allowed_ids.iter().any(|allowed| *allowed == owner_id);
    }
    if minimum == 0 && maximum == 0 {
        return true;
    }
    minimum <= owner_id && owner_id <= maximum
}

fn parse_owner_id_list(
    data: &[u8],
    region: Option<DataRegion>,
) -> Result<Vec<u64>, NpdmError> {
    let Some(region) = region else {
        return Ok(Vec::new());
    };
    let count = usize::try_from(
        read_u32(data, region.start).ok_or(NpdmError::InvalidFsAccessControlLayout)?,
    )
    .map_err(|_| NpdmError::InvalidFsAccessControlLayout)?;
    let payload_size = count.checked_mul(8)
        .and_then(|value| value.checked_add(4))
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    if payload_size != region.end - region.start {
        return Err(NpdmError::InvalidFsAccessControlLayout);
    }

    let mut values = Vec::new();
    values.try_reserve_exact(count)
        .map_err(|_| NpdmError::AllocationFailure)?;
    let mut seen = HashSet::new();
    seen.try_reserve(count)
        .map_err(|_| NpdmError::AllocationFailure)?;
    for index in 0..count {
        let offset = region.start + 4 + index * 8;
        let owner_id =
            read_u64(data, offset).ok_or(NpdmError::InvalidFsAccessControlLayout)?;
        if !seen.insert(owner_id) {
            return Err(NpdmError::InvalidFsAccessControlLayout);
        }
        values.push(owner_id);
    }
    Ok(values)
}

fn parse_save_data_owner_records(
    data: &[u8],
    region: Option<DataRegion>,
) -> Result<Vec<(u64, u8)>, NpdmError> {
    let Some(region) = region else {
        return Ok(Vec::new());
    };
    let count = usize::try_from(
        read_u32(data, region.start).ok_or(NpdmError::InvalidFsAccessControlLayout)?,
    )
    .map_err(|_| NpdmError::InvalidFsAccessControlLayout)?;
    let aligned_accessibility_size = count.checked_add(3)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)? & !3;
    let ids_size = count.checked_mul(8)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    let expected_size = 4usize
        .checked_add(aligned_accessibility_size)
        .and_then(|value| value.checked_add(ids_size))
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    if expected_size != region.end - region.start {
        return Err(NpdmError::InvalidFsAccessControlLayout);
    }

    let accessibility_start = region.start + 4;
    let ids_start = accessibility_start + aligned_accessibility_size;
    if data[accessibility_start + count..ids_start].iter().any(|byte| *byte != 0) {
        return Err(NpdmError::InvalidFsAccessControlLayout);
    }
    let mut records = Vec::new();
    records.try_reserve_exact(count)
        .map_err(|_| NpdmError::AllocationFailure)?;
    let mut seen = HashSet::new();
    seen.try_reserve(count)
        .map_err(|_| NpdmError::AllocationFailure)?;
    for index in 0..count {
        let accessibility = *data.get(accessibility_start + index)
            .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
        if accessibility & !0x03 != 0 {
            return Err(NpdmError::InvalidFsAccessControlLayout);
        }
        let owner_id = read_u64(data, ids_start + index * 8)
            .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
        if !seen.insert(owner_id) {
            return Err(NpdmError::InvalidFsAccessControlLayout);
        }
        records.push((owner_id, accessibility));
    }
    Ok(records)
}

/// Parses the signed ACID FAC data using the ACI0 FAH descriptor, mirroring
/// the loader's filesystem AccessControl(data, descriptor) intersection.
fn parse_fs_access_control(
    fac_data: &[u8],
    fah_descriptor: &[u8],
) -> Result<FsAccessControlPolicy, NpdmError> {
    if fac_data.len() < FS_ACCESS_CONTROL_DATA_HEADER_SIZE
        || fah_descriptor.len() < FS_ACCESS_CONTROL_DESCRIPTOR_SIZE
    {
        return Err(NpdmError::InvalidFsAccessControlLayout);
    }

    let data_version = fac_data[0];
    let descriptor_version = fah_descriptor[0];
    if data_version != descriptor_version || data_version != FS_ACCESS_CONTROL_VERSION {
        return Err(NpdmError::UnsupportedFsAccessControlVersion);
    }
    if fac_data[1..4].iter().any(|byte| *byte != 0) || fah_descriptor[3] != 0 {
        return Err(NpdmError::InvalidFsAccessControlLayout);
    }

    let data_flags = read_u64(fac_data, 4)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    let descriptor_flags = read_u64(fah_descriptor, 4)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;

    let content_region = checked_data_region(
        fac_data,
        read_u32(fac_data, 12).ok_or(NpdmError::InvalidFsAccessControlLayout)?,
        read_u32(fac_data, 16).ok_or(NpdmError::InvalidFsAccessControlLayout)?,
    )?;
    let save_region = checked_data_region(
        fac_data,
        read_u32(fac_data, 20).ok_or(NpdmError::InvalidFsAccessControlLayout)?,
        read_u32(fac_data, 24).ok_or(NpdmError::InvalidFsAccessControlLayout)?,
    )?;
    if let (Some(content), Some(save)) = (content_region, save_region) {
        if regions_overlap(content, save) {
            return Err(NpdmError::InvalidFsAccessControlLayout);
        }
    }

    let content_owner_ids = parse_owner_id_list(fac_data, content_region)?;
    let save_data_records = parse_save_data_owner_records(fac_data, save_region)?;

    let content_owner_id_count = usize::from(fah_descriptor[1]);
    let save_data_owner_id_count = usize::from(fah_descriptor[2]);
    let content_ids_size = content_owner_id_count.checked_mul(8)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    let save_ids_size = save_data_owner_id_count.checked_mul(8)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    let required_descriptor_size = FS_ACCESS_CONTROL_DESCRIPTOR_SIZE
        .checked_add(content_ids_size)
        .and_then(|value| value.checked_add(save_ids_size))
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    if required_descriptor_size != fah_descriptor.len() {
        return Err(NpdmError::InvalidFsAccessControlLayout);
    }

    let minimum_content_owner_id = read_u64(fah_descriptor, 12)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    let maximum_content_owner_id = read_u64(fah_descriptor, 20)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    let minimum_save_data_owner_id = read_u64(fah_descriptor, 28)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    let maximum_save_data_owner_id = read_u64(fah_descriptor, 36)
        .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
    if minimum_content_owner_id > maximum_content_owner_id
        || minimum_save_data_owner_id > maximum_save_data_owner_id
    {
        return Err(NpdmError::InvalidFsAccessControlLayout);
    }

    let mut descriptor_content_ids = Vec::new();
    descriptor_content_ids.try_reserve_exact(content_owner_id_count)
        .map_err(|_| NpdmError::AllocationFailure)?;
    for index in 0..content_owner_id_count {
        let owner_id = read_u64(fah_descriptor, FS_ACCESS_CONTROL_DESCRIPTOR_SIZE + index * 8)
            .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
        if descriptor_content_ids.contains(&owner_id) {
            return Err(NpdmError::InvalidFsAccessControlLayout);
        }
        descriptor_content_ids.push(owner_id);
    }

    let save_ids_start = FS_ACCESS_CONTROL_DESCRIPTOR_SIZE + content_ids_size;
    let mut descriptor_save_ids = Vec::new();
    descriptor_save_ids.try_reserve_exact(save_data_owner_id_count)
        .map_err(|_| NpdmError::AllocationFailure)?;
    for index in 0..save_data_owner_id_count {
        let owner_id = read_u64(fah_descriptor, save_ids_start + index * 8)
            .ok_or(NpdmError::InvalidFsAccessControlLayout)?;
        if descriptor_save_ids.contains(&owner_id) {
            return Err(NpdmError::InvalidFsAccessControlLayout);
        }
        descriptor_save_ids.push(owner_id);
    }

    let mut authorized_content_ids = Vec::new();
    authorized_content_ids.try_reserve_exact(content_owner_ids.len())
        .map_err(|_| NpdmError::AllocationFailure)?;
    for owner_id in content_owner_ids {
        if descriptor_allows_owner(
            owner_id,
            &descriptor_content_ids,
            minimum_content_owner_id,
            maximum_content_owner_id,
        ) {
            authorized_content_ids.push(owner_id);
        }
    }

    let mut authorized_save_data = Vec::new();
    authorized_save_data.try_reserve_exact(save_data_records.len())
        .map_err(|_| NpdmError::AllocationFailure)?;
    for (owner_id, accessibility) in save_data_records {
        if descriptor_allows_owner(
            owner_id,
            &descriptor_save_ids,
            minimum_save_data_owner_id,
            maximum_save_data_owner_id,
        ) {
            authorized_save_data.push(FsSaveDataOwnerPermission {
                owner_id,
                accessibility,
            });
        }
    }

    Ok(FsAccessControlPolicy {
        flag_bits: data_flags & descriptor_flags & !FS_ACCESS_DEBUG_FLAG,
        content_owner_ids: authorized_content_ids,
        save_data_owner_permissions: authorized_save_data,
    })
}

fn parse_service_access_entries(data: &[u8]) -> Result<Vec<ServiceAccessEntry>, NpdmError> {
    let mut entries = Vec::new();
    let reserve_count = (data.len() / 2).min(MAXIMUM_NPDM_SERVICE_ENTRIES);
    entries.try_reserve_exact(reserve_count)
        .map_err(|_| NpdmError::AllocationFailure)?;
    let mut offset = 0usize;
    while offset < data.len() {
        if entries.len() >= MAXIMUM_NPDM_SERVICE_ENTRIES {
            return Err(NpdmError::InvalidServiceAccessControl);
        }
        let header = *data.get(offset).ok_or(NpdmError::InvalidServiceAccessControl)?;
        // Bits 3..6 are reserved in the SAC entry control byte. Reject
        // unknown flags instead of silently treating malformed metadata as a
        // valid service grant.
        if header & 0x78 != 0 {
            return Err(NpdmError::InvalidServiceAccessControl);
        }
        let name_len = usize::from(header & 0x07) + 1;
        let entry_size = name_len.checked_add(1)
            .ok_or(NpdmError::InvalidServiceAccessControl)?;
        let end = offset.checked_add(entry_size)
            .ok_or(NpdmError::InvalidServiceAccessControl)?;
        let name_slice = data.get(offset + 1..end)
            .ok_or(NpdmError::InvalidServiceAccessControl)?;
        if name_slice.iter().any(|byte| !(0x21..=0x7e).contains(byte)) {
            return Err(NpdmError::InvalidServiceAccessControl);
        }

        let mut name = [0u8; 8];
        name[..name_len].copy_from_slice(name_slice);
        let is_host = header & 0x80 != 0;
        if entries.iter().any(|existing: &ServiceAccessEntry| {
            existing.name_len as usize == name_len
                && existing.name_bytes() == name_slice
        }) {
            return Err(NpdmError::DuplicateServiceAccess);
        }
        entries.push(ServiceAccessEntry {
            name,
            name_len: name_len as u8,
            is_host,
            is_wildcard: name_slice.contains(&b'*'),
        });
        offset = end;
    }
    Ok(entries)
}

/// Match a bounded ACID SAC pattern against one ACI0 service name.
/// Switch service names are at most eight bytes, so a fixed 9-state DP avoids
/// allocation and correctly handles leading, trailing, internal and repeated
/// '*' wildcards.
fn service_name_pattern_matches(pattern: &[u8], requested: &[u8]) -> bool {
    if pattern.len() > 8 || requested.len() > 8 {
        return false;
    }

    let mut previous = [false; 9];
    previous[0] = true;

    for pattern_byte in pattern {
        let mut current = [false; 9];
        if *pattern_byte == b'*' {
            current[0] = previous[0];
            for index in 1..=requested.len() {
                current[index] = previous[index] || current[index - 1];
            }
        } else {
            for index in 1..=requested.len() {
                current[index] =
                    previous[index - 1] && requested[index - 1] == *pattern_byte;
            }
        }
        previous = current;
    }

    previous[requested.len()]
}

fn service_access_entry_is_allowed(
    requested: &ServiceAccessEntry,
    restriction: &ServiceAccessEntry,
) -> bool {
    requested.is_host == restriction.is_host
        && service_name_pattern_matches(restriction.name_bytes(), requested.name_bytes())
}

fn validate_service_access_control(
    restrictions: &[ServiceAccessEntry],
    requested: &[ServiceAccessEntry],
) -> Result<(), NpdmError> {
    for requested_entry in requested {
        if !restrictions.iter().any(|restriction| {
            service_access_entry_is_allowed(requested_entry, restriction)
        }) {
            return Err(NpdmError::ServiceAccessControlNotAuthorized);
        }
    }
    Ok(())
}

/// Parses ACID's signed FAC/SAC restrictions and the ACI0 FAH/SAC requests.
/// ACID subregions must remain inside the signed ACID message extent.
fn parse_npdm_access_controls(
    aci: &[u8],
    acid: &[u8],
    signed_end: usize,
) -> Result<(Option<FsAccessControlPolicy>, Vec<ServiceAccessEntry>), NpdmError> {
    let fac_data = checked_signed_acid_subregion(
        acid,
        0x220,
        0x224,
        signed_end,
        NpdmError::InvalidFsAccessControlLayout,
    )?;
    let fah_descriptor = checked_npdm_subregion(
        aci,
        0x20,
        0x24,
        ACI_HEADER_SIZE,
        NpdmError::InvalidFsAccessControlLayout,
    )?;

    let fs_access_control = match (fac_data, fah_descriptor) {
        (None, None) => None,
        (Some(data), Some(descriptor)) => Some(parse_fs_access_control(data, descriptor)?),
        // A signed ACID FAC without an ACI0 FAH request grants no effective
        // filesystem access. Still parse the signed block so malformed policy
        // metadata cannot be hidden by the missing request descriptor.
        (Some(data), None) => {
            let mut empty_request = [0u8; FS_ACCESS_CONTROL_DESCRIPTOR_SIZE];
            empty_request[0] = FS_ACCESS_CONTROL_VERSION;
            let _ = parse_fs_access_control(data, &empty_request)?;
            None
        }
        // An ACI0 FAH request without a signed ACID FAC grant is not malformed,
        // but every requested filesystem right must be denied. Parse the FAH
        // structure against an empty FAC header to validate its bounded layout.
        (None, Some(descriptor)) => {
            let mut no_grants = [0u8; FS_ACCESS_CONTROL_DATA_HEADER_SIZE];
            no_grants[0] = FS_ACCESS_CONTROL_VERSION;
            let _ = parse_fs_access_control(&no_grants, descriptor)?;
            None
        }
    };

    let acid_sac = checked_signed_acid_subregion(
        acid,
        0x228,
        0x22c,
        signed_end,
        NpdmError::InvalidServiceAccessControl,
    )?;
    let aci_sac = checked_npdm_subregion(
        aci,
        0x28,
        0x2c,
        ACI_HEADER_SIZE,
        NpdmError::InvalidServiceAccessControl,
    )?;

    if aci_sac.is_some_and(|bytes| bytes.len() > SERVICE_ACCESS_CONTROL_MAXIMUM_ACI_SIZE) {
        return Err(NpdmError::InvalidServiceAccessControl);
    }
    let restrictions = match acid_sac {
        Some(bytes) => parse_service_access_entries(bytes)?,
        None => Vec::new(),
    };
    let requested = match aci_sac {
        Some(bytes) => parse_service_access_entries(bytes)?,
        None => Vec::new(),
    };
    validate_service_access_control(&restrictions, &requested)?;

    Ok((fs_access_control, requested))
}

fn validate_kernel_capabilities(
    aci: &[u8],
    acid: &[u8],
) -> Result<Vec<KernelCapability>, NpdmError> {
    let process_words = parse_kac_words(aci, ACI_HEADER_SIZE, 0x30, 0x34)?;
    let restriction_words = parse_kac_words(acid, ACID_HEADER_SIZE, 0x230, 0x234)?;
    validate_kernel_capability_words(&process_words, &restriction_words)
}

const ACID_FAC_OFFSET_FIELD: usize = 0x220;
const ACID_FAC_SIZE_FIELD: usize = 0x224;
const ACID_SAC_OFFSET_FIELD: usize = 0x228;
const ACID_SAC_SIZE_FIELD: usize = 0x22c;
const ACID_KAC_OFFSET_FIELD: usize = 0x230;
const ACID_KAC_SIZE_FIELD: usize = 0x234;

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
        let (second, second_borrow) = first.overflowing_sub(borrow as u64);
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
        let (second, second_carry) = first.overflowing_add(carry as u64);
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

fn project_service_access_entries(
    entries: &[ServiceAccessEntry],
) -> Result<Vec<NpdmServiceAccess>, NpdmError> {
    let mut projected = Vec::new();
    projected.try_reserve_exact(entries.len())
        .map_err(|_| NpdmError::AllocationFailure)?;

    for entry in entries {
        let name_bytes = entry.name_bytes();
        let name_text = core::str::from_utf8(name_bytes)
            .map_err(|_| NpdmError::InvalidServiceAccessControl)?;
        let mut name = String::new();
        name.try_reserve_exact(name_text.len())
            .map_err(|_| NpdmError::AllocationFailure)?;
        name.push_str(name_text);
        projected.push(NpdmServiceAccess {
            name,
            is_server: entry.is_host(),
        });
    }
    Ok(projected)
}

fn authenticate_with_modulus_and_memory_pools(
    image: &[u8],
    trust_modulus: &[u8],
    expected_key_generation: u32,
    memory_pools: &GuestMemoryPools,
) -> Result<AuthenticatedNpdmMetadata, NpdmError> {
    if image.len() < NPDM_HEADER_SIZE || image.len() > MAXIMUM_NPDM_SIZE {
        return Err(NpdmError::InvalidImageSize);
    }
    let image_bytes = u64::try_from(image.len()).map_err(|_| NpdmError::AllocationFailure)?;
    let workspace_bytes = image_bytes.checked_mul(32)
        .ok_or(NpdmError::AllocationFailure)?;
    let retained_bytes = image_bytes.checked_mul(16)
        .ok_or(NpdmError::AllocationFailure)?;
    let retained = memory_pools.reserve_system_core(retained_bytes)
        .map_err(|_| NpdmError::SystemMemoryBudgetExceeded)?;
    let _workspace = memory_pools.reserve_system_temporary(workspace_bytes)
        .map_err(|_| NpdmError::SystemMemoryBudgetExceeded)?;
    let mut metadata = authenticate_with_modulus(image, trust_modulus, expected_key_generation)?;
    metadata._memory_reservation = Some(retained);
    Ok(metadata)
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

    // Work from one bounded snapshot throughout authentication.
    let mut stable_image = Vec::new();
    stable_image
        .try_reserve_exact(image.len())
        .map_err(|_| NpdmError::AllocationFailure)?;
    stable_image.extend_from_slice(image);

    let actual_generation =
        read_u32(&stable_image, 0x04).ok_or(NpdmError::InvalidImageSize)?;
    if actual_generation != expected_key_generation {
        return Err(NpdmError::SignatureKeyGenerationMismatch);
    }

    // Before ACID authentication, resolve only the ACID extent and the signed
    // message size. Do not decode ACI0 policy, KAC, FAC, SAC, or thread policy.
    let acid_offset = read_u32(&stable_image, 0x78).ok_or(NpdmError::SectionOutOfBounds)?;
    let acid_size = read_u32(&stable_image, 0x7c).ok_or(NpdmError::SectionOutOfBounds)?;
    if !contains_range(
        stable_image.len(),
        acid_offset,
        acid_size,
        NPDM_HEADER_SIZE,
        ACID_HEADER_SIZE,
    ) {
        return Err(NpdmError::SectionOutOfBounds);
    }

    let acid_start =
        usize::try_from(acid_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let acid_len =
        usize::try_from(acid_size).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let acid_end = acid_start
        .checked_add(acid_len)
        .ok_or(NpdmError::SectionOutOfBounds)?;
    let acid = stable_image
        .get(acid_start..acid_end)
        .ok_or(NpdmError::SectionOutOfBounds)?;
    if acid_len < ACID_HEADER_SIZE {
        return Err(NpdmError::SectionOutOfBounds);
    }

    let signed_size =
        read_u32(acid, 0x204).ok_or(NpdmError::AcidSignedExtentInvalid)?;
    let signed_size_usize =
        usize::try_from(signed_size).map_err(|_| NpdmError::AcidSignedExtentInvalid)?;
    if signed_size_usize < 0x140 || signed_size_usize > acid_len - 0x100 {
        return Err(NpdmError::AcidSignedExtentInvalid);
    }
    let signed_end = 0x100usize
        .checked_add(signed_size_usize)
        .ok_or(NpdmError::AcidSignedExtentInvalid)?;

    // Verify that optional ACID descriptor bodies are completely contained by
    // the signed message. This is only an extent check; no descriptor content
    // is interpreted until the signature has passed.
    for (offset_field, size_field) in [
        (ACID_FAC_OFFSET_FIELD, ACID_FAC_SIZE_FIELD),
        (ACID_SAC_OFFSET_FIELD, ACID_SAC_SIZE_FIELD),
        (ACID_KAC_OFFSET_FIELD, ACID_KAC_SIZE_FIELD),
    ] {
        let extent_error = if offset_field == ACID_KAC_OFFSET_FIELD {
            NpdmError::AcidKernelFlagsNotSigned
        } else {
            NpdmError::AcidAccessControlNotSigned
        };
        let offset = read_u32(acid, offset_field).ok_or(extent_error)?;
        let size = read_u32(acid, size_field).ok_or(extent_error)?;
        if offset == 0 && size == 0 {
            continue;
        }
        let end = u64::from(offset)
            .checked_add(u64::from(size))
            .ok_or(extent_error)?;
        if offset < ACID_HEADER_SIZE as u32 || size == 0 || end > signed_end as u64 {
            return Err(extent_error);
        }
    }

    let signature = acid
        .get(..RSA2048_BYTES)
        .ok_or(NpdmError::SectionOutOfBounds)?;
    let signed_message = acid
        .get(0x100..signed_end)
        .ok_or(NpdmError::AcidSignedExtentInvalid)?;
    if !verify_rsa2048_pss_sha256(signature, trust_modulus, signed_message) {
        return Err(NpdmError::SignatureVerificationFailed);
    }

    // The NCA Sign2 modulus resides in the ACID header at 0x100..0x200.
    // Those bytes are included in the signed message verified immediately
    // above, so this public key is trusted only after ACID authentication.
    let nca_header_signature2_modulus: [u8; RSA2048_BYTES] = acid
        .get(0x100..0x200)
        .ok_or(NpdmError::AcidSignedExtentInvalid)?
        .try_into()
        .map_err(|_| NpdmError::AcidSignedExtentInvalid)?;

    // Only after the ACID signature succeeds do we inspect process descriptors
    // and construct any authenticated policy result.
    let affinity = parse_npdm_thread_affinity(&stable_image)?;

    let aci_offset = read_u32(&stable_image, 0x70).ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_size = read_u32(&stable_image, 0x74).ok_or(NpdmError::SectionOutOfBounds)?;
    if !contains_range(
        stable_image.len(),
        aci_offset,
        aci_size,
        NPDM_HEADER_SIZE,
        ACI_HEADER_SIZE,
    ) {
        return Err(NpdmError::SectionOutOfBounds);
    }
    let aci_start =
        usize::try_from(aci_offset).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let aci_len =
        usize::try_from(aci_size).map_err(|_| NpdmError::SectionOutOfBounds)?;
    let aci_end = aci_start
        .checked_add(aci_len)
        .ok_or(NpdmError::SectionOutOfBounds)?;
    if aci_start < acid_end && acid_start < aci_end {
        return Err(NpdmError::SectionsOverlap);
    }
    let aci = stable_image
        .get(aci_start..aci_end)
        .ok_or(NpdmError::SectionOutOfBounds)?;
    let aci_program_id =
        read_u64(aci, 0x10).ok_or(NpdmError::SectionOutOfBounds)?;

    let acid_flags = read_u32(acid, 0x20c).ok_or(NpdmError::SectionOutOfBounds)?;
    if acid_flags & PRODUCTION_FLAG == 0 {
        return Err(NpdmError::NonProductionAcid);
    }
    let minimum_program_id =
        read_u64(acid, 0x210).ok_or(NpdmError::SectionOutOfBounds)?;
    let maximum_program_id =
        read_u64(acid, 0x218).ok_or(NpdmError::SectionOutOfBounds)?;
    if minimum_program_id > maximum_program_id
        || aci_program_id < minimum_program_id
        || aci_program_id > maximum_program_id
    {
        return Err(NpdmError::ProgramIdOutsideAcidRange);
    }

    let kernel_capabilities = validate_kernel_capabilities(aci, acid)?;
    let (fs_access_control, service_access_control) =
        parse_npdm_access_controls(aci, acid, signed_end)?;
    let filesystem_permissions = fs_access_control
        .as_ref()
        .map(FsAccessControlPolicy::flag_bits)
        .unwrap_or(0);
    let services = project_service_access_entries(&service_access_control)?;

    Ok(AuthenticatedNpdmMetadata {
        thread_affinity: affinity,
        program_id: aci_program_id,
        signature_key_generation: actual_generation,
        nca_header_signature2_modulus,
        kernel_capabilities,
        filesystem_permissions,
        services,
        fs_access_control,
        service_access_control,
        _memory_reservation: None,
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

/// Authenticates NPDM while charging bounded parser scratch and the retained
/// policy object to the System pool. The workspace lease is released on every
/// return path; the retained lease follows AuthenticatedNpdmMetadata lifetime.
pub fn authenticate_retail_npdm_with_memory_pools(
    image: &[u8],
    memory_pools: &GuestMemoryPools,
) -> Result<AuthenticatedNpdmMetadata, NpdmError> {
    if image.len() < NPDM_HEADER_SIZE || image.len() > MAXIMUM_NPDM_SIZE {
        return Err(NpdmError::InvalidImageSize);
    }
    let image_bytes = u64::try_from(image.len()).map_err(|_| NpdmError::AllocationFailure)?;
    // Parser scratch includes the stable NPDM snapshot, KAC/FAC/SAC decode
    // vectors and hash-set working storage. The retained multiplier covers
    // owned capability, filesystem-owner and service-policy collections.
    let workspace_bytes = image_bytes.checked_mul(32)
        .ok_or(NpdmError::AllocationFailure)?;
    let retained_bytes = image_bytes.checked_mul(16)
        .ok_or(NpdmError::AllocationFailure)?;
    let retained = memory_pools.reserve_system_core(retained_bytes)
        .map_err(|_| NpdmError::SystemMemoryBudgetExceeded)?;
    let _workspace = memory_pools.reserve_system_temporary(workspace_bytes)
        .map_err(|_| NpdmError::SystemMemoryBudgetExceeded)?;

    let key_generation = read_u32(image, 0x04).ok_or(NpdmError::InvalidImageSize)?;
    let root = match key_generation {
        0 => parse_hex_256(RETAIL_ROOT_GENERATION_0_HEX)?,
        1 => parse_hex_256(RETAIL_ROOT_GENERATION_1_HEX)?,
        _ => return Err(NpdmError::UnsupportedKeyGeneration),
    };
    let mut metadata = authenticate_with_modulus(image, &root, key_generation)?;
    metadata._memory_reservation = Some(retained);
    Ok(metadata)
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
        && FS_ACCESS_CONTROL_VERSION == 1
        && FS_ACCESS_CONTROL_DATA_HEADER_SIZE == 0x1c
        && FS_ACCESS_CONTROL_DESCRIPTOR_SIZE == 0x2c
        && SERVICE_ACCESS_CONTROL_MAXIMUM_ACI_SIZE == 0x200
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
    const TEST_NCA_SIGN2_MODULUS_HEX: &str = "a3f1d51de92c684fef798aba786680bcf9d8f6eaf0e9be0f0f551e246afb9c56c0ac459fed85c05ad4a060ec9cf943ccac61c9085b7e535db4307a2676cd8aae49c55648f5524730c73def1b1e7ad12bd9d83db7e430d47ca1f3ecc9c806044e297965e531998d9d13a85c22bf87ddd154c1b976f595d2f630dbacda685c436bb59903ed485161f1f95b0d6ba89c1dc29c7f70a0e2efa936d8e343bd2d970c81718cd441bf11cb595e63d54309b821c323d0c61dad7f3205b504dd66a6a2050c283ac61f7e335828a1fce3db57115d964be25410457569a705c66ae64c7fabcb9658aa7ed2f6c76cbea5c2535e2da0e420ba8edde8f29f421e0aeea3834f6cab";
    const TEST_NCA_SIGN2_SIGNATURE_HEX: &str = "57d32f8122f9c4e525b992ed523a423529031a2d9cdc25b42bc1acf352a653fae23f1f952ae9ca76a3eb24a147b8b54051316982242c53a816b2b6de53450b829efd12f2b0a9770eb67ab30d82363d5372cd630efa282c6628bbd1a3501238c533758e82b882c6ded825130b142eca5be9317fef362ad3f836bd0015f6c89d04e6defcb0813cfc49ec0573ab3454dd4c3b5d70b8e18f148e904d575d038551c31ffb5f200c55ab86e838a6a93e535338fb7caddb9b7e4ec46007ffeed35db43a2f259f5e66e732ce2baaa3d9033f504951080d79ed324a7bd58d4314cc56eede1f679dc5129af8b844064899e0c07f890139286e40daeddb3f40237a246920be";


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
        const ACI_SIZE: usize = 0x60;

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

    fn make_fs_access_fixture() -> (Vec<u8>, Vec<u8>) {
        let content_offset = FS_ACCESS_CONTROL_DATA_HEADER_SIZE;
        let content_size = 4 + 3 * 8;
        let save_offset = content_offset + content_size;
        let save_size = 4 + 4 + 3 * 8;
        let mut fac = vec![0u8; save_offset + save_size];

        fac[0] = FS_ACCESS_CONTROL_VERSION;
        let flags = (1u64 << 13) | (1u64 << 5) | FS_ACCESS_DEBUG_FLAG;
        put64(&mut fac, 4, flags);
        put32(&mut fac, 12, content_offset as u32);
        put32(&mut fac, 16, content_size as u32);
        put32(&mut fac, 20, save_offset as u32);
        put32(&mut fac, 24, save_size as u32);

        put32(&mut fac, content_offset, 3);
        put64(&mut fac, content_offset + 4, 100);
        put64(&mut fac, content_offset + 12, 200);
        put64(&mut fac, content_offset + 20, 300);

        put32(&mut fac, save_offset, 3);
        fac[save_offset + 4] = 1; // read
        fac[save_offset + 5] = 3; // read + write
        fac[save_offset + 6] = 0; // no access
        put64(&mut fac, save_offset + 8, 100);
        put64(&mut fac, save_offset + 16, 200);
        put64(&mut fac, save_offset + 24, 300);

        let content_ids = [100u64, 300u64];
        let save_ids = [100u64, 300u64];
        let mut fah = vec![0u8; FS_ACCESS_CONTROL_DESCRIPTOR_SIZE + 16 + 16];
        fah[0] = FS_ACCESS_CONTROL_VERSION;
        fah[1] = content_ids.len() as u8;
        fah[2] = save_ids.len() as u8;
        put64(&mut fah, 4, flags);
        for (index, id) in content_ids.iter().enumerate() {
            put64(&mut fah, FS_ACCESS_CONTROL_DESCRIPTOR_SIZE + index * 8, *id);
        }
        let save_ids_start = FS_ACCESS_CONTROL_DESCRIPTOR_SIZE + content_ids.len() * 8;
        for (index, id) in save_ids.iter().enumerate() {
            put64(&mut fah, save_ids_start + index * 8, *id);
        }
        (fac, fah)
    }

    fn encode_sac_entry(name: &[u8], is_host: bool) -> Vec<u8> {
        assert!(!name.is_empty() && name.len() <= 8);
        assert!(!name.iter().any(|value| *value == 0));
        let header = ((name.len() - 1) as u8) | if is_host { 0x80 } else { 0 };
        let mut entry = Vec::with_capacity(name.len() + 1);
        entry.push(header);
        entry.extend_from_slice(name);
        entry
    }

    fn append_entries(entries: &[(&[u8], bool)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (name, is_host) in entries {
            bytes.extend_from_slice(&encode_sac_entry(name, *is_host));
        }
        bytes
    }

    fn make_npdm_access_fixture(
        fac: &[u8],
        fah: &[u8],
        acid_sac: &[u8],
        aci_sac: &[u8],
    ) -> (Vec<u8>, Vec<u8>, usize) {
        let mut acid = vec![0u8; ACID_HEADER_SIZE];
        let fac_offset = acid.len();
        acid.extend_from_slice(fac);
        let acid_sac_offset = acid.len();
        acid.extend_from_slice(acid_sac);
        if !fac.is_empty() {
            put32(&mut acid, 0x220, fac_offset as u32);
            put32(&mut acid, 0x224, fac.len() as u32);
        }
        if !acid_sac.is_empty() {
            put32(&mut acid, 0x228, acid_sac_offset as u32);
            put32(&mut acid, 0x22c, acid_sac.len() as u32);
        }

        let mut aci = vec![0u8; ACI_HEADER_SIZE];
        let fah_offset = aci.len();
        aci.extend_from_slice(fah);
        let aci_sac_offset = aci.len();
        aci.extend_from_slice(aci_sac);
        if !fah.is_empty() {
            put32(&mut aci, 0x20, fah_offset as u32);
            put32(&mut aci, 0x24, fah.len() as u32);
        }
        if !aci_sac.is_empty() {
            put32(&mut aci, 0x28, aci_sac_offset as u32);
            put32(&mut aci, 0x2c, aci_sac.len() as u32);
        }

        let signed_end = acid.len();
        (aci, acid, signed_end)
    }


    #[test]
    fn intersects_fac_flags_and_filters_content_and_save_data_owners() {
        let (fac, fah) = make_fs_access_fixture();
        let policy = parse_fs_access_control(&fac, &fah).unwrap();

        assert_eq!(policy.flag_bits(), (1u64 << 13) | (1u64 << 5));
        assert!(policy.allows_flag(13));
        assert!(policy.allows_flag(5));
        assert!(!policy.allows_flag(62));
        assert!(!policy.allows_flag(12));
        assert!(!policy.allows_flag(63));
        assert_eq!(policy.content_owner_ids(), &[100, 300]);
        assert!(policy.has_content_owner_id(100));
        assert!(!policy.has_content_owner_id(200));
        assert_eq!(policy.save_data_owner_permissions().len(), 2);

        let owner_100 = policy.save_data_accessibility(100).unwrap();
        assert!(owner_100.can_read());
        assert!(!owner_100.can_write());

        let owner_300 = policy.save_data_accessibility(300).unwrap();
        assert!(!owner_300.can_read());
        assert!(!owner_300.can_write());
        assert!(policy.save_data_accessibility(200).is_none());
    }

    #[test]
    fn rejects_malformed_fac_owner_tables_and_unsupported_versions() {
        let (mut fac, fah) = make_fs_access_fixture();
        put32(&mut fac, FS_ACCESS_CONTROL_DATA_HEADER_SIZE, 9);
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );

        let (mut fac, fah) = make_fs_access_fixture();
        fac[0] = FS_ACCESS_CONTROL_VERSION + 1;
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::UnsupportedFsAccessControlVersion)
        );

        let (mut fac, fah) = make_fs_access_fixture();
        fac[0x3c] = 0x80; // reserved accessibility bits are not accepted
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );

        let (fac, mut fah) = make_fs_access_fixture();
        fah[0] = FS_ACCESS_CONTROL_VERSION + 1;
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::UnsupportedFsAccessControlVersion)
        );
    }

    #[test]
    fn supports_fac_owner_ranges_and_full_permission_flag() {
        let (mut fac, mut fah) = make_fs_access_fixture();
        fah[1] = 0;
        fah[2] = 0;
        fah.truncate(FS_ACCESS_CONTROL_DESCRIPTOR_SIZE);
        put64(&mut fah, 12, 150);
        put64(&mut fah, 20, 250);
        put64(&mut fah, 28, 100);
        put64(&mut fah, 36, 250);
        let policy = parse_fs_access_control(&fac, &fah).unwrap();
        assert_eq!(policy.content_owner_ids(), &[200]);
        assert_eq!(
            policy.save_data_owner_permissions()
                .iter()
                .map(|permission| permission.owner_id())
                .collect::<Vec<_>>(),
            vec![100, 200]
        );

        let full = FS_ACCESS_FULL_PERMISSION_FLAG;
        put64(&mut fac, 4, full);
        put64(&mut fah, 4, full);
        let full_policy = parse_fs_access_control(&fac, &fah).unwrap();
        assert!(full_policy.allows_flag(0));
        assert!(!full_policy.allows_flag(62));
        assert!(full_policy.allows_flag(63));
        assert!(!full_policy.allows_flag(64));
    }

    #[test]
    fn rejects_duplicate_fac_owner_ids_and_nonzero_reserved_padding() {
        let (mut fac, fah) = make_fs_access_fixture();
        let content_region = read_u32(&fac, 12).unwrap() as usize;
        // Duplicate the first content owner into the next slot.
        let first_id = read_u64(&fac, content_region + 4).unwrap();
        put64(&mut fac, content_region + 12, first_id);
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );

        let (mut fac, fah) = make_fs_access_fixture();
        let save_region = read_u32(&fac, 20).unwrap() as usize;
        // Three accessibility bytes are followed by one reserved padding byte.
        fac[save_region + 7] = 1;
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );
    }

    #[test]
    fn rejects_nonzero_fac_reserved_header_bytes_and_invalid_owner_ranges() {
        let (mut fac, fah) = make_fs_access_fixture();
        fac[1] = 1;
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );

        let (fac, mut fah) = make_fs_access_fixture();
        put64(&mut fah, 12, 300);
        put64(&mut fah, 20, 200);
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );
    }

    #[test]
    fn rejects_overlapping_fac_regions_and_truncated_fah_owner_lists() {
        let (mut fac, fah) = make_fs_access_fixture();
        let content_offset = read_u32(&fac, 12).unwrap();
        put32(&mut fac, 20, content_offset);
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );

        let (fac, mut fah) = make_fs_access_fixture();
        fah[1] = u8::MAX;
        assert_eq!(
            parse_fs_access_control(&fac, &fah).err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );
    }

    #[test]
    fn validates_sac_exact_names_wildcards_and_host_services() {
        let acid_sac = append_entries(&[
            (b"sm", false),
            (b"fsp-*", false),
            (b"htc*", true),
        ]);
        let aci_sac = append_entries(&[
            (b"sm", false),
            (b"fsp-srv", false),
            (b"htc-mit", true),
        ]);
        let restrictions = parse_service_access_entries(&acid_sac).unwrap();
        let requested = parse_service_access_entries(&aci_sac).unwrap();
        validate_service_access_control(&restrictions, &requested).unwrap();

        assert_eq!(requested.len(), 3);
        assert_eq!(requested[0].name_bytes(), b"sm");
        assert!(!requested[0].is_host());
        assert_eq!(requested[1].name_bytes(), b"fsp-srv");
        assert_eq!(requested[2].name_bytes(), b"htc-mit");
        assert!(requested[2].is_host());
        assert!(!requested[2].is_wildcard());
    }

    #[test]
    fn sac_wildcard_matching_handles_internal_repeated_and_multiple_stars() {
        let cases: &[(&[u8], &[u8], bool)] = &[
            (b"f*o", b"foo", true),
            (b"f**o", b"foo", true),
            (b"*o", b"foo", true),
            (b"f*", b"foo", true),
            (b"*", b"foo", true),
            (b"f*o*x", b"foobarcx", true),
            (b"f*o", b"fo", true),
            (b"f*o", b"bar", false),
        ];
        for (pattern, requested, expected) in cases {
            assert_eq!(
                service_name_pattern_matches(pattern, requested),
                *expected,
                "pattern {:?}, requested {:?}",
                pattern,
                requested
            );
        }

        let restriction = parse_service_access_entries(&encode_sac_entry(b"f*o", false)).unwrap();
        let request = parse_service_access_entries(&encode_sac_entry(b"foo", false)).unwrap();
        validate_service_access_control(&restriction, &request).unwrap();
    }

    #[test]
    fn rejects_service_access_lists_over_the_record_limit() {
        let mut encoded = Vec::new();
        for index in 0..=MAXIMUM_NPDM_SERVICE_ENTRIES {
            let first = 0x21 + (index / 94) as u8;
            let second = 0x21 + (index % 94) as u8;
            encoded.push(0x01); // two-byte service name
            encoded.push(first);
            encoded.push(second);
        }
        assert_eq!(
            parse_service_access_entries(&encoded).err(),
            Some(NpdmError::InvalidServiceAccessControl)
        );
    }

    #[test]
    fn rejects_sac_host_wildcard_and_service_escalation() {
        let exact_restriction = parse_service_access_entries(&encode_sac_entry(b"sm", false)).unwrap();
        let host_request = parse_service_access_entries(&encode_sac_entry(b"sm", true)).unwrap();
        assert_eq!(
            validate_service_access_control(&exact_restriction, &host_request).err(),
            Some(NpdmError::ServiceAccessControlNotAuthorized)
        );

        let exact_request = parse_service_access_entries(&encode_sac_entry(b"sm", false)).unwrap();
        let wildcard_request = parse_service_access_entries(&encode_sac_entry(b"sm*", false)).unwrap();
        assert_eq!(
            validate_service_access_control(&exact_request, &wildcard_request).err(),
            Some(NpdmError::ServiceAccessControlNotAuthorized)
        );

        let wildcard_restriction = parse_service_access_entries(&encode_sac_entry(b"fsp-*", false)).unwrap();
        let unrelated_request = parse_service_access_entries(&encode_sac_entry(b"ncm", false)).unwrap();
        assert_eq!(
            validate_service_access_control(&wildcard_restriction, &unrelated_request).err(),
            Some(NpdmError::ServiceAccessControlNotAuthorized)
        );
    }

    #[test]
    fn rejects_reserved_sac_control_bits_and_duplicate_service_entries() {
        assert_eq!(
            parse_service_access_entries(&[0x08, b'a']).err(),
            Some(NpdmError::InvalidServiceAccessControl)
        );
        assert_eq!(
            parse_service_access_entries(&[0x00, b'a', 0x00, b'a']).err(),
            Some(NpdmError::DuplicateServiceAccess)
        );
        // Repeated service names are invalid even if the host flag differs.
        assert_eq!(
            parse_service_access_entries(&[0x00, b'a', 0x80, b'a']).err(),
            Some(NpdmError::DuplicateServiceAccess)
        );
    }

    #[test]
    fn rejects_truncated_and_oversized_sac_entries() {
        assert_eq!(
            parse_service_access_entries(&[0x07, b'f', b's']).err(),
            Some(NpdmError::InvalidServiceAccessControl)
        );
        assert_eq!(
            parse_service_access_entries(&[0x00, 0]).err(),
            Some(NpdmError::InvalidServiceAccessControl)
        );

        let oversized = vec![b'x'; SERVICE_ACCESS_CONTROL_MAXIMUM_ACI_SIZE + 1];
        assert_eq!(
            parse_npdm_access_controls(
                &{
                    let mut aci = vec![0u8; ACI_HEADER_SIZE + oversized.len()];
                    put32(&mut aci, 0x28, ACI_HEADER_SIZE as u32);
                    put32(&mut aci, 0x2c, oversized.len() as u32);
                    aci[ACI_HEADER_SIZE..].copy_from_slice(&oversized);
                    aci
                },
                &vec![0u8; ACID_HEADER_SIZE],
                ACID_HEADER_SIZE,
            )
            .err(),
            Some(NpdmError::InvalidServiceAccessControl)
        );
    }

    #[test]
    fn rejects_inconsistent_empty_access_control_offsets() {
        let mut aci = vec![0u8; ACI_HEADER_SIZE + 8];
        put32(&mut aci, 0x20, ACI_HEADER_SIZE as u32);
        put32(&mut aci, 0x24, 0);
        assert_eq!(
            checked_npdm_subregion(
                &aci,
                0x20,
                0x24,
                ACI_HEADER_SIZE,
                NpdmError::InvalidFsAccessControlLayout,
            )
            .err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );

        let mut acid = vec![0u8; ACID_HEADER_SIZE + 8];
        put32(&mut acid, 0x220, ACID_HEADER_SIZE as u32);
        put32(&mut acid, 0x224, 0);
        assert_eq!(
            checked_signed_acid_subregion(
                &acid,
                0x220,
                0x224,
                acid.len(),
                NpdmError::InvalidFsAccessControlLayout,
            )
            .err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );

        assert_eq!(
            checked_data_region(&vec![0u8; FS_ACCESS_CONTROL_DATA_HEADER_SIZE + 8],
                FS_ACCESS_CONTROL_DATA_HEADER_SIZE as u32, 0)
                .err(),
            Some(NpdmError::InvalidFsAccessControlLayout)
        );
    }

    #[test]
    fn missing_aci_fah_denies_all_filesystem_rights() {
        let (fac, _) = make_fs_access_fixture();
        let acid_sac = Vec::new();
        let aci_sac = Vec::new();
        let (aci, acid, signed_end) =
            make_npdm_access_fixture(&fac, &[], &acid_sac, &aci_sac);

        let (filesystem, services) =
            parse_npdm_access_controls(&aci, &acid, signed_end).unwrap();
        assert!(filesystem.is_none());
        assert!(services.is_empty());
    }

    #[test]
    fn authorizes_fac_and_sac_only_inside_signed_acid_extent() {
        let (fac, fah) = make_fs_access_fixture();
        let acid_sac = append_entries(&[(b"sm", false), (b"fsp-*", false)]);
        let aci_sac = append_entries(&[(b"sm", false), (b"fsp-srv", false)]);
        let (aci, acid, signed_end) =
            make_npdm_access_fixture(&fac, &fah, &acid_sac, &aci_sac);

        let (fs, services) = parse_npdm_access_controls(&aci, &acid, signed_end).unwrap();
        assert!(fs.is_some());
        assert_eq!(services.len(), 2);

        assert_eq!(
            parse_npdm_access_controls(&aci, &acid, signed_end - 1).err(),
            Some(NpdmError::InvalidServiceAccessControl)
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
    fn verifies_nca_sign2_with_only_the_authenticated_acid_modulus() {
        let image = signed_npdm_fixture();
        let mut authenticated =
            authenticate_npdm_with_trust_modulus_for_tests(&image, &test_modulus(), 0).unwrap();

        // This fixture override exercises the NCA Sign2 primitive with a
        // generated test key. Production obtains these exact bytes from the
        // already signed ACID descriptor in authenticate_with_modulus.
        authenticated.nca_header_signature2_modulus =
            decode_hex::<RSA2048_BYTES>(TEST_NCA_SIGN2_MODULUS_HEX);

        let mut header = [0u8; crate::nca_header_signature::NCA_MAIN_HEADER_SIZE];
        let signature = decode_hex::<RSA2048_BYTES>(TEST_NCA_SIGN2_SIGNATURE_HEX);
        header[0x100..0x200].copy_from_slice(&signature);
        for index in 0..crate::nca_header_signature::NCA_HEADER_SIGNED_BODY_SIZE {
            header[0x200 + index] = (index * 5 + 3) as u8;
        }
        header[0x210..0x218].copy_from_slice(&authenticated.program_id().to_le_bytes());

        assert_eq!(
            crate::nca_header_signature::verify_nca_header_sign2_for_authenticated_header(
                &header,
                &authenticated,
            ),
            Ok(())
        );

        let mut tampered_signature = header;
        tampered_signature[0x120] ^= 0x01;
        assert_eq!(
            crate::nca_header_signature::verify_nca_header_sign2_for_authenticated_header(
                &tampered_signature,
                &authenticated,
            ),
            Err(crate::nca_header_signature::NcaHeaderSign2Error::SignatureMismatch)
        );

        let mut wrong_program_id = header;
        wrong_program_id[0x210] ^= 0x01;
        assert_eq!(
            crate::nca_header_signature::verify_nca_header_sign2_for_authenticated_header(
                &wrong_program_id,
                &authenticated,
            ),
            Err(crate::nca_header_signature::NcaHeaderSign2Error::ProgramIdMismatch)
        );

        authenticated.nca_header_signature2_modulus[0] &= 0x7f;
        assert_eq!(
            crate::nca_header_signature::verify_nca_header_sign2_for_authenticated_header(
                &header,
                &authenticated,
            ),
            Err(crate::nca_header_signature::NcaHeaderSign2Error::InvalidPublicKey)
        );
    }

    #[test]
    fn rejects_malformed_fac_contents_as_signature_failure_before_interpretation() {
        let mut image = signed_npdm_fixture();
        let acid_start = read_u32(&image, 0x78).unwrap() as usize;

        // Keep the FAC extent inside the ACID signed-message boundary, but
        // make its contents structurally too short. The image signature is now
        // invalid because the signed header was changed. Authentication must
        // fail on the signature before parsing the malformed FAC payload.
        put32(&mut image, acid_start + ACID_FAC_OFFSET_FIELD, ACID_HEADER_SIZE as u32);
        put32(&mut image, acid_start + ACID_FAC_SIZE_FIELD, 4);

        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &test_modulus(), 0).err(),
            Some(NpdmError::SignatureVerificationFailed)
        );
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
        let expected_nca_sign2_modulus: [u8; RSA2048_BYTES] =
            core::array::from_fn(|index| (index * 7 + 3) as u8);
        assert_eq!(
            authenticated.nca_header_signature2_modulus(),
            &expected_nca_sign2_modulus
        );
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
        assert!(authenticated.fs_access_control().is_none());
        assert!(authenticated.service_access_control().is_empty());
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
    fn rejects_aci0_service_requests_not_present_in_signed_acid() {
        let modulus = test_modulus();
        let mut image = signed_npdm_fixture();
        let aci_offset = read_u32(&image, 0x70).unwrap() as usize;
        let sac_offset = 0x60;
        image.resize(aci_offset + sac_offset + 4, 0);
        put32(&mut image, 0x74, (sac_offset + 4) as u32);
        put32(&mut image, aci_offset + 0x28, sac_offset as u32);
        put32(&mut image, aci_offset + 0x2c, 4);
        image[aci_offset + sac_offset] = 2;
        image[aci_offset + sac_offset + 1..aci_offset + sac_offset + 4]
            .copy_from_slice(b"foo");
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::ServiceAccessControlNotAuthorized)
        );
    }

    #[test]
    fn rejects_acid_fac_outside_signed_extent() {
        let modulus = test_modulus();
        let mut image = signed_npdm_fixture();
        put32(&mut image, 0x80 + ACID_FAC_OFFSET_FIELD, 0x244);
        put32(&mut image, 0x80 + ACID_FAC_SIZE_FIELD, FS_ACCESS_CONTROL_DATA_HEADER_SIZE as u32);
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::AcidAccessControlNotSigned)
        );
    }

    #[test]
    fn rejects_tampered_acid_signature_before_parsing_fac_sac_or_kac_payloads() {
        let mut image = signed_npdm_fixture();
        let acid_start = read_u32(&image, 0x78).unwrap() as usize;

        // Keep all three descriptor extents wholly inside the signed ACID
        // message, but point FAC and SAC at the four-byte KAC payload. That
        // payload is also changed to an unsupported KAC word. If any policy
        // parser runs before PSS verification, this fixture is rejected for a
        // descriptor error instead of the signature failure below.
        put32(&mut image, acid_start + ACID_FAC_OFFSET_FIELD, 0x240);
        put32(&mut image, acid_start + ACID_FAC_SIZE_FIELD, 4);
        put32(&mut image, acid_start + ACID_SAC_OFFSET_FIELD, 0x240);
        put32(&mut image, acid_start + ACID_SAC_SIZE_FIELD, 4);
        put32(&mut image, acid_start + ACID_KAC_OFFSET_FIELD, 0x240);
        put32(&mut image, acid_start + ACID_KAC_SIZE_FIELD, 4);
        put32(&mut image, acid_start + 0x240, u32::MAX);
        image[acid_start] ^= 0x80;

        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &test_modulus(), 0).err(),
            Some(NpdmError::SignatureVerificationFailed)
        );
    }

    #[test]
    fn rejects_bad_acid_signature_before_parsing_malformed_process_policy() {
        const ACID_OFFSET: usize = 0x80;
        const ACI_OFFSET: usize = ACID_OFFSET + 0x244;
        let modulus = test_modulus();
        let mut image = signed_npdm_fixture();

        // Corrupt the untrusted ACI0 policy descriptors and ACID signature at
        // the same time. Authentication must stop at the failed signature,
        // before malformed FAH, SAC or KAC bytes are interpreted.
        put32(&mut image, ACI_OFFSET + 0x20, 0x50); // truncated FAH offset
        put32(&mut image, ACI_OFFSET + 0x24, 1);    // invalid FAH size
        put32(&mut image, ACI_OFFSET + 0x28, 0x60); // out-of-bounds SAC
        put32(&mut image, ACI_OFFSET + 0x2c, 2);
        put32(&mut image, ACI_OFFSET + 0x40, 0x3);  // unknown KAC descriptor
        image[ACID_OFFSET] ^= 0x80;

        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::SignatureVerificationFailed)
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
    fn rejects_tampered_nonproduction_acid_before_policy_and_bad_signed_extents() {
        let modulus = test_modulus();

        // Changing the signed production flag without re-signing must fail
        // authentication before the production-policy check is interpreted.
        let mut image = signed_npdm_fixture();
        put32(&mut image, 0x80 + 0x20c, 0);
        assert_eq!(
            authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).err(),
            Some(NpdmError::SignatureVerificationFailed)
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
    fn pool_aware_authentication_retains_and_releases_npdm_policy_charge() {
        let plan = crate::guest_memory_pools::GuestMemoryPoolPlan::calculate(
            crate::guest_memory_pools::MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            crate::guest_memory_pools::APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let image = signed_npdm_fixture();
        let metadata = authenticate_with_modulus_and_memory_pools(
            &image,
            &test_modulus(),
            0,
            &pools,
        ).unwrap();
        let charged = pools.snapshot().system_core_used_bytes;
        assert!(charged > 0);
        drop(metadata);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn pool_aware_authentication_rolls_back_reservation_when_workspace_is_exhausted() {
        let plan = crate::guest_memory_pools::GuestMemoryPoolPlan::calculate(
            crate::guest_memory_pools::MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            crate::guest_memory_pools::APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let image = signed_npdm_fixture();
        let limit = pools.snapshot().system_core_limit_bytes;
        let blocker = pools.reserve_system_temporary(limit - 20_000).unwrap();
        let before = pools.snapshot().system_core_used_bytes;
        assert_eq!(
            authenticate_with_modulus_and_memory_pools(
                &image,
                &test_modulus(),
                0,
                &pools,
            ).err(),
            Some(NpdmError::SystemMemoryBudgetExceeded),
        );
        assert_eq!(pools.snapshot().system_core_used_bytes, before);
        drop(blocker);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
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
