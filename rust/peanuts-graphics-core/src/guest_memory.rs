//! Sparse, permission-checked guest virtual memory owned entirely by Rust.
//! Logical mappings reserve guest address space; 4 KiB host backing pages are
//! committed lazily on writes, keeping large guest heaps sparse.
use crate::guest_memory_budget::{
    DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES,
    MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};
#[cfg(test)]
use crate::guest_memory_budget::{SWITCH_STANDARD_APPLICATION_POOL_BYTES, SWITCH_STANDARD_DRAM_BYTES};

pub const PAGE_SIZE: usize = 4096;
type GuestBackingPage = Box<[u8; PAGE_SIZE]>;
type GuestBackingSlot = Arc<RwLock<Option<GuestBackingPage>>>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuestPageCompressionCodec {
    Lz4Block,
    ZstdRleFrame,
    ZstdFrame,
}

#[derive(Clone, Debug)]
struct CompressedGuestPage {
    codec: GuestPageCompressionCodec,
    bytes: Vec<u8>,
}

/// Hard upper bound for one background Zstandard recompression slice.
pub const MAXIMUM_ZSTD_RECOMPRESSION_PAGES_PER_SWEEP: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuestMemoryZstdRecompressionReport {
    pub pages_examined: usize,
    pub pages_recompressed: usize,
    pub bytes_reclaimed: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuestMemoryCompressionReport {
    pub pages_examined: usize,
    pub lz4_pages: usize,
    pub zstd_pages: usize,
    pub resident_bytes_released: u64,
    pub compressed_bytes_stored: u64,
}

fn push_lz4_length(output: &mut Vec<u8>, mut length: usize) {
    while length >= 255 {
        output.push(255);
        length -= 255;
    }
    output.push(length as u8);
}

fn lz4_compress_page(input: &[u8; PAGE_SIZE]) -> Result<Vec<u8>, MemoryError> {
    let mut output = Vec::new();
    output.try_reserve_exact(PAGE_SIZE)
        .map_err(|_| MemoryError::AllocationFailure)?;
    let mut table = Vec::<u16>::new();
    table.try_reserve_exact(PAGE_SIZE)
        .map_err(|_| MemoryError::AllocationFailure)?;
    table.resize(PAGE_SIZE, u16::MAX);

    let hash4 = |at: usize| -> usize {
        let word = u32::from_le_bytes([
            input[at], input[at + 1], input[at + 2], input[at + 3],
        ]);
        (word.wrapping_mul(2_654_435_761) >> 20) as usize
    };
    let mut anchor = 0usize;
    let mut cursor = 0usize;
    // LZ4's block format requires a final literal run and leaves five bytes
    // untouched at the end of a block.
    let match_limit = PAGE_SIZE.saturating_sub(5);
    let search_limit = PAGE_SIZE.saturating_sub(12);

    while cursor <= search_limit {
        let hash = hash4(cursor);
        let previous = table[hash];
        table[hash] = cursor as u16;
        let candidate = usize::from(previous);
        if previous == u16::MAX
            || candidate >= cursor
            || cursor - candidate > u16::MAX as usize
            || input[candidate..candidate + 4] != input[cursor..cursor + 4]
        {
            cursor += 1;
            continue;
        }

        let mut match_end = cursor + 4;
        let mut candidate_end = candidate + 4;
        while match_end < match_limit && input[match_end] == input[candidate_end] {
            match_end += 1;
            candidate_end += 1;
        }
        let literal_len = cursor - anchor;
        let match_len = match_end - cursor - 4;
        let token_index = output.len();
        output.push(0);
        let literal_nibble = literal_len.min(15);
        let match_nibble = match_len.min(15);
        output[token_index] = ((literal_nibble as u8) << 4) | match_nibble as u8;
        if literal_len >= 15 {
            push_lz4_length(&mut output, literal_len - 15);
        }
        output.extend_from_slice(&input[anchor..cursor]);
        let offset = (cursor - candidate) as u16;
        output.extend_from_slice(&offset.to_le_bytes());
        if match_len >= 15 {
            push_lz4_length(&mut output, match_len - 15);
        }

        cursor = match_end;
        anchor = cursor;
        // Refresh the small hash table around the match end so repetitive
        // data later in the block can reuse a recent candidate.
        if cursor >= 2 && cursor <= search_limit {
            let refresh = cursor - 2;
            if refresh + 4 <= PAGE_SIZE {
                let h = hash4(refresh);
                table[h] = refresh as u16;
            }
        }
    }

    let literal_len = PAGE_SIZE - anchor;
    output.push((literal_len.min(15) as u8) << 4);
    if literal_len >= 15 {
        push_lz4_length(&mut output, literal_len - 15);
    }
    output.extend_from_slice(&input[anchor..]);
    // The caller only publishes genuinely smaller blocks.
    Ok(output)
}

fn read_lz4_length(input: &[u8], cursor: &mut usize, initial: usize) -> Result<usize, MemoryError> {
    if initial != 15 {
        return Ok(initial);
    }
    let mut length = 15usize;
    loop {
        let value = *input.get(*cursor).ok_or(MemoryError::InvalidInput)? as usize;
        *cursor += 1;
        length = length.checked_add(value).ok_or(MemoryError::InvalidInput)?;
        if value != 255 {
            return Ok(length);
        }
    }
}

fn lz4_decompress_page(input: &[u8], output: &mut [u8; PAGE_SIZE]) -> Result<(), MemoryError> {
    let mut source = 0usize;
    let mut destination = 0usize;
    while source < input.len() {
        let token = input[source];
        source += 1;
        let literal_len = read_lz4_length(input, &mut source, usize::from(token >> 4))?;
        let literal_end = source.checked_add(literal_len).ok_or(MemoryError::InvalidInput)?;
        let output_end = destination.checked_add(literal_len).ok_or(MemoryError::InvalidInput)?;
        if literal_end > input.len() || output_end > PAGE_SIZE {
            return Err(MemoryError::InvalidInput);
        }
        output[destination..output_end].copy_from_slice(&input[source..literal_end]);
        source = literal_end;
        destination = output_end;
        if source == input.len() {
            break;
        }
        if source + 2 > input.len() {
            return Err(MemoryError::InvalidInput);
        }
        let offset = usize::from(u16::from_le_bytes([input[source], input[source + 1]]));
        source += 2;
        if offset == 0 || offset > destination {
            return Err(MemoryError::InvalidInput);
        }
        let encoded_match_len = read_lz4_length(input, &mut source, usize::from(token & 0x0F))?;
        let match_len = encoded_match_len.checked_add(4).ok_or(MemoryError::InvalidInput)?;
        let match_end = destination.checked_add(match_len).ok_or(MemoryError::InvalidInput)?;
        if match_end > PAGE_SIZE {
            return Err(MemoryError::InvalidInput);
        }
        for index in destination..match_end {
            output[index] = output[index - offset];
        }
        destination = match_end;
    }
    if destination != PAGE_SIZE {
        return Err(MemoryError::InvalidInput);
    }
    Ok(())
}

/// A standards-conformant Zstandard frame containing one RLE block. This
/// small encoder intentionally targets zero/repeated-byte guest pages; general
/// data uses LZ4 blocks instead. The decoder validates the complete frame and
/// expands only the single 4 KiB page size used by this backing store.
fn zstd_rle_compress_page(input: &[u8; PAGE_SIZE]) -> Option<Vec<u8>> {
    if input.iter().any(|byte| *byte != input[0]) {
        return None;
    }
    // Magic, single-segment frame descriptor with a two-byte content size
    // (the stored value is content_size - 256), then one final RLE block.
    let mut frame = Vec::with_capacity(11);
    frame.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD, 0x60]);
    frame.extend_from_slice(&((PAGE_SIZE - 256) as u16).to_le_bytes());
    let block_header = ((PAGE_SIZE as u32) << 3) | (1 << 1) | 1;
    frame.extend_from_slice(&block_header.to_le_bytes()[..3]);
    frame.push(input[0]);
    Some(frame)
}

fn zstd_rle_decompress_page(input: &[u8], output: &mut [u8; PAGE_SIZE]) -> Result<(), MemoryError> {
    if input.len() != 11
        || input[..5] != [0x28, 0xB5, 0x2F, 0xFD, 0x60]
        || u16::from_le_bytes([input[5], input[6]]) as usize != PAGE_SIZE - 256
        || input[7..10] != [0x03, 0x80, 0x00]
    {
        return Err(MemoryError::InvalidInput);
    }
    output.fill(input[10]);
    Ok(())
}

fn compress_guest_page(
    page: &[u8; PAGE_SIZE],
) -> Result<Option<CompressedGuestPage>, MemoryError> {
    // Tier 1 deliberately uses only the low-latency LZ4 block path. Zstandard
    // is reserved for a separate, bounded idle-page sweep.
    let bytes = lz4_compress_page(page)?;
    if bytes.len() < PAGE_SIZE {
        Ok(Some(CompressedGuestPage {
            codec: GuestPageCompressionCodec::Lz4Block,
            bytes,
        }))
    } else {
        Ok(None)
    }
}

fn decompress_guest_page(
    compressed: &CompressedGuestPage,
    output: &mut [u8; PAGE_SIZE],
) -> Result<(), MemoryError> {
    match compressed.codec {
        GuestPageCompressionCodec::Lz4Block => lz4_decompress_page(&compressed.bytes, output),
        GuestPageCompressionCodec::ZstdRleFrame => zstd_rle_decompress_page(&compressed.bytes, output),
        GuestPageCompressionCodec::ZstdFrame => {
            let decoded = rusty_zstd::decompress_with_limit(
                &compressed.bytes,
                rusty_zstd::DecompressOptions::default(),
                PAGE_SIZE,
            ).map_err(|_| MemoryError::InvalidInput)?;
            if decoded.len() != PAGE_SIZE {
                return Err(MemoryError::InvalidInput);
            }
            output.copy_from_slice(&decoded);
            Ok(())
        }
    }
}

/// Maximum number of empty 4 KiB pages retained for reuse (4 MiB).
/// The cache stays small relative to the title budget and is dropped on
/// Android memory-pressure notifications.
pub const MAX_CACHED_GUEST_BACKING_PAGES: usize = 1024;
pub const MEMORY_ATTRIBUTE_UNCACHED: u32 = 1 << 3;
pub const MEMORY_ATTRIBUTE_PERMISSION_LOCKED: u32 = 1 << 4;
const SUPPORTED_MEMORY_ATTRIBUTES: u32 =
    MEMORY_ATTRIBUTE_UNCACHED | MEMORY_ATTRIBUTE_PERMISSION_LOCKED;
pub const THREAD_LOCAL_REGION_SIZE: usize = 0x200;
/// Atmosphère ARM64 ThreadLocalRegion::thread_handle offset.
pub const THREAD_LOCAL_REGION_THREAD_HANDLE_OFFSET: usize = 0x110;
pub const THREAD_LOCAL_REGIONS_PER_PAGE: usize = PAGE_SIZE / THREAD_LOCAL_REGION_SIZE;
pub const THREAD_LOCAL_ARENA_TOP: u64 = 0x0000_007F_FF00_0000;
pub const THREAD_LOCAL_ARENA_FLOOR: u64 = 0x0000_0070_0000_0000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}
impl Permissions {
    pub const READ: Self = Self { read: true, write: false, execute: false };
    pub const READ_WRITE: Self = Self { read: true, write: true, execute: false };
    pub const READ_EXECUTE: Self = Self { read: true, write: false, execute: true };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryError {
    EmptyMapping,
    AddressOverflow,
    BudgetExceeded,
    BackingBudgetExceeded,
    OverlappingMapping,
    MissingMapping,
    PermissionDenied,
    InvalidInput,
    AllocationFailure,
    VersionExhausted,
    MappingGenerationExhausted,
    StaleMappingIdentity,
    UnalignedProtection,
    PermissionLocked,
    InvalidMemoryAttribute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PermissionRange {
    start: usize,
    end: usize,
    permissions: Permissions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LockedRange {
    start: usize,
    end: usize,
}

#[derive(Clone, Copy, Debug)]
struct ThreadLocalPage {
    base: u64,
    used: [bool; THREAD_LOCAL_REGIONS_PER_PAGE],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestMemoryRegionIdentity {
    pub base: u64,
    pub generation: u64,
}

/// SVC 0x06 QueryMemory result matching Atmosphère's lp64::MemoryInfo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuestMemoryInfo {
    pub base_address: u64,
    pub size: u64,
    pub state: u32,
    pub attribute: u32,
    pub permission: u32,
    pub ipc_count: u32,
    pub device_count: u32,
    pub padding: u32,
}

pub const MEMORY_STATE_FREE: u32 = 0x00;
pub const MEMORY_STATE_CODE: u32 = 0x03;
pub const MEMORY_STATE_CODE_DATA: u32 = 0x04;
pub const MEMORY_STATE_NORMAL: u32 = 0x05;
pub const MEMORY_STATE_STACK: u32 = 0x0B;
pub const MEMORY_STATE_THREAD_LOCAL: u32 = 0x0C;
pub const MEMORY_STATE_TRANSFERED: u32 = 0x0D;
pub const MEMORY_STATE_SHARED_TRANSFERED: u32 = 0x0E;
pub const MEMORY_STATE_INACCESSIBLE: u32 = 0x10;
pub const MEMORY_ATTRIBUTE_LOCKED: u32 = 1 << 0;

/// Current ARM64 user-address envelope used by the Rust guest address space.
/// The low 128 MiB null guard and 47-bit upper bound follow the project's
/// Switch ARM64 virtual-address profile.
pub const USER_ADDRESS_SPACE_START: u64 = 0x0800_0000;
pub const USER_ADDRESS_SPACE_END: u64 = 0x0000_8000_0000_0000;

#[derive(Debug)]
struct Region {
    end: u64,
    mapping_generation: u64,
    size: usize,
    permissions: Permissions,
    thread_local_page: bool,
    permission_overrides: Vec<PermissionRange>,
    permission_locks: Vec<LockedRange>,
    /// One byte per 4 KiB guest page models the SVC 0x03 Uncached flag.
    memory_attributes: Vec<u8>,
    /// Direct-indexed slots keep sparse backing metadata compact and cache-friendly.
    pages: Vec<Option<GuestBackingSlot>>,
    shared_alias: bool,
    /// 0 denotes a generic MapMemory stack alias; nonzero values are
    /// Horizon transfer-memory states (Transfered / SharedTransfered).
    shared_alias_state: u32,
    /// Set on a source region after another VMA aliases one of its pages.
    /// This lets writes update all shared region revisions without scanning
    /// page metadata for ordinary, unaliased regions.
    has_shared_page_aliases: bool,
    write_version: u64,
}

/// Stable ABI/layout guard for the native Switch thread-local-region allocator.
pub fn thread_local_abi_self_check() -> bool {
    PAGE_SIZE == 0x1000
        && THREAD_LOCAL_REGION_SIZE == 0x200
        && THREAD_LOCAL_REGION_THREAD_HANDLE_OFFSET == 0x110
        && THREAD_LOCAL_REGIONS_PER_PAGE == 8
        && THREAD_LOCAL_ARENA_TOP == 0x0000_007F_FF00_0000
        && THREAD_LOCAL_ARENA_FLOOR == 0x0000_0070_0000_0000
        && THREAD_LOCAL_ARENA_TOP.is_multiple_of(PAGE_SIZE as u64)
        && THREAD_LOCAL_ARENA_FLOOR.is_multiple_of(PAGE_SIZE as u64)
}

#[derive(Debug)]
pub struct GuestMemory {
    /// Maximum logical guest physical-memory mapping charged to the title's application pool.
    budget_bytes: u64,
    /// Current Android-approved resident host backing ceiling.
    backing_budget_bytes: u64,
    /// Absolute resident backing ceiling from the Switch application pool.
    backing_budget_limit_bytes: u64,
    mapped_bytes: u64,
    committed_bytes: u64,
    regions: BTreeMap<u64, Region>,
    next_mapping_generation: u64,
    thread_local_pages: Vec<ThreadLocalPage>,
    /// Recycled, zeroed 4 KiB pages. Bounded to 4 MiB to cap retained RSS.
    cached_backing_pages: Vec<GuestBackingPage>,
    /// Compressed pages keyed by the identity of their shared lazy backing slot.
    /// Aliased mappings therefore resolve one compressed copy of the same page.
    compressed_pages: HashMap<usize, CompressedGuestPage>,
    compressed_bytes: u64,
}


impl Clone for GuestMemory {
    /// Snapshot a GuestMemory without sharing backing with the source, while
    /// preserving shared-page relationships among its own transfer aliases.
    fn clone(&self) -> Self {
        let mut cloned_slots = HashMap::<usize, GuestBackingSlot>::new();
        let mut cloned_compressed_pages = HashMap::<usize, CompressedGuestPage>::new();
        let mut regions = BTreeMap::new();
        for (base, region) in &self.regions {
            let pages = region.pages.iter().map(|maybe_slot| {
                maybe_slot.as_ref().map(|slot| {
                    let identity = Arc::as_ptr(slot) as usize;
                    let cloned_slot = cloned_slots.entry(identity).or_insert_with(|| {
                        let contents = slot.read()
                            .unwrap_or_else(|error| error.into_inner()).clone();
                        Arc::new(RwLock::new(contents))
                    }).clone();
                    if let Some(compressed) = self.compressed_pages.get(&identity) {
                        cloned_compressed_pages
                            .entry(Arc::as_ptr(&cloned_slot) as usize)
                            .or_insert_with(|| compressed.clone());
                    }
                    cloned_slot
                })
            }).collect();
            regions.insert(*base, Region {
                end: region.end,
                mapping_generation: region.mapping_generation,
                size: region.size,
                permissions: region.permissions,
                thread_local_page: region.thread_local_page,
                permission_overrides: region.permission_overrides.clone(),
                permission_locks: region.permission_locks.clone(),
                memory_attributes: region.memory_attributes.clone(),
                pages,
                shared_alias: region.shared_alias,
                shared_alias_state: region.shared_alias_state,
                has_shared_page_aliases: region.has_shared_page_aliases,
                write_version: region.write_version,
            });
        }
        Self {
            budget_bytes: self.budget_bytes,
            backing_budget_bytes: self.backing_budget_bytes,
            backing_budget_limit_bytes: self.backing_budget_limit_bytes,
            mapped_bytes: self.mapped_bytes,
            committed_bytes: self.committed_bytes,
            regions,
            next_mapping_generation: self.next_mapping_generation,
            thread_local_pages: self.thread_local_pages.clone(),
            cached_backing_pages: self.cached_backing_pages.clone(),
            compressed_pages: cloned_compressed_pages,
            compressed_bytes: self.compressed_bytes,
        }
    }
}

impl GuestMemory {
    /// Create a guest address space with its logical budget equal to the
    /// supplied size. Initial host backing is bounded by the Switch application
    /// pool and remains sparse until guest pages are actually written.
    pub fn new(budget_bytes: u64) -> Result<Self, MemoryError> {
        let initial_backing = budget_bytes
            .min(DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES)
            .max(PAGE_SIZE as u64);
        Self::new_with_backing_budget(budget_bytes, initial_backing)
    }

    /// Create a guest address space with separate logical and resident budgets.
    /// The logical map can cover the Switch application pool while Android
    /// limits committed host pages to the current ActivityManager-derived sample.
    pub fn new_with_backing_budget(
        logical_budget_bytes: u64,
        initial_backing_budget_bytes: u64,
    ) -> Result<Self, MemoryError> {
        if logical_budget_bytes == 0 || initial_backing_budget_bytes == 0 {
            return Err(MemoryError::InvalidInput);
        }
        if logical_budget_bytes > MAXIMUM_GUEST_MEMORY_BUDGET_BYTES {
            return Err(MemoryError::BudgetExceeded);
        }
        let rounded_logical = logical_budget_bytes
            .checked_add(PAGE_SIZE as u64 - 1)
            .ok_or(MemoryError::BudgetExceeded)?
            & !(PAGE_SIZE as u64 - 1);
        let backing_budget_limit_bytes = rounded_logical
            .min(MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES)
            .max(PAGE_SIZE as u64);
        let aligned_initial = initial_backing_budget_bytes
            .min(backing_budget_limit_bytes)
            & !(PAGE_SIZE as u64 - 1);
        // Even a sub-page logical test mapping needs one physical page to model
        // the kernel's page-granular commitment semantics.
        let backing_budget_bytes = aligned_initial.max(PAGE_SIZE as u64);
        Ok(Self {
            budget_bytes: logical_budget_bytes,
            backing_budget_bytes,
            backing_budget_limit_bytes,
            mapped_bytes: 0,
            committed_bytes: 0,
            regions: BTreeMap::new(),
            next_mapping_generation: 1,
            thread_local_pages: Vec::new(),
            cached_backing_pages: Vec::new(),
            compressed_pages: HashMap::new(),
            compressed_bytes: 0,
        })
    }

    pub fn budget_bytes(&self) -> u64 { self.budget_bytes }
    pub fn backing_budget_bytes(&self) -> u64 { self.backing_budget_bytes }
    pub fn backing_budget_limit_bytes(&self) -> u64 { self.backing_budget_limit_bytes }

    /// Recompute the maximum additional guest backing allowed by the latest
    /// Android memory sample. Never set the ceiling below pages already in use;
    /// a low-memory event therefore stops further commitment without evicting
    /// any page that a live guest thread or GPU upload may still reference.
    /// The ceiling can recover later, but never exceeds the title's launch cap.
    pub fn set_backing_budget_limit(
        &mut self,
        requested_bytes: u64,
    ) -> (u64, u64, u64) {
        let previous = self.backing_budget_bytes;
        let maximum = self.backing_budget_limit_bytes.max(PAGE_SIZE as u64);
        let aligned = requested_bytes.min(maximum);
        let aligned = aligned - (aligned % PAGE_SIZE as u64);
        // Recycled pages still occupy host RAM and may be reused without a new
        // allocation. Do not shrink the page budget below committed + cached.
        let committed_and_cached = self.committed_bytes
            .saturating_add(self.cached_backing_bytes());
        let applied = aligned.max(committed_and_cached);
        self.backing_budget_bytes = applied;
        (previous, applied, self.committed_bytes)
    }

    fn effective_permissions(region: &Region, offset: usize) -> Permissions {
        region.permission_overrides.iter()
            .find(|range| range.start <= offset && offset < range.end)
            .map_or(region.permissions, |range| range.permissions)
    }

    fn query_page_attribute(region: &Region, page_index: usize) -> u32 {
        let mut attribute = u32::from(
            region.memory_attributes.get(page_index).copied().unwrap_or(0),
        );
        let page_start = page_index.saturating_mul(PAGE_SIZE);
        let page_end = page_start.saturating_add(PAGE_SIZE);
        let locked = region.permission_locks.iter().any(|range| {
            range.start < page_end && page_start < range.end
        });
        if locked && attribute & MEMORY_ATTRIBUTE_PERMISSION_LOCKED == 0 {
            attribute |= MEMORY_ATTRIBUTE_LOCKED;
        }
        attribute
    }

    fn permission_bits(permissions: Permissions) -> u32 {
        u32::from(permissions.read)
            | (u32::from(permissions.write) << 1)
            | (u32::from(permissions.execute) << 2)
    }

    fn state_for_region(region: &Region, permissions: Permissions) -> u32 {
        if region.thread_local_page {
            MEMORY_STATE_THREAD_LOCAL
        } else if region.shared_alias {
            if region.shared_alias_state == 0 {
                MEMORY_STATE_STACK
            } else {
                region.shared_alias_state
            }
        } else if permissions.execute {
            MEMORY_STATE_CODE
        } else if permissions.read && !permissions.write {
            MEMORY_STATE_CODE_DATA
        } else if permissions.read || permissions.write {
            MEMORY_STATE_NORMAL
        } else {
            MEMORY_STATE_INACCESSIBLE
        }
    }

    /// Return the memory block containing the queried address, or its enclosing
    /// free block when the address lies in a user-space gap. Adjacent pages with
    /// different permission/attribute metadata are reported as separate blocks.
    /// PageInfo flags are zero on Atmosphère's current QueryInfoImpl path.
    pub fn query_info(&self, address: u64) -> GuestMemoryInfo {
        if address < USER_ADDRESS_SPACE_START || address >= USER_ADDRESS_SPACE_END {
            return GuestMemoryInfo {
                base_address: USER_ADDRESS_SPACE_END,
                size: USER_ADDRESS_SPACE_END.wrapping_neg(),
                state: MEMORY_STATE_INACCESSIBLE,
                ..GuestMemoryInfo::default()
            };
        }

        if let Some((&base, region)) = self.regions.range(..=address).next_back() {
            if address < region.end {
                let offset = usize::try_from(address - base).unwrap_or(0);
                let permissions = Self::effective_permissions(region, offset);
                let page_index = offset / PAGE_SIZE;
                let attribute = Self::query_page_attribute(region, page_index);

                let mut block_start = page_index.saturating_mul(PAGE_SIZE);
                let mut block_end = block_start.saturating_add(PAGE_SIZE).min(region.size);
                while block_start >= PAGE_SIZE {
                    let previous_page = block_start / PAGE_SIZE - 1;
                    if Self::query_page_attribute(region, previous_page) != attribute {
                        break;
                    }
                    block_start -= PAGE_SIZE;
                }
                while block_end < region.size {
                    let next_page = block_end / PAGE_SIZE;
                    if Self::query_page_attribute(region, next_page) != attribute {
                        break;
                    }
                    block_end = block_end.saturating_add(PAGE_SIZE).min(region.size);
                }

                let mut permission_start = 0usize;
                let mut permission_end = region.size;
                for override_range in &region.permission_overrides {
                    if override_range.start <= offset && offset < override_range.end {
                        permission_start = override_range.start;
                        permission_end = override_range.end;
                        break;
                    }
                    if override_range.end <= offset {
                        permission_start = permission_start.max(override_range.end);
                    } else if override_range.start > offset {
                        permission_end = permission_end.min(override_range.start);
                        break;
                    }
                }
                block_start = block_start.max(permission_start);
                block_end = block_end.min(permission_end);

                let info_base = base.saturating_add(block_start as u64);
                return GuestMemoryInfo {
                    base_address: info_base,
                    size: (block_end.saturating_sub(block_start)) as u64,
                    state: Self::state_for_region(region, permissions),
                    attribute,
                    permission: Self::permission_bits(permissions),
                    ipc_count: 0,
                    device_count: 0,
                    padding: 0,
                };
            }
        }

        let previous_end = self.regions.range(..=address).next_back()
            .map(|(_, region)| region.end)
            .unwrap_or(USER_ADDRESS_SPACE_START)
            .max(USER_ADDRESS_SPACE_START);
        let next_start = self.regions.range(address..).next()
            .map(|(&base, _)| base)
            .unwrap_or(USER_ADDRESS_SPACE_END)
            .min(USER_ADDRESS_SPACE_END);
        let base = previous_end.min(next_start);
        GuestMemoryInfo {
            base_address: base,
            size: next_start.saturating_sub(base),
            state: MEMORY_STATE_FREE,
            ..GuestMemoryInfo::default()
        }
    }

    pub fn mapped_bytes(&self) -> u64 { self.mapped_bytes }
    pub fn committed_bytes(&self) -> u64 { self.committed_bytes }
    pub fn region_count(&self) -> usize { self.regions.len() }
    pub fn is_empty(&self) -> bool { self.regions.is_empty() }
    pub fn cached_backing_bytes(&self) -> u64 {
        (self.cached_backing_pages.len() as u64).saturating_mul(PAGE_SIZE as u64)
    }
    pub fn compressed_backing_bytes(&self) -> u64 { self.compressed_bytes }
    pub fn compressed_backing_page_count(&self) -> usize { self.compressed_pages.len() }

    /// Host bytes still resident in the guest backing cache and compressed-page
    /// store. These allocations survive after a guest page leaves committed RAM.
    pub fn pool_auxiliary_backing_bytes(&self) -> u64 {
        self.cached_backing_bytes().saturating_add(self.compressed_backing_bytes())
    }

    /// Tier 1: compress resident guest pages with LZ4 only. Zstandard is not
    /// run on this pressure-sensitive path; long-idle LZ4 pages are handled by
    /// the separate bounded recompression sweep below. Only pages that become
    /// smaller are evicted from resident backing. Shared aliases are deduplicated
    /// by their common page-slot identity.
    pub fn compress_backing_pages(&mut self) -> Result<GuestMemoryCompressionReport, MemoryError> {
        let maximum_slots = self.regions.values()
            .map(|region| region.pages.len())
            .sum::<usize>();
        let mut seen = HashSet::<usize>::new();
        seen.try_reserve(maximum_slots).map_err(|_| MemoryError::AllocationFailure)?;
        let mut staged = Vec::<(usize, GuestBackingSlot, CompressedGuestPage)>::new();
        staged.try_reserve(maximum_slots).map_err(|_| MemoryError::AllocationFailure)?;

        for region in self.regions.values() {
            // TLRs are tiny, latency-sensitive kernel structures; do not page
            // them out while the scheduler may use them.
            if region.thread_local_page { continue; }
            for slot in region.pages.iter().flatten() {
                let identity = Arc::as_ptr(slot) as usize;
                if !seen.insert(identity) || self.compressed_pages.contains_key(&identity) {
                    continue;
                }
                let compressed = {
                    let guard = slot.read().unwrap_or_else(|error| error.into_inner());
                    let Some(page) = guard.as_ref() else { continue; };
                    compress_guest_page(page)?
                };
                if let Some(compressed) = compressed {
                    staged.push((identity, Arc::clone(slot), compressed));
                }
            }
        }
        self.compressed_pages.try_reserve(staged.len())
            .map_err(|_| MemoryError::AllocationFailure)?;

        let mut report = GuestMemoryCompressionReport {
            pages_examined: seen.len(),
            ..GuestMemoryCompressionReport::default()
        };
        for (identity, slot, compressed) in staged {
            let mut guard = slot.write().unwrap_or_else(|error| error.into_inner());
            let Some(_resident_page) = guard.take() else { continue; };
            let stored = compressed.bytes.len() as u64;
            report.lz4_pages += 1;
            report.resident_bytes_released = report.resident_bytes_released
                .saturating_add(PAGE_SIZE as u64);
            report.compressed_bytes_stored = report.compressed_bytes_stored.saturating_add(stored);
            self.compressed_bytes = self.compressed_bytes.saturating_add(stored);
            self.compressed_pages.insert(identity, compressed);
        }
        self.committed_bytes = self.committed_bytes.saturating_sub(report.resident_bytes_released);
        Ok(report)
    }

    /// Tier 2: recompress a bounded number of already-evicted LZ4 pages with
    /// Zstandard. Intended for a low-priority delayed worker, never the
    /// immediate Android memory-pressure callback. Replacements are staged
    /// before publication and retained only when Zstandard is strictly smaller.
    pub fn recompress_idle_backing_pages_zstd(
        &mut self,
        maximum_pages: usize,
    ) -> Result<GuestMemoryZstdRecompressionReport, MemoryError> {
        let limit = maximum_pages.min(MAXIMUM_ZSTD_RECOMPRESSION_PAGES_PER_SWEEP);
        let mut staged = Vec::<(usize, GuestPageCompressionCodec, Vec<u8>, usize)>::new();
        staged.try_reserve(limit).map_err(|_| MemoryError::AllocationFailure)?;

        let mut pages_examined = 0usize;
        for (&identity, current) in &self.compressed_pages {
            if pages_examined >= limit {
                break;
            }
            if current.codec != GuestPageCompressionCodec::Lz4Block {
                continue;
            }
            pages_examined += 1;

            let mut page = [0u8; PAGE_SIZE];
            decompress_guest_page(current, &mut page)?;
            let (codec, bytes) = if let Some(rle) = zstd_rle_compress_page(&page) {
                (GuestPageCompressionCodec::ZstdRleFrame, rle)
            } else {
                (
                    GuestPageCompressionCodec::ZstdFrame,
                    rusty_zstd::compress(&page, 1)
                        .map_err(|_| MemoryError::InvalidInput)?,
                )
            };
            if bytes.len() < current.bytes.len() {
                staged.push((identity, codec, bytes, current.bytes.len()));
            }
        }

        let mut report = GuestMemoryZstdRecompressionReport {
            pages_examined,
            ..GuestMemoryZstdRecompressionReport::default()
        };
        for (identity, codec, bytes, previous_len) in staged {
            let Some(current) = self.compressed_pages.get_mut(&identity) else {
                continue;
            };
            if current.codec != GuestPageCompressionCodec::Lz4Block
                || current.bytes.len() != previous_len
                || bytes.len() >= previous_len
            {
                continue;
            }
            report.bytes_reclaimed = report.bytes_reclaimed
                .saturating_add((previous_len - bytes.len()) as u64);
            report.pages_recompressed += 1;
            self.compressed_bytes = self.compressed_bytes
                .saturating_sub(previous_len as u64)
                .saturating_add(bytes.len() as u64);
            *current = CompressedGuestPage { codec, bytes };
        }
        Ok(report)
    }

    /// Drop recycled pages promptly when Android reports memory pressure.
    /// Returns the number of bytes released to the host allocator.
    pub fn trim_cached_backing_pages(&mut self) -> u64 {
        let released = self.cached_backing_bytes();
        self.cached_backing_pages.clear();
        self.cached_backing_pages.shrink_to_fit();
        released
    }

    fn allocate_backing_page(&mut self) -> Result<GuestBackingPage, MemoryError> {
        if let Some(mut page) = self.cached_backing_pages.pop() {
            page.fill(0);
            return Ok(page);
        }
        Self::zero_page()
    }

    fn release_backing_page(&mut self, mut page: GuestBackingPage) {
        if self.cached_backing_pages.len() >= MAX_CACHED_GUEST_BACKING_PAGES {
            return;
        }
        page.fill(0);
        if self.cached_backing_pages.try_reserve(1).is_ok() {
            self.cached_backing_pages.push(page);
        }
    }

    fn copy_backing_slot_chunk(
        &self,
        slot: &GuestBackingSlot,
        page_offset: usize,
        output: &mut [u8],
    ) -> Result<(), MemoryError> {
        let identity = Arc::as_ptr(slot) as usize;
        {
            let guard = slot.read().unwrap_or_else(|error| error.into_inner());
            if let Some(page) = guard.as_ref() {
                output.copy_from_slice(&page[page_offset..page_offset + output.len()]);
                return Ok(());
            }
        }
        if let Some(compressed) = self.compressed_pages.get(&identity) {
            let mut page = [0u8; PAGE_SIZE];
            decompress_guest_page(compressed, &mut page)?;
            output.copy_from_slice(&page[page_offset..page_offset + output.len()]);
        } else {
            output.fill(0);
        }
        Ok(())
    }

    fn zero_page() -> Result<GuestBackingPage, MemoryError> {
        let mut page = Vec::new();
        page.try_reserve_exact(PAGE_SIZE).map_err(|_| MemoryError::AllocationFailure)?;
        page.resize(PAGE_SIZE, 0);
        page.into_boxed_slice().try_into().map_err(|_| MemoryError::AllocationFailure)
    }

    pub fn map(
        &mut self,
        base: u64,
        size: usize,
        permissions: Permissions,
        initial: Option<&[u8]>,
    ) -> Result<(), MemoryError> {
        self.map_with_data(base, size, permissions, 0, initial)
    }

    /// Find a page-aligned free range in a caller-selected virtual-address
    /// window. This is used by kernel SVC emulation for process-owned regions;
    /// it does not reserve memory, so callers must map the returned range while
    /// holding exclusive access to this GuestMemory.
    pub fn find_free_range(
        &self,
        search_start: u64,
        search_end: u64,
        size: u64,
        alignment: u64,
    ) -> Result<u64, MemoryError> {
        if search_start >= search_end || size == 0 || alignment == 0 {
            return Err(MemoryError::InvalidInput);
        }
        let align = |value: u64| -> Result<u64, MemoryError> {
            let remainder = value % alignment;
            if remainder == 0 {
                Ok(value)
            } else {
                value.checked_add(alignment - remainder)
                    .ok_or(MemoryError::AddressOverflow)
            }
        };
        let mut candidate = align(search_start)?;
        loop {
            let end = candidate.checked_add(size).ok_or(MemoryError::AddressOverflow)?;
            if end > search_end {
                return Err(MemoryError::BudgetExceeded);
            }
            if let Some((_, previous)) = self.regions.range(..=candidate).next_back() {
                if previous.end > candidate {
                    candidate = align(previous.end)?;
                    continue;
                }
            }
            if let Some((&next_base, next)) = self.regions.range(candidate..).next() {
                if end > next_base {
                    candidate = align(next.end)?;
                    continue;
                }
            }
            return Ok(candidate);
        }
    }

    /// Resize an existing private mapping without replacing its resident pages.
    /// New pages remain sparse; shrinking drops only the removed tail pages.
    /// Shared-alias and TLS mappings are deliberately excluded.
    pub fn resize_region(&mut self, base: u64, new_size: usize) -> Result<(), MemoryError> {
        if new_size == 0 || !new_size.is_multiple_of(PAGE_SIZE) {
            return Err(MemoryError::InvalidInput);
        }
        let new_size_u64 = u64::try_from(new_size).map_err(|_| MemoryError::AddressOverflow)?;
        let new_end = base.checked_add(new_size_u64).ok_or(MemoryError::AddressOverflow)?;
        let (old_size, old_end, old_permissions, old_write_version, old_page_count) = {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            if region.thread_local_page || region.shared_alias || region.has_shared_page_aliases {
                return Err(MemoryError::PermissionLocked);
            }
            (
                region.size,
                region.end,
                region.permissions,
                region.write_version,
                region.pages.len(),
            )
        };
        if old_size == new_size {
            return Ok(());
        }
        if old_write_version == u64::MAX {
            return Err(MemoryError::VersionExhausted);
        }
        if new_size > old_size {
            if let Some((&next_base, _)) = self.regions.range((base + 1)..).next() {
                if next_base < new_end {
                    return Err(MemoryError::OverlappingMapping);
                }
            }
            let new_total = self.mapped_bytes.checked_add(new_size_u64 - old_size as u64)
                .ok_or(MemoryError::BudgetExceeded)?;
            if new_total > self.budget_bytes {
                return Err(MemoryError::BudgetExceeded);
            }
            let new_page_count = new_size / PAGE_SIZE;
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            region.pages.try_reserve_exact(new_page_count.saturating_sub(old_page_count))
                .map_err(|_| MemoryError::AllocationFailure)?;
            region.memory_attributes.try_reserve_exact(new_page_count.saturating_sub(region.memory_attributes.len()))
                .map_err(|_| MemoryError::AllocationFailure)?;
            region.pages.resize_with(new_page_count, || None);
            region.memory_attributes.resize(new_page_count, 0);
            region.size = new_size;
            region.end = new_end;
            region.write_version += 1;
            self.mapped_bytes = new_total;
            return Ok(());
        }

        let new_page_count = new_size / PAGE_SIZE;
        let mut removed_slots = Vec::new();
        removed_slots.try_reserve_exact(old_page_count.saturating_sub(new_page_count))
            .map_err(|_| MemoryError::AllocationFailure)?;
        {
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            removed_slots.extend(region.pages.drain(new_page_count..).flatten());
            region.memory_attributes.truncate(new_page_count);
            region.size = new_size;
            region.end = new_end;
            region.write_version += 1;
        }
        let mut released_resident_pages = 0u64;
        for slot in removed_slots {
            if Arc::strong_count(&slot) != 1 {
                return Err(MemoryError::PermissionLocked);
            }
            let identity = Arc::as_ptr(&slot) as usize;
            if let Some(compressed) = self.compressed_pages.remove(&identity) {
                self.compressed_bytes = self.compressed_bytes
                    .saturating_sub(compressed.bytes.len() as u64);
            }
            if let Some(page) = slot.write().unwrap_or_else(|error| error.into_inner()).take() {
                released_resident_pages = released_resident_pages.saturating_add(1);
                self.release_backing_page(page);
            }
        }
        self.committed_bytes = self.committed_bytes.saturating_sub(
            released_resident_pages.saturating_mul(PAGE_SIZE as u64),
        );
        self.mapped_bytes = self.mapped_bytes.saturating_sub((old_size - new_size) as u64);
        let _ = old_end;
        let _ = old_permissions;
        Ok(())
    }

    /// Map a region and initialize a bounded byte range at an offset within it.
    /// Uninitialized pages stay uncommitted and read as zeros.
    pub fn map_with_data(
        &mut self,
        base: u64,
        size: usize,
        permissions: Permissions,
        initial_offset: usize,
        initial: Option<&[u8]>,
    ) -> Result<(), MemoryError> {
        if size == 0 { return Err(MemoryError::EmptyMapping); }
        if self.next_mapping_generation == 0 {
            return Err(MemoryError::MappingGenerationExhausted);
        }
        if !permissions.read && !permissions.write && !permissions.execute {
            return Err(MemoryError::InvalidInput);
        }
        let initial_bytes = initial.unwrap_or(&[]);
        let initial_end = initial_offset.checked_add(initial_bytes.len())
            .ok_or(MemoryError::InvalidInput)?;
        if initial_end > size { return Err(MemoryError::InvalidInput); }

        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = base.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        let new_total = self.mapped_bytes.checked_add(size64).ok_or(MemoryError::BudgetExceeded)?;
        if new_total > self.budget_bytes { return Err(MemoryError::BudgetExceeded); }

        if let Some((&prior_base, prior)) = self.regions.range(..=base).next_back() {
            if prior.end > base || prior_base == base {
                return Err(MemoryError::OverlappingMapping);
            }
        }
        if let Some((&next_base, _)) = self.regions.range(base..).next() {
            if next_base < end { return Err(MemoryError::OverlappingMapping); }
        }

        let first_page = if initial_bytes.is_empty() { 0 } else { initial_offset / PAGE_SIZE };
        let last_page = if initial_bytes.is_empty() { 0 } else { (initial_end - 1) / PAGE_SIZE };
        let initial_page_count = if initial_bytes.is_empty() { 0 } else { last_page - first_page + 1 };
        let additional_backing = (initial_page_count as u64)
            .checked_mul(PAGE_SIZE as u64)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        let new_committed = self.committed_bytes
            .checked_add(additional_backing)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        if new_committed > self.backing_budget_bytes {
            return Err(MemoryError::BackingBudgetExceeded);
        }

        let mapping_generation = self.next_mapping_generation;
        let attribute_page_count = size.checked_add(PAGE_SIZE - 1)
            .ok_or(MemoryError::AddressOverflow)? / PAGE_SIZE;
        let mut memory_attributes = Vec::new();
        memory_attributes.try_reserve_exact(attribute_page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        memory_attributes.resize(attribute_page_count, 0);

        let mut pages: Vec<Option<GuestBackingSlot>> = Vec::new();
        pages.try_reserve_exact(attribute_page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;
        pages.resize_with(attribute_page_count, || None);
        if !initial_bytes.is_empty() {
            for page_index in first_page..=last_page {
                let page_start = page_index * PAGE_SIZE;
                let page_end = page_start + PAGE_SIZE;
                let copy_start = initial_offset.max(page_start);
                let copy_end = initial_end.min(page_end);
                let source_start = copy_start - initial_offset;
                let source_end = copy_end - initial_offset;
                let mut page = match self.allocate_backing_page() {
                    Ok(page) => page,
                    Err(error) => {
                        for slot in pages.into_iter().flatten() {
                            if Arc::strong_count(&slot) == 1 {
                                if let Some(staged_page) = slot.write()
                                    .unwrap_or_else(|error| error.into_inner()).take()
                                {
                                    self.release_backing_page(staged_page);
                                }
                            }
                        }
                        return Err(error);
                    }
                };
                page[copy_start - page_start..copy_end - page_start]
                    .copy_from_slice(&initial_bytes[source_start..source_end]);
                pages[page_index] = Some(Arc::new(RwLock::new(Some(page))));
            }
        }
        self.regions.insert(base, Region {
            end, mapping_generation, size, permissions, thread_local_page: false,
            permission_overrides: Vec::new(),
            permission_locks: Vec::new(), memory_attributes, pages,
            shared_alias: false, shared_alias_state: 0,
            has_shared_page_aliases: false, write_version: 1,
        });
        self.next_mapping_generation = mapping_generation.checked_add(1).unwrap_or(0);
        self.mapped_bytes = new_total;
        self.committed_bytes = new_committed;
        Ok(())
    }

    /// Lock a user RW source range for a Horizon transfer-memory object.
    /// The source permissions are changed to the requested owner permission and
    /// restored only when the final transfer-memory handle is closed unmapped.
    pub fn lock_transfer_memory_range(
        &mut self,
        address: u64,
        size: usize,
        owner_permissions: Permissions,
    ) -> Result<(GuestMemoryRegionIdentity, Permissions), MemoryError> {
        if size == 0
            || !address.is_multiple_of(PAGE_SIZE as u64)
            || !size.is_multiple_of(PAGE_SIZE)
            || !(owner_permissions == Permissions::default()
                || owner_permissions == Permissions::READ
                || owner_permissions == Permissions::READ_WRITE)
        {
            return Err(MemoryError::InvalidInput);
        }
        let identity = self.mapped_region_identity(address, size)?;
        let end = address.checked_add(size as u64).ok_or(MemoryError::AddressOverflow)?;
        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let start_offset = usize::try_from(address - base).map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size).ok_or(MemoryError::AddressOverflow)?;
        if address < base || end > region.end || end_offset > region.size
            || region.thread_local_page || region.shared_alias || region.has_shared_page_aliases
            || region.permissions != Permissions::READ_WRITE
            || !region.permission_overrides.is_empty()
            || !region.permission_locks.is_empty()
        {
            return Err(MemoryError::PermissionDenied);
        }
        let first_page = start_offset / PAGE_SIZE;
        let page_count = size / PAGE_SIZE;
        if region.memory_attributes.get(first_page..first_page + page_count)
            .ok_or(MemoryError::InvalidMemoryAttribute)?
            .iter().any(|attribute| *attribute != 0)
        {
            return Err(MemoryError::PermissionDenied);
        }
        let original = region.permissions;
        self.protect_and_lock(address, size, owner_permissions)?;
        Ok((identity, original))
    }

    /// Restore the source permissions captured by LockForTransferMemory. The
    /// exact generation and lock extent are required, so a stale handle cannot
    /// unlock a replacement mapping.
    pub fn unlock_transfer_memory_range(
        &mut self,
        address: u64,
        size: usize,
        expected_region: GuestMemoryRegionIdentity,
        owner_permissions: Permissions,
        original_permissions: Permissions,
    ) -> Result<(), MemoryError> {
        if size == 0 || !address.is_multiple_of(PAGE_SIZE as u64)
            || !size.is_multiple_of(PAGE_SIZE)
        {
            return Err(MemoryError::InvalidInput);
        }
        if self.mapped_region_identity(address, size)? != expected_region {
            return Err(MemoryError::StaleMappingIdentity);
        }
        let end = address.checked_add(size as u64).ok_or(MemoryError::AddressOverflow)?;
        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let start_offset = usize::try_from(address - base).map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size).ok_or(MemoryError::AddressOverflow)?;
        if address < base || end > region.end || end_offset > region.size
            || region.permission_locks.len() != 1
            || region.permission_locks[0] != (LockedRange {
                start: start_offset,
                end: end_offset,
            })
            || region.write_version == u64::MAX
        {
            return Err(MemoryError::PermissionLocked);
        }
        let active_permissions = Self::effective_permissions(region, start_offset);
        if active_permissions != owner_permissions
            || original_permissions != region.permissions
            || original_permissions != Permissions::READ_WRITE
        {
            return Err(MemoryError::PermissionDenied);
        }
        // Source regions eligible for transfer memory were required to have
        // no permission overrides or locks before creation; the original base
        // permission therefore becomes effective again when the range unlocks.
        let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
        region.permission_overrides.clear();
        region.permission_locks.clear();
        region.write_version += 1;
        Ok(())
    }

    /// Map a generation-checked transfer-memory view. The new virtual region
    /// shares the source's lazy page slots, including uncommitted slots, so a
    /// first write through either alias commits once and becomes visible to both.
    /// The logical address-space budget is charged; physical backing is not
    /// double-counted.
    pub fn map_transfer_memory_alias(
        &mut self,
        destination: u64,
        source: u64,
        size: usize,
        permissions: Permissions,
        expected_source: GuestMemoryRegionIdentity,
    ) -> Result<GuestMemoryRegionIdentity, MemoryError> {
        if size == 0 || destination == 0
            || !destination.is_multiple_of(PAGE_SIZE as u64)
            || !source.is_multiple_of(PAGE_SIZE as u64)
            || !size.is_multiple_of(PAGE_SIZE)
        {
            return Err(MemoryError::InvalidInput);
        }
        if self.mapped_region_identity(source, size)? != expected_source {
            return Err(MemoryError::StaleMappingIdentity);
        }
        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = destination.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        let new_total = self.mapped_bytes.checked_add(size64)
            .ok_or(MemoryError::BudgetExceeded)?;
        if new_total > self.budget_bytes {
            return Err(MemoryError::BudgetExceeded);
        }
        if let Some((_, prior)) = self.regions.range(..=destination).next_back() {
            if prior.end > destination {
                return Err(MemoryError::OverlappingMapping);
            }
        }
        if let Some((&next_base, _)) = self.regions.range(destination..).next() {
            if next_base < end {
                return Err(MemoryError::OverlappingMapping);
            }
        }

        let (&source_base, source_region) = self.regions.range(..=source).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let source_offset = usize::try_from(source - source_base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let source_end = source_offset.checked_add(size).ok_or(MemoryError::AddressOverflow)?;
        if source < source_base || source_end > source_region.size
            || source_region.thread_local_page || !source_offset.is_multiple_of(PAGE_SIZE)
        {
            return Err(MemoryError::InvalidInput);
        }
        let owner_permissions = Self::effective_permissions(source_region, source_offset);
        let alias_state = if owner_permissions == Permissions::default() {
            MEMORY_STATE_TRANSFERED
        } else {
            MEMORY_STATE_SHARED_TRANSFERED
        };
        let first_page = source_offset / PAGE_SIZE;
        let page_count = size / PAGE_SIZE;
        let last_page = first_page.checked_add(page_count)
            .ok_or(MemoryError::AddressOverflow)?;

        // Complete every fallible validation and vector allocation before
        // changing source page slots or setting its shared-alias marker.
        let (memory_attributes, initial_revision) = {
            let source_region = self.regions.get(&source_base)
                .ok_or(MemoryError::MissingMapping)?;
            source_region.pages.get(first_page..last_page)
                .ok_or(MemoryError::MissingMapping)?;
            let attributes = source_region.memory_attributes.get(first_page..last_page)
                .ok_or(MemoryError::InvalidInput)?;
            let mut copied_attributes = Vec::new();
            copied_attributes.try_reserve_exact(attributes.len())
                .map_err(|_| MemoryError::AllocationFailure)?;
            copied_attributes.extend_from_slice(attributes);
            (copied_attributes, source_region.write_version)
        };

        let mapping_generation = self.next_mapping_generation;
        if mapping_generation == 0 {
            return Err(MemoryError::MappingGenerationExhausted);
        }
        let mut pages: Vec<Option<GuestBackingSlot>> = Vec::new();
        pages.try_reserve_exact(page_count)
            .map_err(|_| MemoryError::AllocationFailure)?;

        // Materialize shared slot wrappers only for pages participating in a
        // transfer-memory alias. Ordinary sparse mappings keep unallocated
        // slots until their first write. All fallible work is now complete.
        {
            let source_region = self.regions.get_mut(&source_base)
                .ok_or(MemoryError::MissingMapping)?;
            let source_pages = source_region.pages.get_mut(first_page..last_page)
                .ok_or(MemoryError::MissingMapping)?;
            for source_slot in source_pages {
                let slot = source_slot.get_or_insert_with(|| Arc::new(RwLock::new(None)));
                pages.push(Some(Arc::clone(slot)));
            }
            source_region.has_shared_page_aliases = true;
        }

        self.regions.insert(destination, Region {
            end,
            mapping_generation,
            size,
            permissions,
            thread_local_page: false,
            permission_overrides: Vec::new(),
            permission_locks: Vec::new(),
            memory_attributes,
            pages,
            shared_alias: true,
            shared_alias_state: alias_state,
            has_shared_page_aliases: false,
            write_version: initial_revision.max(1),
        });
        self.next_mapping_generation = mapping_generation.checked_add(1).unwrap_or(0);
        self.mapped_bytes = new_total;
        Ok(GuestMemoryRegionIdentity { base: destination, generation: mapping_generation })
    }
    /// Implement Horizon SVC 0x04 MapMemory for an already-mapped, user
    /// read/write source. The destination shares the exact sparse backing pages;
    /// the source becomes inaccessible and permission-locked until the matching
    /// UnmapMemory call restores it.
    pub fn map_memory_alias(
        &mut self,
        destination: u64,
        source: u64,
        size: usize,
    ) -> Result<(GuestMemoryRegionIdentity, GuestMemoryRegionIdentity), MemoryError> {
        if size == 0
            || !destination.is_multiple_of(PAGE_SIZE as u64)
            || !source.is_multiple_of(PAGE_SIZE as u64)
            || !size.is_multiple_of(PAGE_SIZE)
        {
            return Err(MemoryError::InvalidInput);
        }
        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        source.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        destination.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;

        let source_identity = self.mapped_region_identity(source, size)?;
        let (&source_base, source_region) = self.regions.range(..=source).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let source_offset = usize::try_from(source - source_base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let source_end = source_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        if source < source_base || source_end > source_region.size
            || source_region.thread_local_page
            || source_region.shared_alias
            || source_region.has_shared_page_aliases
            || source_region.permissions != Permissions::READ_WRITE
            || !source_region.permission_overrides.is_empty()
            || !source_region.permission_locks.is_empty()
        {
            return Err(MemoryError::PermissionDenied);
        }
        let first_page = source_offset / PAGE_SIZE;
        let last_page = first_page.checked_add(size / PAGE_SIZE)
            .ok_or(MemoryError::AddressOverflow)?;
        if source_region.memory_attributes.get(first_page..last_page)
            .ok_or(MemoryError::InvalidMemoryAttribute)?
            .iter().any(|attribute| *attribute != 0)
        {
            return Err(MemoryError::PermissionDenied);
        }

        let destination_identity = self.map_transfer_memory_alias(
            destination,
            source,
            size,
            Permissions::READ_WRITE,
            source_identity,
        )?;
        // SVC 0x04 uses Stack state, not transfer-memory states.
        if let Some(destination_region) = self.regions.get_mut(&destination) {
            destination_region.shared_alias_state = 0;
        }
        if let Err(error) = self.protect_and_lock(source, size, Permissions::default()) {
            // The source permission transition is still all-or-nothing. If its
            // metadata allocation failed, remove the just-published alias.
            let _ = self.unmap_transfer_memory_alias(destination, size);
            return Err(error);
        }
        Ok((source_identity, destination_identity))
    }

    /// Apply Horizon SVC 0x03 memory-attribute changes to page-aligned
    /// guest ranges. Only Uncached and PermissionLocked are supported by the
    /// Switch kernel interface. Validation completes before any page is changed.
    pub fn set_memory_attribute(
        &mut self,
        address: u64,
        size: usize,
        mask: u32,
        attribute: u32,
    ) -> Result<(), MemoryError> {
        if size == 0
            || !address.is_multiple_of(PAGE_SIZE as u64)
            || !size.is_multiple_of(PAGE_SIZE)
            || (mask | attribute) != mask
            || (mask | attribute | SUPPORTED_MEMORY_ATTRIBUTES) != SUPPORTED_MEMORY_ATTRIBUTES
            || (mask & MEMORY_ATTRIBUTE_PERMISSION_LOCKED)
                != (attribute & MEMORY_ATTRIBUTE_PERMISSION_LOCKED)
        {
            return Err(MemoryError::InvalidMemoryAttribute);
        }
        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = address.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        let spans = self.range_regions(address, size, false, false, false)?;
        for (base, start_offset, span_size) in &spans {
            let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
            let span_end = start_offset.checked_add(*span_size).ok_or(MemoryError::AddressOverflow)?;
            if region.thread_local_page
                || !base.is_multiple_of(PAGE_SIZE as u64)
                || !start_offset.is_multiple_of(PAGE_SIZE)
                || !span_size.is_multiple_of(PAGE_SIZE)
                || span_end > region.size
                || span_end > region.memory_attributes.len() * PAGE_SIZE
            {
                return Err(MemoryError::InvalidMemoryAttribute);
            }
        }
        if address >= end {
            return Err(MemoryError::AddressOverflow);
        }

        // Stage all PermissionLocked ranges first. The memory attribute change
        // is all-or-nothing even if a later allocation for lock metadata fails.
        let mut staged_locks: Vec<(u64, Vec<LockedRange>)> = Vec::new();
        if attribute & MEMORY_ATTRIBUTE_PERMISSION_LOCKED != 0 {
            staged_locks.try_reserve_exact(spans.len())
                .map_err(|_| MemoryError::AllocationFailure)?;
            for (base, start_offset, span_size) in &spans {
                let end_offset = start_offset.checked_add(*span_size)
                    .ok_or(MemoryError::AddressOverflow)?;
                if let Some((_, ranges)) = staged_locks.iter_mut().find(|(candidate, _)| candidate == base) {
                    ranges.try_reserve(1).map_err(|_| MemoryError::AllocationFailure)?;
                    ranges.push(LockedRange { start: *start_offset, end: end_offset });
                } else {
                    let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
                    let mut ranges = Vec::new();
                    ranges.try_reserve_exact(region.permission_locks.len().saturating_add(1))
                        .map_err(|_| MemoryError::AllocationFailure)?;
                    ranges.extend(region.permission_locks.iter().copied());
                    ranges.push(LockedRange { start: *start_offset, end: end_offset });
                    staged_locks.push((*base, ranges));
                }
            }
            for (_, ranges) in staged_locks.iter_mut() {
                ranges.sort_unstable_by_key(|range| range.start);
                let mut coalesced = Vec::<LockedRange>::new();
                coalesced.try_reserve_exact(ranges.len())
                    .map_err(|_| MemoryError::AllocationFailure)?;
                for range in ranges.drain(..) {
                    if let Some(last) = coalesced.last_mut() {
                        if range.start <= last.end {
                            last.end = last.end.max(range.end);
                            continue;
                        }
                    }
                    coalesced.push(range);
                }
                *ranges = coalesced;
            }
        }

        for (base, start_offset, span_size) in &spans {
            let region = self.regions.get_mut(base).ok_or(MemoryError::MissingMapping)?;
            let first_page = start_offset / PAGE_SIZE;
            let last_page = first_page + span_size / PAGE_SIZE;
            for page in &mut region.memory_attributes[first_page..last_page] {
                *page = ((u32::from(*page) & !mask) | attribute) as u8;
            }
        }
        for (base, ranges) in staged_locks {
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            region.permission_locks = ranges;
        }
        Ok(())
    }

    /// True only when every page in the full CPU range is marked Uncached.
    /// NvMap allocation uses this gate before sharing CPU memory with Tegra.
    pub fn is_uncached_gpu_range(&self, address: u64, size: usize) -> Result<bool, MemoryError> {
        if size == 0 || !address.is_multiple_of(PAGE_SIZE as u64) || !size.is_multiple_of(PAGE_SIZE) {
            return Err(MemoryError::InvalidMemoryAttribute);
        }
        let spans = self.range_regions(address, size, false, false, false)?;
        for (base, start_offset, span_size) in spans {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            if region.thread_local_page
                || !base.is_multiple_of(PAGE_SIZE as u64)
                || !start_offset.is_multiple_of(PAGE_SIZE)
                || !span_size.is_multiple_of(PAGE_SIZE)
            {
                return Err(MemoryError::InvalidMemoryAttribute);
            }
            let first_page = start_offset / PAGE_SIZE;
            let last_page = first_page + span_size / PAGE_SIZE;
            if region.memory_attributes.get(first_page..last_page)
                .ok_or(MemoryError::InvalidMemoryAttribute)?
                .iter()
                .any(|page| u32::from(*page) & MEMORY_ATTRIBUTE_UNCACHED == 0)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Change permissions on one page-aligned subrange of a mapped region.
    ///
    /// Permission overrides are sparse range metadata: protecting a large
    /// region does not allocate or commit guest backing pages. The whole range
    /// is validated and the replacement override vector is allocated before
    /// any permission state is changed. This deliberately requires the target
    /// to be contained by one mapping; callers must not span gaps or VMAs.
    pub fn protect(
        &mut self,
        address: u64,
        size: usize,
        permissions: Permissions,
    ) -> Result<(), MemoryError> {
        // Horizon memory-permission SVCs accept only None, Read, and ReadWrite.
        if size == 0 || !(
            permissions == Permissions::default()
                || permissions == Permissions::READ
                || permissions == Permissions::READ_WRITE
        ) {
            return Err(MemoryError::InvalidInput);
        }

        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = address.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        if !address.is_multiple_of(PAGE_SIZE as u64) || !size.is_multiple_of(PAGE_SIZE) {
            return Err(MemoryError::UnalignedProtection);
        }

        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        if address < base || end > region.end {
            return Err(MemoryError::MissingMapping);
        }
        if region.thread_local_page {
            return Err(MemoryError::PermissionLocked);
        }
        if !base.is_multiple_of(PAGE_SIZE as u64) {
            return Err(MemoryError::UnalignedProtection);
        }
        let start_offset = usize::try_from(address - base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        if end_offset > region.size
            || !start_offset.is_multiple_of(PAGE_SIZE)
            || !end_offset.is_multiple_of(PAGE_SIZE)
        {
            return Err(MemoryError::UnalignedProtection);
        }
        if region.permission_locks.iter().any(|locked| {
            locked.start < end_offset && start_offset < locked.end
        }) {
            return Err(MemoryError::PermissionLocked);
        }
        if region.write_version == u64::MAX {
            return Err(MemoryError::VersionExhausted);
        }

        let mut overrides = Vec::new();
        overrides.try_reserve_exact(
            region.permission_overrides.len().saturating_add(3)
        ).map_err(|_| MemoryError::AllocationFailure)?;

        for existing in region.permission_overrides.iter().copied() {
            if existing.end <= start_offset || existing.start >= end_offset {
                overrides.push(existing);
                continue;
            }
            if existing.start < start_offset {
                overrides.push(PermissionRange {
                    start: existing.start,
                    end: start_offset,
                    permissions: existing.permissions,
                });
            }
            if existing.end > end_offset {
                overrides.push(PermissionRange {
                    start: end_offset,
                    end: existing.end,
                    permissions: existing.permissions,
                });
            }
        }

        if permissions != region.permissions {
            overrides.push(PermissionRange {
                start: start_offset,
                end: end_offset,
                permissions,
            });
        }

        overrides.sort_unstable_by_key(|range| range.start);
        let mut coalesced = Vec::<PermissionRange>::new();
        coalesced.try_reserve_exact(overrides.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for range in overrides {
            if let Some(last) = coalesced.last_mut() {
                if last.end == range.start && last.permissions == range.permissions {
                    last.end = range.end;
                    continue;
                }
            }
            coalesced.push(range);
        }

        let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
        region.permission_overrides = coalesced;
        // A permission transition invalidates any in-flight exclusive monitor
        // reservation associated with this region.
        region.write_version += 1;
        Ok(())
    }

    /// Atomically set permissions and permanently lock one page-aligned range.
    ///
    /// Unlike calling protect() and lock_permissions() separately, this method
    /// stages both metadata vectors first and then commits them together. A
    /// failed allocation or validation leaves both permissions and locks
    /// unchanged.
    pub fn protect_and_lock(
        &mut self,
        address: u64,
        size: usize,
        permissions: Permissions,
    ) -> Result<(), MemoryError> {
        // SVC 0x04 MapMemory and transfer-memory ownership use Permission_None;
        // all user protection requests remain in the kernel's None/Read/RW set.
        if size == 0 || !(
            permissions == Permissions::default()
                || permissions == Permissions::READ
                || permissions == Permissions::READ_WRITE
        ) {
            return Err(MemoryError::InvalidInput);
        }

        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = address.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        if !address.is_multiple_of(PAGE_SIZE as u64) || !size.is_multiple_of(PAGE_SIZE) {
            return Err(MemoryError::UnalignedProtection);
        }

        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        if address < base || end > region.end {
            return Err(MemoryError::MissingMapping);
        }
        if region.thread_local_page {
            return Err(MemoryError::PermissionLocked);
        }
        if !base.is_multiple_of(PAGE_SIZE as u64) {
            return Err(MemoryError::UnalignedProtection);
        }

        let start_offset = usize::try_from(address - base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        if end_offset > region.size
            || !start_offset.is_multiple_of(PAGE_SIZE)
            || !end_offset.is_multiple_of(PAGE_SIZE)
        {
            return Err(MemoryError::UnalignedProtection);
        }
        if region.permission_locks.iter().any(|locked| {
            locked.start < end_offset && start_offset < locked.end
        }) {
            return Err(MemoryError::PermissionLocked);
        }
        if region.write_version == u64::MAX {
            return Err(MemoryError::VersionExhausted);
        }

        let mut overrides = Vec::new();
        overrides.try_reserve_exact(region.permission_overrides.len().saturating_add(3))
            .map_err(|_| MemoryError::AllocationFailure)?;
        for existing in region.permission_overrides.iter().copied() {
            if existing.end <= start_offset || existing.start >= end_offset {
                overrides.push(existing);
                continue;
            }
            if existing.start < start_offset {
                overrides.push(PermissionRange {
                    start: existing.start,
                    end: start_offset,
                    permissions: existing.permissions,
                });
            }
            if existing.end > end_offset {
                overrides.push(PermissionRange {
                    start: end_offset,
                    end: existing.end,
                    permissions: existing.permissions,
                });
            }
        }
        if permissions != region.permissions {
            overrides.push(PermissionRange {
                start: start_offset,
                end: end_offset,
                permissions,
            });
        }
        overrides.sort_unstable_by_key(|range| range.start);
        let mut coalesced_overrides = Vec::<PermissionRange>::new();
        coalesced_overrides.try_reserve_exact(overrides.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for range in overrides {
            if let Some(last) = coalesced_overrides.last_mut() {
                if last.end == range.start && last.permissions == range.permissions {
                    last.end = range.end;
                    continue;
                }
            }
            coalesced_overrides.push(range);
        }

        let mut locks = Vec::new();
        locks.try_reserve_exact(region.permission_locks.len().saturating_add(1))
            .map_err(|_| MemoryError::AllocationFailure)?;
        locks.extend(region.permission_locks.iter().copied());
        locks.push(LockedRange { start: start_offset, end: end_offset });
        locks.sort_unstable_by_key(|range| range.start);
        let mut coalesced_locks = Vec::<LockedRange>::new();
        coalesced_locks.try_reserve_exact(locks.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for range in locks {
            if let Some(last) = coalesced_locks.last_mut() {
                if range.start <= last.end {
                    last.end = last.end.max(range.end);
                    continue;
                }
            }
            coalesced_locks.push(range);
        }

        let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
        region.permission_overrides = coalesced_overrides;
        region.permission_locks = coalesced_locks;
        // The atomic permission transition invalidates all exclusive reservations.
        region.write_version += 1;
        Ok(())
    }

    /// Lock the current permissions of a page-aligned mapped subrange.
    ///
    /// A locked range keeps its effective permissions but cannot be changed
    /// by a later `protect` call. Lock metadata is sparse and is staged before
    /// the region is mutated. Unmapping the entire region remains available so
    /// a failed enclosing loader transaction can roll back its mappings.
    pub fn lock_permissions(
        &mut self,
        address: u64,
        size: usize,
    ) -> Result<(), MemoryError> {
        if size == 0 {
            return Err(MemoryError::InvalidInput);
        }

        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = address.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        if !address.is_multiple_of(PAGE_SIZE as u64) || !size.is_multiple_of(PAGE_SIZE) {
            return Err(MemoryError::UnalignedProtection);
        }

        let (&base, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        if address < base || end > region.end {
            return Err(MemoryError::MissingMapping);
        }
        if region.thread_local_page {
            return Err(MemoryError::PermissionLocked);
        }
        if !base.is_multiple_of(PAGE_SIZE as u64) {
            return Err(MemoryError::UnalignedProtection);
        }

        let start_offset = usize::try_from(address - base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        if end_offset > region.size
            || !start_offset.is_multiple_of(PAGE_SIZE)
            || !end_offset.is_multiple_of(PAGE_SIZE)
        {
            return Err(MemoryError::UnalignedProtection);
        }

        let mut ranges = Vec::new();
        ranges.try_reserve_exact(region.permission_locks.len().saturating_add(1))
            .map_err(|_| MemoryError::AllocationFailure)?;
        ranges.extend(region.permission_locks.iter().copied());
        ranges.push(LockedRange { start: start_offset, end: end_offset });
        ranges.sort_unstable_by_key(|range| range.start);

        let mut coalesced = Vec::<LockedRange>::new();
        coalesced.try_reserve_exact(ranges.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for range in ranges {
            if let Some(last) = coalesced.last_mut() {
                if range.start <= last.end {
                    last.end = last.end.max(range.end);
                    continue;
                }
            }
            coalesced.push(range);
        }

        let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
        region.permission_locks = coalesced;
        Ok(())
    }

    pub fn unmap(&mut self, base: u64) -> Result<(), MemoryError> {
        if self.regions.get(&base).is_some_and(|region| {
            region.thread_local_page || !region.permission_locks.is_empty()
        }) {
            return Err(MemoryError::PermissionLocked);
        }
        let region = self.regions.remove(&base).ok_or(MemoryError::MissingMapping)?;
        self.mapped_bytes = self.mapped_bytes.saturating_sub(region.end - base);
        let mut released_pages = 0u64;
        for slot in region.pages.into_iter().flatten() {
            // The last virtual mapping owns release of the backing page.
            if Arc::strong_count(&slot) == 1 {
                let page = slot.write().unwrap_or_else(|error| error.into_inner()).take();
                if let Some(page) = page {
                    released_pages = released_pages.saturating_add(1);
                    self.release_backing_page(page);
                }
                if let Some(compressed) = self.compressed_pages.remove(&(Arc::as_ptr(&slot) as usize)) {
                    self.compressed_bytes = self.compressed_bytes
                        .saturating_sub(compressed.bytes.len() as u64);
                }
            }
        }
        self.committed_bytes = self.committed_bytes.saturating_sub(
            released_pages.saturating_mul(PAGE_SIZE as u64),
        );
        Ok(())
    }

    /// Unmap one exact SVC 0x51 transfer-memory alias. The source and
    /// destination mapping generations plus shared page-slot identity are
    /// verified before the destination VMA is removed.
    pub fn unmap_transfer_memory_alias_exact(
        &mut self,
        destination: u64,
        source: u64,
        size: usize,
        expected_source: GuestMemoryRegionIdentity,
        expected_destination: GuestMemoryRegionIdentity,
    ) -> Result<(), MemoryError> {
        if size == 0
            || !destination.is_multiple_of(PAGE_SIZE as u64)
            || !source.is_multiple_of(PAGE_SIZE as u64)
            || !size.is_multiple_of(PAGE_SIZE)
        {
            return Err(MemoryError::InvalidInput);
        }
        if self.mapped_region_identity(source, size)? != expected_source
            || self.mapped_region_identity(destination, size)? != expected_destination
        {
            return Err(MemoryError::StaleMappingIdentity);
        }

        let (&source_base, source_region) = self.regions.range(..=source).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let (&destination_base, destination_region) = self.regions.range(..=destination).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let source_offset = usize::try_from(source - source_base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let source_end = source_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        let first_page = source_offset / PAGE_SIZE;
        let page_count = size / PAGE_SIZE;
        let last_page = first_page.checked_add(page_count)
            .ok_or(MemoryError::AddressOverflow)?;
        if source < source_base || source_end > source_region.size
            || source_region.thread_local_page
            || destination_base != destination
            || destination_region.size != size
            || destination_region.mapping_generation != expected_destination.generation
            || !destination_region.shared_alias
            || destination_region.pages.len() != page_count
        {
            return Err(MemoryError::StaleMappingIdentity);
        }
        let source_pages = source_region.pages.get(first_page..last_page)
            .ok_or(MemoryError::MissingMapping)?;
        for (source_slot, destination_slot) in source_pages.iter()
            .zip(destination_region.pages.iter())
        {
            let source_slot = source_slot.as_ref().ok_or(MemoryError::MissingMapping)?;
            let destination_slot = destination_slot.as_ref().ok_or(MemoryError::MissingMapping)?;
            if !Arc::ptr_eq(source_slot, destination_slot) {
                return Err(MemoryError::StaleMappingIdentity);
            }
        }
        self.unmap_transfer_memory_alias(destination, size)
    }

    /// SVC 0x52 is restricted to a destination created by SVC 0x51.
    pub fn unmap_transfer_memory_alias(
        &mut self,
        base: u64,
        size: usize,
    ) -> Result<(), MemoryError> {
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if !region.shared_alias || region.size != size {
            return Err(MemoryError::InvalidInput);
        }
        self.unmap(base)?;
        // Recompute source-side alias markers from live page-slot references.
        // A marker must not remain sticky after the final alias is removed,
        // but it must stay set while any other VMA still shares a slot.
        for region in self.regions.values_mut() {
            region.has_shared_page_aliases = region.pages.iter().flatten()
                .any(|slot| Arc::strong_count(slot) > 1);
        }
        Ok(())
    }

    /// Unmap the exact alias created by SVC 0x04 and restore its source.
    /// Both mapping generations and the shared backing-slot relationship are
    /// checked before the destination is removed.
    pub fn unmap_memory_alias(
        &mut self,
        destination: u64,
        source: u64,
        size: usize,
        expected_source: GuestMemoryRegionIdentity,
        expected_destination: GuestMemoryRegionIdentity,
    ) -> Result<(), MemoryError> {
        if size == 0
            || !destination.is_multiple_of(PAGE_SIZE as u64)
            || !source.is_multiple_of(PAGE_SIZE as u64)
            || !size.is_multiple_of(PAGE_SIZE)
        {
            return Err(MemoryError::InvalidInput);
        }
        if self.mapped_region_identity(source, size)? != expected_source
            || self.mapped_region_identity(destination, size)? != expected_destination
        {
            return Err(MemoryError::StaleMappingIdentity);
        }
        let (&source_base, source_region) = self.regions.range(..=source).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let (&destination_base, destination_region) = self.regions.range(..=destination).next_back()
            .ok_or(MemoryError::MissingMapping)?;
        let source_offset = usize::try_from(source - source_base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let source_end = source_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;
        let source_first_page = source_offset / PAGE_SIZE;
        let page_count = size / PAGE_SIZE;
        let source_last_page = source_first_page.checked_add(page_count)
            .ok_or(MemoryError::AddressOverflow)?;
        if source < source_base || source_end > source_region.size
            || source_region.permissions != Permissions::READ_WRITE
            || source_region.thread_local_page
            || source_region.permission_overrides.len() != 1
            || source_region.permission_locks.len() != 1
            || source_region.permission_overrides[0] != (PermissionRange {
                start: source_offset,
                end: source_end,
                permissions: Permissions::default(),
            })
            || source_region.permission_locks[0] != (LockedRange {
                start: source_offset,
                end: source_end,
            })
            || source_region.write_version == u64::MAX
        {
            return Err(MemoryError::PermissionLocked);
        }
        if destination_base != destination
            || destination_region.size != size
            || destination_region.mapping_generation != expected_destination.generation
            || !destination_region.shared_alias
            || destination_region.pages.len() != page_count
        {
            return Err(MemoryError::StaleMappingIdentity);
        }
        let source_pages = source_region.pages.get(source_first_page..source_last_page)
            .ok_or(MemoryError::MissingMapping)?;
        for (source_slot, destination_slot) in source_pages.iter()
            .zip(destination_region.pages.iter())
        {
            let source_slot = source_slot.as_ref().ok_or(MemoryError::MissingMapping)?;
            let destination_slot = destination_slot.as_ref().ok_or(MemoryError::MissingMapping)?;
            if !Arc::ptr_eq(source_slot, destination_slot) {
                return Err(MemoryError::StaleMappingIdentity);
            }
        }

        // All source metadata is validated and no allocation is needed below.
        self.unmap_transfer_memory_alias(destination, size)?;
        let source_region = self.regions.get_mut(&source_base)
            .ok_or(MemoryError::MissingMapping)?;
        source_region.permission_overrides.clear();
        source_region.permission_locks.clear();
        source_region.has_shared_page_aliases = false;
        source_region.write_version += 1;
        Ok(())
    }

    fn range_regions(
        &self,
        address: u64,
        size: usize,
        require_read: bool,
        require_write: bool,
        require_execute: bool,
    ) -> Result<Vec<(u64, usize, usize)>, MemoryError> {
        if size == 0 { return Err(MemoryError::InvalidInput); }
        let end = address.checked_add(u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?)
            .ok_or(MemoryError::AddressOverflow)?;
        let mut cursor = address;
        let mut result = Vec::new();
        while cursor < end {
            let (&base, region) = self.regions.range(..=cursor).next_back()
                .ok_or(MemoryError::MissingMapping)?;
            if cursor < base || cursor >= region.end {
                return Err(MemoryError::MissingMapping);
            }
            let chunk_end = end.min(region.end);
            while cursor < chunk_end {
                let start_offset = usize::try_from(cursor - base)
                    .map_err(|_| MemoryError::AddressOverflow)?;

                let mut active_permissions = region.permissions;
                let mut permission_end = region.size;
                for override_range in &region.permission_overrides {
                    if start_offset < override_range.start {
                        permission_end = override_range.start;
                        break;
                    }
                    if start_offset < override_range.end {
                        active_permissions = override_range.permissions;
                        permission_end = override_range.end;
                        break;
                    }
                }

                if (require_read && !active_permissions.read)
                    || (require_write && !active_permissions.write)
                    || (require_execute && !active_permissions.execute)
                {
                    return Err(MemoryError::PermissionDenied);
                }

                let permission_end_address = base
                    .checked_add(permission_end as u64)
                    .ok_or(MemoryError::AddressOverflow)?;
                let span_end = chunk_end.min(permission_end_address);
                if span_end <= cursor {
                    return Err(MemoryError::InvalidInput);
                }
                let chunk_size = usize::try_from(span_end - cursor)
                    .map_err(|_| MemoryError::AddressOverflow)?;
                if region.thread_local_page {
                    let page = self.thread_local_pages.iter()
                        .find(|page| page.base == base)
                        .ok_or(MemoryError::MissingMapping)?;
                    let first_slot = start_offset / THREAD_LOCAL_REGION_SIZE;
                    let last_slot = (start_offset + chunk_size - 1) / THREAD_LOCAL_REGION_SIZE;
                    if last_slot >= THREAD_LOCAL_REGIONS_PER_PAGE
                        || page.used[first_slot..=last_slot].iter().any(|used| !*used)
                    {
                        return Err(MemoryError::MissingMapping);
                    }
                }
                result.try_reserve(1).map_err(|_| MemoryError::AllocationFailure)?;
                result.push((base, start_offset, chunk_size));
                cursor = span_end;
            }
        }
        Ok(result)
    }

    /// Fast path for the overwhelmingly common CPU access that stays inside
    /// one mapping and one permission span. Returning None delegates unusual
    /// cross-region or permission-split cases to the fully general validator.
    fn single_span_region(
        &self,
        address: u64,
        size: usize,
        require_read: bool,
        require_write: bool,
        require_execute: bool,
    ) -> Result<Option<(u64, usize)>, MemoryError> {
        if size == 0 {
            return Err(MemoryError::InvalidInput);
        }
        let end = address.checked_add(
            u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?,
        ).ok_or(MemoryError::AddressOverflow)?;
        let Some((&base, region)) = self.regions.range(..=address).next_back() else {
            return Ok(None);
        };
        if address < base || end > region.end {
            return Ok(None);
        }
        let start_offset = usize::try_from(address - base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let end_offset = start_offset.checked_add(size)
            .ok_or(MemoryError::AddressOverflow)?;

        let mut active_permissions = region.permissions;
        let mut permission_end = region.size;
        for override_range in &region.permission_overrides {
            if start_offset < override_range.start {
                permission_end = override_range.start;
                break;
            }
            if start_offset < override_range.end {
                active_permissions = override_range.permissions;
                permission_end = override_range.end;
                break;
            }
        }
        if (require_read && !active_permissions.read)
            || (require_write && !active_permissions.write)
            || (require_execute && !active_permissions.execute)
        {
            return Err(MemoryError::PermissionDenied);
        }
        if end_offset > permission_end {
            return Ok(None);
        }

        if region.thread_local_page {
            let page = self.thread_local_pages.iter()
                .find(|page| page.base == base)
                .ok_or(MemoryError::MissingMapping)?;
            let first_slot = start_offset / THREAD_LOCAL_REGION_SIZE;
            let last_slot = (end_offset - 1) / THREAD_LOCAL_REGION_SIZE;
            if last_slot >= THREAD_LOCAL_REGIONS_PER_PAGE
                || page.used[first_slot..=last_slot].iter().any(|used| !*used)
            {
                return Err(MemoryError::MissingMapping);
            }
        }
        Ok(Some((base, start_offset)))
    }

    /// Copy into an already-committed range without constructing span, page or
    /// staging vectors. Returns false when any backing page is still sparse so
    /// the caller can fall back to the transactional page-fault path.
    fn write_existing_region_range(
        &mut self,
        base: u64,
        region_offset: usize,
        input: &[u8],
    ) -> Result<bool, MemoryError> {
        if input.is_empty() {
            return Err(MemoryError::InvalidInput);
        }
        let end = region_offset.checked_add(input.len())
            .ok_or(MemoryError::AddressOverflow)?;
        let first_page = region_offset / PAGE_SIZE;
        let last_page = (end - 1) / PAGE_SIZE;

        // The common case is an ordinary, uniquely owned mapping. Do not
        // allocate alias bookkeeping or scan the entire VMA tree for it.
        let mut shared_page_ids = Vec::<usize>::new();
        shared_page_ids.try_reserve_exact(last_page - first_page + 1)
            .map_err(|_| MemoryError::AllocationFailure)?;
        {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            for index in first_page..=last_page {
                let Some(slot) = region.pages.get(index)
                    .ok_or(MemoryError::MissingMapping)?.as_ref() else {
                    return Ok(false);
                };
                if slot.read().unwrap_or_else(|error| error.into_inner()).is_none() {
                    return Ok(false);
                }
                if Arc::strong_count(slot) > 1 {
                    shared_page_ids.push(Arc::as_ptr(slot) as usize);
                }
            }
        }
        shared_page_ids.sort_unstable();
        shared_page_ids.dedup();

        let mut affected = Vec::<u64>::new();
        if !shared_page_ids.is_empty() {
            affected.try_reserve_exact(self.regions.len())
                .map_err(|_| MemoryError::AllocationFailure)?;
            for (region_base, region) in &self.regions {
                if region.pages.iter().flatten().any(|slot| {
                    shared_page_ids.binary_search(&(Arc::as_ptr(slot) as usize)).is_ok()
                }) {
                    if region.write_version == u64::MAX {
                        return Err(MemoryError::VersionExhausted);
                    }
                    affected.push(*region_base);
                }
            }
        } else if self.regions.get(&base)
            .ok_or(MemoryError::MissingMapping)?.write_version == u64::MAX
        {
            return Err(MemoryError::VersionExhausted);
        }

        {
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            let mut cursor = region_offset;
            let mut input_offset = 0usize;
            let mut remaining = input.len();
            while remaining != 0 {
                let page_index = cursor / PAGE_SIZE;
                let page_offset = cursor % PAGE_SIZE;
                let chunk = remaining.min(PAGE_SIZE - page_offset);
                let slot = region.pages.get(page_index)
                    .and_then(Option::as_ref).ok_or(MemoryError::MissingMapping)?;
                let mut guard = slot.write().unwrap_or_else(|error| error.into_inner());
                let page = guard.as_mut().ok_or(MemoryError::MissingMapping)?;
                page[page_offset..page_offset + chunk]
                    .copy_from_slice(&input[input_offset..input_offset + chunk]);
                cursor += chunk;
                input_offset += chunk;
                remaining -= chunk;
            }
            if affected.is_empty() {
                region.write_version += 1;
            }
        }
        // Shared aliases all observe the same bytes, so invalidate each
        // region-scoped revision after the writes have completed.
        for region_base in affected {
            self.regions.get_mut(&region_base)
                .ok_or(MemoryError::MissingMapping)?.write_version += 1;
        }
        Ok(true)
    }


    fn copy_region_range(
        &self,
        base: u64,
        region_offset: usize,
        output: &mut [u8],
    ) -> Result<(), MemoryError> {
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        let mut cursor = region_offset;
        let mut output_offset = 0usize;
        let mut remaining = output.len();
        while remaining != 0 {
            let page_index = cursor / PAGE_SIZE;
            let page_offset = cursor % PAGE_SIZE;
            let chunk = remaining.min(PAGE_SIZE - page_offset);
            let destination = &mut output[output_offset..output_offset + chunk];
            if let Some(slot) = region.pages.get(page_index)
                .ok_or(MemoryError::MissingMapping)?.as_ref()
            {
                self.copy_backing_slot_chunk(slot, page_offset, destination)?;
            } else {
                destination.fill(0);
            }
            cursor += chunk;
            output_offset += chunk;
            remaining -= chunk;
        }
        Ok(())
    }

    fn copy_from_spans(
        &self,
        spans: &[(u64, usize, usize)],
        output: &mut [u8],
    ) -> Result<(), MemoryError> {
        let mut output_offset = 0usize;
        for (base, region_offset, mut remaining) in spans.iter().copied() {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            let mut cursor = region_offset;
            while remaining != 0 {
                let page_index = cursor / PAGE_SIZE;
                let page_offset = cursor % PAGE_SIZE;
                let chunk = remaining.min(PAGE_SIZE - page_offset);
                let destination = &mut output[output_offset..output_offset + chunk];
                if let Some(slot) = region.pages.get(page_index)
                    .ok_or(MemoryError::MissingMapping)?.as_ref()
                {
                    self.copy_backing_slot_chunk(slot, page_offset, destination)?;
                } else {
                    destination.fill(0);
                }
                cursor += chunk;
                output_offset += chunk;
                remaining -= chunk;
            }
        }
        Ok(())
    }

    /// Allocate one native-layout 0x200-byte thread-local region. Eight slots
    /// share a committed 4 KiB page; page VAs are selected top-down from the
    /// same bounded host-runtime arena used by the native address-space layer.
    pub fn allocate_thread_local_region(&mut self) -> Result<u64, MemoryError> {
        for page_index in 0..self.thread_local_pages.len() {
            let page = self.thread_local_pages[page_index];
            let Some(slot) = page.used.iter().position(|used| !*used) else {
                continue;
            };
            let region = self.regions.get_mut(&page.base)
                .ok_or(MemoryError::MissingMapping)?;
            if !region.thread_local_page || region.size != PAGE_SIZE
                || region.pages.len() != 1
                || region.pages[0].as_ref()
                    .is_none_or(|slot| slot.read().unwrap_or_else(|error| error.into_inner()).is_none())
            {
                return Err(MemoryError::InvalidInput);
            }
            if region.write_version == u64::MAX {
                return Err(MemoryError::VersionExhausted);
            }
            let page_slot = region.pages.first().and_then(Option::as_ref)
                .ok_or(MemoryError::MissingMapping)?;
            let mut backing_guard = page_slot.write().unwrap_or_else(|error| error.into_inner());
            let backing = backing_guard.as_mut().ok_or(MemoryError::MissingMapping)?;
            let offset = slot * THREAD_LOCAL_REGION_SIZE;
            backing[offset..offset + THREAD_LOCAL_REGION_SIZE].fill(0);
            region.write_version += 1;
            self.thread_local_pages[page_index].used[slot] = true;
            return Ok(page.base + offset as u64);
        }

        self.thread_local_pages.try_reserve(1)
            .map_err(|_| MemoryError::AllocationFailure)?;
        let page_base = self.find_thread_local_page()?;
        // Use a fixed stack buffer for this one-page initialization instead
        // of a temporary heap Vec; map_with_data owns the committed page.
        let zero_page = [0u8; PAGE_SIZE];
        self.map(page_base, PAGE_SIZE, Permissions::READ_WRITE, Some(&zero_page))?;
        let region = self.regions.get_mut(&page_base)
            .ok_or(MemoryError::MissingMapping)?;
        region.thread_local_page = true;
        let mut used = [false; THREAD_LOCAL_REGIONS_PER_PAGE];
        used[0] = true;
        self.thread_local_pages.push(ThreadLocalPage { base: page_base, used });
        Ok(page_base)
    }

    fn find_thread_local_page(&self) -> Result<u64, MemoryError> {
        let page_mask = !(PAGE_SIZE as u64 - 1);
        let mut candidate = THREAD_LOCAL_ARENA_TOP;
        loop {
            if candidate < THREAD_LOCAL_ARENA_FLOOR {
                return Err(MemoryError::BudgetExceeded);
            }
            let end = candidate.checked_add(PAGE_SIZE as u64)
                .ok_or(MemoryError::AddressOverflow)?;

            if let Some((&next_base, _)) = self.regions.range(candidate..).next() {
                if next_base < end {
                    if next_base < PAGE_SIZE as u64 {
                        return Err(MemoryError::AddressOverflow);
                    }
                    let next_candidate =
                        (next_base - PAGE_SIZE as u64) & page_mask;
                    if next_candidate >= candidate {
                        return Err(MemoryError::AddressOverflow);
                    }
                    candidate = next_candidate;
                    continue;
                }
            }

            if let Some((&previous_base, previous)) =
                self.regions.range(..candidate).next_back()
            {
                if previous.end > candidate {
                    if previous_base < PAGE_SIZE as u64 {
                        return Err(MemoryError::AddressOverflow);
                    }
                    let next_candidate =
                        (previous_base - PAGE_SIZE as u64) & page_mask;
                    if next_candidate >= candidate {
                        return Err(MemoryError::AddressOverflow);
                    }
                    candidate = next_candidate;
                    continue;
                }
            }
            return Ok(candidate);
        }
    }

    /// Zero and free one TLR. Its page is unmapped only when all eight slots
    /// have been released, matching the native page-granular backing model.
    pub fn release_thread_local_region(&mut self, address: u64) -> Result<(), MemoryError> {
        if !address.is_multiple_of(THREAD_LOCAL_REGION_SIZE as u64) {
            return Err(MemoryError::InvalidInput);
        }
        let page_base = address & !(PAGE_SIZE as u64 - 1);
        let offset = usize::try_from(address - page_base)
            .map_err(|_| MemoryError::AddressOverflow)?;
        let slot = offset / THREAD_LOCAL_REGION_SIZE;
        if slot >= THREAD_LOCAL_REGIONS_PER_PAGE
            || !offset.is_multiple_of(THREAD_LOCAL_REGION_SIZE)
        {
            return Err(MemoryError::InvalidInput);
        }

        let page_index = self.thread_local_pages.iter()
            .position(|page| page.base == page_base)
            .ok_or(MemoryError::MissingMapping)?;
        if !self.thread_local_pages[page_index].used[slot] {
            return Err(MemoryError::MissingMapping);
        }
        let region = self.regions.get_mut(&page_base)
            .ok_or(MemoryError::MissingMapping)?;
        if !region.thread_local_page || region.size != PAGE_SIZE
            || region.pages.len() != 1
                || region.pages[0].as_ref()
                    .is_none_or(|slot| slot.read().unwrap_or_else(|error| error.into_inner()).is_none())
        {
            return Err(MemoryError::InvalidInput);
        }
        if region.write_version == u64::MAX {
            return Err(MemoryError::VersionExhausted);
        }
        let page_slot = region.pages.first().and_then(Option::as_ref)
            .ok_or(MemoryError::MissingMapping)?;
        let mut backing_guard = page_slot.write().unwrap_or_else(|error| error.into_inner());
        let backing = backing_guard.as_mut().ok_or(MemoryError::MissingMapping)?;
        backing[offset..offset + THREAD_LOCAL_REGION_SIZE].fill(0);
        region.write_version += 1;
        drop(backing_guard);
        self.thread_local_pages[page_index].used[slot] = false;

        if self.thread_local_pages[page_index].used.iter().all(|used| !*used) {
            let region = self.regions.remove(&page_base)
                .ok_or(MemoryError::MissingMapping)?;
            self.mapped_bytes = self.mapped_bytes.saturating_sub(region.end - page_base);
            let mut released_pages = 0u64;
            for slot in region.pages.into_iter().flatten() {
                if Arc::strong_count(&slot) == 1 {
                    let page = slot.write().unwrap_or_else(|error| error.into_inner()).take();
                    if let Some(page) = page {
                        released_pages = released_pages.saturating_add(1);
                        self.release_backing_page(page);
                    }
                }
            }
            self.committed_bytes = self.committed_bytes.saturating_sub(
                released_pages.saturating_mul(PAGE_SIZE as u64),
            );
            self.thread_local_pages.remove(page_index);
        }
        Ok(())
    }

    pub fn thread_local_region_count(&self) -> usize {
        self.thread_local_pages.iter()
            .map(|page| page.used.iter().filter(|used| **used).count())
            .sum()
    }

    /// Check execute permission without fetching or mutating guest bytes.
    pub fn validate_execute(&self, address: u64, length: usize) -> bool {
        match self.single_span_region(address, length, false, false, true) {
            Ok(Some(_)) => true,
            Ok(None) => self.range_regions(address, length, false, false, true).is_ok(),
            Err(_) => false,
        }
    }

    /// Check read permission without copying bytes or committing backing pages.
    pub fn validate_read(&self, address: u64, length: usize) -> bool {
        match self.single_span_region(address, length, true, false, false) {
            Ok(Some(_)) => true,
            Ok(None) => self.range_regions(address, length, true, false, false).is_ok(),
            Err(_) => false,
        }
    }

    /// Check write permission without committing backing pages or mutating bytes.
    pub fn validate_write(&self, address: u64, length: usize) -> bool {
        match self.single_span_region(address, length, false, true, false) {
            Ok(Some(_)) => true,
            Ok(None) => self.range_regions(address, length, false, true, false).is_ok(),
            Err(_) => false,
        }
    }

    /// Return the immutable identity of a mapped logical GuestMemory range
    /// without requiring the range to be currently readable or writable.
    /// This is required for transfer memory whose local permission can be
    /// Perm_None while a service owns the duplicated handle.
    pub fn mapped_region_identity(
        &self,
        address: u64,
        length: usize,
    ) -> Result<GuestMemoryRegionIdentity, MemoryError> {
        let base = if let Some((base, _)) =
            self.single_span_region(address, length, false, false, false)?
        {
            base
        } else {
            let spans = self.range_regions(address, length, false, false, false)?;
            let base = spans.first().map(|span| span.0).ok_or(MemoryError::MissingMapping)?;
            if spans.iter().any(|span| span.0 != base) {
                return Err(MemoryError::InvalidInput);
            }
            base
        };
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if region.mapping_generation == 0 {
            return Err(MemoryError::MappingGenerationExhausted);
        }
        Ok(GuestMemoryRegionIdentity {
            base,
            generation: region.mapping_generation,
        })
    }

    /// Return the immutable identity of one readable logical GuestMemory region.
    ///
    /// A range must be fully contained by exactly one region. The generation
    /// changes whenever a region is unmapped and a new region reuses its base.
    pub fn region_identity(
        &self,
        address: u64,
        length: usize,
    ) -> Result<GuestMemoryRegionIdentity, MemoryError> {
        let base = if let Some((base, _)) =
            self.single_span_region(address, length, true, false, false)?
        {
            base
        } else {
            let spans = self.range_regions(address, length, true, false, false)?;
            let base = spans.first().map(|span| span.0).ok_or(MemoryError::MissingMapping)?;
            if spans.iter().any(|span| span.0 != base) {
                return Err(MemoryError::InvalidInput);
            }
            base
        };
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if region.mapping_generation == 0 {
            return Err(MemoryError::MappingGenerationExhausted);
        }
        Ok(GuestMemoryRegionIdentity {
            base,
            generation: region.mapping_generation,
        })
    }

    /// Read a snapshot only when the CPU virtual range still belongs to the
    /// exact logical mapping captured by the GPU memory-object registration.
    pub fn read_with_revision_in_region(
        &self,
        expected: GuestMemoryRegionIdentity,
        address: u64,
        output: &mut [u8],
    ) -> Result<u64, MemoryError> {
        if self.region_identity(address, output.len())? != expected {
            return Err(MemoryError::StaleMappingIdentity);
        }
        self.read_with_revision(address, output)
    }

    /// Query a revision only when the CPU virtual range still belongs to the
    /// exact logical mapping captured by the GPU memory-object registration.
    pub fn read_revision_in_region(
        &self,
        expected: GuestMemoryRegionIdentity,
        address: u64,
        length: usize,
    ) -> Result<u64, MemoryError> {
        if self.region_identity(address, length)? != expected {
            return Err(MemoryError::StaleMappingIdentity);
        }
        self.read_revision(address, length)
    }

    /// Return a region generation for a mapped range without requiring read
    /// permission. This is used by GPU write-only mappings while retaining
    /// the same stale-region protection as readable snapshots.
    pub fn mapped_region_revision(
        &self,
        expected: GuestMemoryRegionIdentity,
        address: u64,
        length: usize,
    ) -> Result<u64, MemoryError> {
        if self.mapped_region_identity(address, length)? != expected {
            return Err(MemoryError::StaleMappingIdentity);
        }
        let revision = self.regions.get(&expected.base)
            .ok_or(MemoryError::MissingMapping)?.write_version;
        if revision == 0 {
            return Err(MemoryError::VersionExhausted);
        }
        Ok(revision)
    }

    /// Commit a write to the exact mapping generation and return the new
    /// region revision. Write permission is checked by the write operation;
    /// no read permission is required to obtain the post-write revision.
    pub fn write_with_revision_in_region(
        &mut self,
        expected: GuestMemoryRegionIdentity,
        address: u64,
        input: &[u8],
    ) -> Result<u64, MemoryError> {
        if input.is_empty() {
            return Err(MemoryError::InvalidInput);
        }
        if self.mapped_region_identity(address, input.len())? != expected {
            return Err(MemoryError::StaleMappingIdentity);
        }
        self.write(address, input)?;
        let revision = self.regions.get(&expected.base)
            .ok_or(MemoryError::MissingMapping)?.write_version;
        if revision == 0 {
            return Err(MemoryError::VersionExhausted);
        }
        Ok(revision)
    }

    pub fn read(&self, address: u64, output: &mut [u8]) -> Result<(), MemoryError> {
        if let Some((base, region_offset)) =
            self.single_span_region(address, output.len(), true, false, false)?
        {
            return self.copy_region_range(base, region_offset, output);
        }
        let spans = self.range_regions(address, output.len(), true, false, false)?;
        self.copy_from_spans(&spans, output)
    }

    /// Read a GPU-upload snapshot and return its region-scoped write revision.
    ///
    /// A snapshot must lie within one logical region so its revision identifies
    /// every byte in the range. Permission-split spans within that same region
    /// are supported. The caller receives a stable revision for the exact bytes
    /// copied by this call.
    pub fn read_with_revision(
        &self,
        address: u64,
        output: &mut [u8],
    ) -> Result<u64, MemoryError> {
        if output.is_empty() {
            return Err(MemoryError::InvalidInput);
        }
        if let Some((base, region_offset)) =
            self.single_span_region(address, output.len(), true, false, false)?
        {
            let revision = self.regions.get(&base)
                .ok_or(MemoryError::MissingMapping)?.write_version;
            if revision == 0 {
                return Err(MemoryError::VersionExhausted);
            }
            self.copy_region_range(base, region_offset, output)?;
            return Ok(revision);
        }
        let spans = self.range_regions(address, output.len(), true, false, false)?;
        let region_base = spans.first()
            .map(|span| span.0)
            .ok_or(MemoryError::MissingMapping)?;
        if spans.iter().any(|span| span.0 != region_base) {
            return Err(MemoryError::InvalidInput);
        }
        let revision = self.regions.get(&region_base)
            .ok_or(MemoryError::MissingMapping)?
            .write_version;
        if revision == 0 {
            return Err(MemoryError::VersionExhausted);
        }
        self.copy_from_spans(&spans, output)?;
        Ok(revision)
    }

    /// Return the current revision for a readable range without allocating or
    /// copying the underlying bytes. Ranges crossing logical regions are refused.
    pub fn read_revision(
        &self,
        address: u64,
        length: usize,
    ) -> Result<u64, MemoryError> {
        if length == 0 {
            return Err(MemoryError::InvalidInput);
        }
        if let Some((base, _)) =
            self.single_span_region(address, length, true, false, false)?
        {
            let revision = self.regions.get(&base)
                .ok_or(MemoryError::MissingMapping)?.write_version;
            return if revision == 0 {
                Err(MemoryError::VersionExhausted)
            } else {
                Ok(revision)
            };
        }
        let spans = self.range_regions(address, length, true, false, false)?;
        let region_base = spans.first()
            .map(|span| span.0)
            .ok_or(MemoryError::MissingMapping)?;
        if spans.iter().any(|span| span.0 != region_base) {
            return Err(MemoryError::InvalidInput);
        }
        let revision = self.regions.get(&region_base)
            .ok_or(MemoryError::MissingMapping)?
            .write_version;
        if revision == 0 {
            return Err(MemoryError::VersionExhausted);
        }
        Ok(revision)
    }

    pub fn write(&mut self, address: u64, input: &[u8]) -> Result<(), MemoryError> {
        if let Some((base, region_offset)) =
            self.single_span_region(address, input.len(), false, true, false)?
        {
            if self.write_existing_region_range(base, region_offset, input)? {
                return Ok(());
            }
        }
        let spans = self.range_regions(address, input.len(), false, true, false)?;
        self.write_spans(spans, input)
    }

    /// Initializes mapped bytes from trusted loader code without granting guest
    /// write permission. This is crate-private so guest execution cannot use it
    /// to bypass W^X or other region permissions.
    pub(crate) fn initialize(
        &mut self,
        address: u64,
        input: &[u8],
    ) -> Result<(), MemoryError> {
        let spans = self.range_regions(address, input.len(), false, false, false)?;
        self.write_spans(spans, input)
    }

    fn write_spans(
        &mut self,
        spans: Vec<(u64, usize, usize)>,
        input: &[u8],
    ) -> Result<(), MemoryError> {
        let mut maximum_touched_pages = 0usize;
        for (_, region_offset, len) in &spans {
            let first = *region_offset / PAGE_SIZE;
            let last = (*region_offset + *len - 1) / PAGE_SIZE;
            maximum_touched_pages = maximum_touched_pages.checked_add(last - first + 1)
                .ok_or(MemoryError::AllocationFailure)?;
        }

        let mut touched_page_ids = Vec::<usize>::new();
        touched_page_ids.try_reserve_exact(maximum_touched_pages)
            .map_err(|_| MemoryError::AllocationFailure)?;
        let mut missing_existing_slots = Vec::<(usize, GuestBackingSlot)>::new();
        missing_existing_slots.try_reserve_exact(maximum_touched_pages)
            .map_err(|_| MemoryError::AllocationFailure)?;
        let mut missing_page_indices = Vec::<(u64, usize)>::new();
        missing_page_indices.try_reserve_exact(maximum_touched_pages)
            .map_err(|_| MemoryError::AllocationFailure)?;

        // Read current metadata without materializing empty sparse slots.
        // Empty slots are only published after all range, revision, budget and
        // backing-allocation checks have completed.
        for (base, region_offset, len) in &spans {
            let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
            let first = *region_offset / PAGE_SIZE;
            let last = (*region_offset + *len - 1) / PAGE_SIZE;
            for page_index in first..=last {
                match region.pages.get(page_index).ok_or(MemoryError::MissingMapping)? {
                    Some(slot) => {
                        let id = Arc::as_ptr(slot) as usize;
                        touched_page_ids.push(id);
                        if slot.read().unwrap_or_else(|error| error.into_inner()).is_none() {
                            missing_existing_slots.push((id, Arc::clone(slot)));
                        }
                    }
                    None => missing_page_indices.push((*base, page_index)),
                }
            }
        }
        touched_page_ids.sort_unstable();
        touched_page_ids.dedup();
        missing_existing_slots.sort_unstable_by_key(|(id, _)| *id);
        missing_existing_slots.dedup_by_key(|(id, _)| *id);
        missing_page_indices.sort_unstable();
        missing_page_indices.dedup();

        // The span owner is always affected. Other regions only need revision
        // updates when they are explicit transfer aliases of already-materialized
        // slots; absent slots cannot be shared with another mapping.
        let alias_count = self.regions.values()
            .filter(|region| region.shared_alias || region.has_shared_page_aliases).count();
        let mut touched_regions = Vec::<u64>::new();
        touched_regions.try_reserve_exact(spans.len().saturating_add(alias_count))
            .map_err(|_| MemoryError::AllocationFailure)?;
        for (base, _, _) in &spans {
            if !touched_regions.contains(base) {
                let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
                if region.write_version == u64::MAX {
                    return Err(MemoryError::VersionExhausted);
                }
                touched_regions.push(*base);
            }
        }
        if !touched_page_ids.is_empty() {
            for (base, region) in &self.regions {
                if (region.shared_alias || region.has_shared_page_aliases)
                    && region.pages.iter().flatten().any(|slot| {
                        touched_page_ids.binary_search(&(Arc::as_ptr(slot) as usize)).is_ok()
                    }) && !touched_regions.contains(base)
                {
                    if region.write_version == u64::MAX {
                        return Err(MemoryError::VersionExhausted);
                    }
                    touched_regions.push(*base);
                }
            }
        }

        let additional_pages = missing_existing_slots.len()
            .checked_add(missing_page_indices.len())
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        let additional_backing = (additional_pages as u64)
            .checked_mul(PAGE_SIZE as u64)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        let new_committed = self.committed_bytes
            .checked_add(additional_backing)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        if new_committed > self.backing_budget_bytes {
            return Err(MemoryError::BackingBudgetExceeded);
        }

        // Reserve every staging container before removing pages from the recycle
        // cache. If any reserve or page allocation fails, GuestMemory metadata
        // remains unchanged and all staged pages return to the bounded cache.
        let mut staged_pages = Vec::<GuestBackingPage>::new();
        staged_pages.try_reserve_exact(additional_pages)
            .map_err(|_| MemoryError::AllocationFailure)?;
        let mut staged_existing = Vec::<(usize, GuestBackingSlot, GuestBackingPage)>::new();
        staged_existing.try_reserve_exact(missing_existing_slots.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        let mut staged_new_slots = Vec::<(u64, usize, GuestBackingSlot)>::new();
        staged_new_slots.try_reserve_exact(missing_page_indices.len())
            .map_err(|_| MemoryError::AllocationFailure)?;

        for _ in 0..additional_pages {
            match self.allocate_backing_page() {
                Ok(page) => staged_pages.push(page),
                Err(error) => {
                    for page in staged_pages.drain(..) {
                        self.release_backing_page(page);
                    }
                    return Err(error);
                }
            }
        }

        let mut page_iter = staged_pages.into_iter();
        for (identity, slot) in missing_existing_slots {
            let mut page = page_iter.next().expect("staged page count prevalidated");
            // A missing resident slot can represent either an untouched sparse
            // page or a compressed page. Restore the latter before publishing.
            if let Some(compressed) = self.compressed_pages.get(&identity) {
                decompress_guest_page(compressed, &mut page)?;
            }
            staged_existing.push((identity, slot, page));
        }
        for (base, page_index) in missing_page_indices {
            let page = page_iter.next().expect("staged page count prevalidated");
            staged_new_slots.push((base, page_index, Arc::new(RwLock::new(Some(page)))));
        }

        // Publish the complete staged set. All capacity and budget checks have
        // already passed; the following operations cannot return allocation errors.
        for (identity, slot, page) in staged_existing {
            let mut guard = slot.write().unwrap_or_else(|error| error.into_inner());
            if guard.is_none() {
                *guard = Some(page);
                if let Some(compressed) = self.compressed_pages.remove(&identity) {
                    self.compressed_bytes = self.compressed_bytes
                        .saturating_sub(compressed.bytes.len() as u64);
                }
            } else {
                self.release_backing_page(page);
            }
        }
        for (base, page_index, slot) in staged_new_slots {
            let region = self.regions.get_mut(&base)
                .expect("validated write span remains mapped");
            let target = region.pages.get_mut(page_index)
                .expect("validated write page remains mapped");
            debug_assert!(target.is_none());
            *target = Some(slot);
        }

        let mut input_offset = 0usize;
        for (base, region_offset, mut remaining) in spans {
            let region = self.regions.get(&base)
                .expect("validated write span remains mapped");
            let mut cursor = region_offset;
            while remaining != 0 {
                let page_index = cursor / PAGE_SIZE;
                let page_offset = cursor % PAGE_SIZE;
                let chunk = remaining.min(PAGE_SIZE - page_offset);
                let slot = region.pages.get(page_index)
                    .and_then(Option::as_ref)
                    .expect("staged write page is present");
                let mut guard = slot.write().unwrap_or_else(|error| error.into_inner());
                let page = guard.as_mut().expect("staged backing page is present");
                page[page_offset..page_offset + chunk]
                    .copy_from_slice(&input[input_offset..input_offset + chunk]);
                cursor += chunk;
                input_offset += chunk;
                remaining -= chunk;
            }
        }
        for base in touched_regions {
            self.regions.get_mut(&base)
                .expect("validated touched region remains mapped")
                .write_version += 1;
        }
        self.committed_bytes = new_committed;
        Ok(())
    }


    pub fn fetch_u32(&self, address: u64) -> Result<u32, MemoryError> {
        if address & 3 != 0 { return Err(MemoryError::InvalidInput); }
        let mut bytes = [0u8; 4];
        if let Some((base, region_offset)) =
            self.single_span_region(address, 4, false, false, true)?
        {
            self.copy_region_range(base, region_offset, &mut bytes)?;
            return Ok(u32::from_le_bytes(bytes));
        }
        let spans = self.range_regions(address, 4, false, false, true)?;
        if spans.len() != 1 { return Err(MemoryError::MissingMapping); }
        self.copy_from_spans(&spans, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    pub fn read_u64(&self, address: u64) -> Result<u64, MemoryError> {
        let mut bytes = [0u8; 8];
        self.read(address, &mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }
    pub fn write_u64(&mut self, address: u64, value: u64) -> Result<(), MemoryError> {
        self.write(address, &value.to_le_bytes())
    }

    pub fn load_exclusive_u64(&self, address: u64) -> Result<(u64, u64), MemoryError> {
        if address & 7 != 0 { return Err(MemoryError::InvalidInput); }
        let mut bytes = [0u8; 8];
        if let Some((base, region_offset)) =
            self.single_span_region(address, 8, true, false, false)?
        {
            self.copy_region_range(base, region_offset, &mut bytes)?;
            let version = self.regions.get(&base)
                .ok_or(MemoryError::MissingMapping)?.write_version;
            return Ok((u64::from_le_bytes(bytes), version));
        }
        let spans = self.range_regions(address, 8, true, false, false)?;
        if spans.len() != 1 { return Err(MemoryError::InvalidInput); }
        self.copy_from_spans(&spans, &mut bytes)?;
        let (base, _, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        Ok((u64::from_le_bytes(bytes), region.write_version))
    }

    pub fn store_exclusive_u64(
        &mut self,
        address: u64,
        expected_version: u64,
        value: u64,
    ) -> Result<bool, MemoryError> {
        if address & 7 != 0 { return Err(MemoryError::InvalidInput); }
        if let Some((base, region_offset)) =
            self.single_span_region(address, 8, false, true, false)?
        {
            let version = self.regions.get(&base)
                .ok_or(MemoryError::MissingMapping)?.write_version;
            if version != expected_version {
                return Ok(false);
            }
            if self.write_existing_region_range(base, region_offset, &value.to_le_bytes())? {
                return Ok(true);
            }
            self.write(address, &value.to_le_bytes())?;
            return Ok(true);
        }
        let spans = self.range_regions(address, 8, false, true, false)?;
        if spans.len() != 1 { return Err(MemoryError::InvalidInput); }
        let (base, _, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if region.write_version != expected_version { return Ok(false); }
        self.write(address, &value.to_le_bytes())?;
        Ok(true)
    }

    /// Look up a single 4 KiB page for direct single-threaded JIT access while `&mut self`
    /// is exclusively held. Uses `Arc::get_mut` + `RwLock::get_mut` so unique ownership is
    /// proven without `unsafe`. Rejects sparse, unmapped, TLS, shared-alias, split-permission,
    /// and (for writes) read-only or executable pages so SMC checks always hit slowpath.
    pub(crate) fn jit_page_ptr(&mut self, guest_page_base: u64, writable: bool) -> Option<*mut u8> {
        let page_mask = (PAGE_SIZE as u64) - 1;
        if (guest_page_base & page_mask) != 0 {
            return None;
        }
        let page_end = guest_page_base.checked_add(PAGE_SIZE as u64)?;
        let (&base, region) = self.regions.range_mut(..=guest_page_base).next_back()?;
        if guest_page_base < base
            || page_end > region.end
            || region.thread_local_page
            || region.shared_alias
        {
            return None;
        }
        let start_offset = usize::try_from(guest_page_base - base).ok()?;
        let end_offset = start_offset.checked_add(PAGE_SIZE)?;
        let mut active_permissions = region.permissions;
        let mut permission_end = region.size;
        for override_range in &region.permission_overrides {
            if start_offset < override_range.start {
                permission_end = override_range.start;
                break;
            }
            if start_offset < override_range.end {
                active_permissions = override_range.permissions;
                permission_end = override_range.end;
                break;
            }
        }
        if end_offset > permission_end || !active_permissions.read {
            return None;
        }
        if writable
            && (!active_permissions.write
                || active_permissions.execute
                || region.write_version == 0
                || region.write_version == u64::MAX)
        {
            return None;
        }
        let page_idx = start_offset / PAGE_SIZE;
        let slot = region.pages.get_mut(page_idx)?.as_mut()?;
        let lock = Arc::get_mut(slot)?;
        let maybe_page = lock.get_mut().ok()?;
        let page = maybe_page.as_mut()?;
        Some(page.as_mut_ptr())
    }

    /// Increment `write_version` for the region containing `guest_page_base` after one or more
    /// direct JIT fastpath writes completed on that page, keeping exclusive reservations sound.
    pub(crate) fn jit_bump_write_version(&mut self, guest_page_base: u64) {
        if let Some((_, region)) = self.regions.range_mut(..=guest_page_base).next_back() {
            if guest_page_base < region.end && region.write_version != 0 {
                region.write_version = region.write_version.checked_add(1).unwrap_or(0);
            }
        }
    }

    /// Naturally aligned exclusive read supporting 1, 2, 4, 8, or 16-byte
    /// AArch64 `LDXR*`/`LDAXR*`/`LDXP`/`LDAXP` accesses against one mapping's
    /// monotonic `write_version`.
    pub fn load_exclusive_bytes(
        &self,
        address: u64,
        out: &mut [u8],
    ) -> Result<u64, MemoryError> {
        let len = out.len();
        if !matches!(len, 1 | 2 | 4 | 8 | 16) || (address & ((len as u64) - 1)) != 0 {
            return Err(MemoryError::InvalidInput);
        }
        if let Some((base, region_offset)) =
            self.single_span_region(address, len, true, false, false)?
        {
            self.copy_region_range(base, region_offset, out)?;
            let version = self
                .regions
                .get(&base)
                .ok_or(MemoryError::MissingMapping)?
                .write_version;
            return Ok(version);
        }
        let spans = self.range_regions(address, len, true, false, false)?;
        if spans.len() != 1 {
            return Err(MemoryError::InvalidInput);
        }
        self.copy_from_spans(&spans, out)?;
        let (base, _, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        Ok(region.write_version)
    }

    /// Naturally aligned exclusive write supporting 1, 2, 4, 8, or 16-byte
    /// AArch64 `STXR*`/`STLXR*`/`STXP`/`STLXP` accesses; succeeds only when
    /// `write_version` matches `expected_version`.
    pub fn store_exclusive_bytes(
        &mut self,
        address: u64,
        expected_version: u64,
        bytes: &[u8],
    ) -> Result<bool, MemoryError> {
        let len = bytes.len();
        if !matches!(len, 1 | 2 | 4 | 8 | 16) || (address & ((len as u64) - 1)) != 0 {
            return Err(MemoryError::InvalidInput);
        }
        if let Some((base, region_offset)) =
            self.single_span_region(address, len, false, true, false)?
        {
            let version = self
                .regions
                .get(&base)
                .ok_or(MemoryError::MissingMapping)?
                .write_version;
            if version != expected_version {
                return Ok(false);
            }
            if self.write_existing_region_range(base, region_offset, bytes)? {
                return Ok(true);
            }
            self.write(address, bytes)?;
            return Ok(true);
        }
        let spans = self.range_regions(address, len, false, true, false)?;
        if spans.len() != 1 {
            return Err(MemoryError::InvalidInput);
        }
        let (base, _, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if region.write_version != expected_version {
            return Ok(false);
        }
        self.write(address, bytes)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_local_regions_match_native_page_and_slot_layout() {
        let mut memory = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        let addresses: Vec<u64> = (0..THREAD_LOCAL_REGIONS_PER_PAGE)
            .map(|_| memory.allocate_thread_local_region().unwrap())
            .collect();
        assert_eq!(addresses[0], THREAD_LOCAL_ARENA_TOP);
        assert_eq!(addresses[7] - addresses[0], 7 * THREAD_LOCAL_REGION_SIZE as u64);
        assert_eq!(memory.thread_local_region_count(), 8);
        assert_eq!(memory.mapped_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.allocate_thread_local_region(), Err(MemoryError::BudgetExceeded));

        memory.release_thread_local_region(addresses[3]).unwrap();
        assert_eq!(memory.thread_local_region_count(), 7);
        let mut byte = [0u8; 1];
        assert_eq!(memory.read(addresses[3], &mut byte), Err(MemoryError::MissingMapping));
        assert_eq!(memory.write(addresses[3], &[0xFF]), Err(MemoryError::MissingMapping));
        let replacement = memory.allocate_thread_local_region().unwrap();
        assert_eq!(replacement, addresses[3]);
        assert_eq!(memory.thread_local_region_count(), 8);

        for address in addresses.into_iter().filter(|address| *address != replacement) {
            memory.release_thread_local_region(address).unwrap();
        }
        memory.release_thread_local_region(replacement).unwrap();
        assert_eq!(memory.thread_local_region_count(), 0);
        assert_eq!(memory.mapped_bytes(), 0);
        assert_eq!(memory.committed_bytes(), 0);
    }

    #[test]
    fn thread_local_regions_zero_data_on_release_and_reuse() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        let address = memory.allocate_thread_local_region().unwrap();
        memory.write_u64(address + 0x80, 0xAABB_CCDD_EEFF_0011).unwrap();
        memory.release_thread_local_region(address).unwrap();
        let reused = memory.allocate_thread_local_region().unwrap();
        assert_eq!(reused, address);
        assert_eq!(memory.read_u64(reused + 0x80).unwrap(), 0);
    }

    #[test]
    fn thread_local_allocator_skips_existing_guest_mappings() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 3) as u64).unwrap();
        memory.map(
            THREAD_LOCAL_ARENA_TOP,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            None,
        ).unwrap();
        let address = memory.allocate_thread_local_region().unwrap();
        assert_eq!(address, THREAD_LOCAL_ARENA_TOP - PAGE_SIZE as u64);
        assert_eq!(memory.mapped_bytes(), (PAGE_SIZE * 2) as u64);
    }

    #[test]
    fn thread_local_pages_reject_generic_unmap_and_protection() {
        let mut memory = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        let address = memory.allocate_thread_local_region().unwrap();
        let page_base = address & !(PAGE_SIZE as u64 - 1);
        assert_eq!(memory.unmap(page_base), Err(MemoryError::PermissionLocked));
        assert_eq!(
            memory.protect(page_base, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::PermissionLocked)
        );
        assert_eq!(
            memory.protect_and_lock(page_base, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::PermissionLocked)
        );
        assert_eq!(
            memory.lock_permissions(page_base, PAGE_SIZE),
            Err(MemoryError::PermissionLocked)
        );
        memory.release_thread_local_region(address).unwrap();
    }

    #[test]
    fn thread_local_release_rejects_invalid_and_duplicate_slots() {
        let mut memory = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        let address = memory.allocate_thread_local_region().unwrap();
        assert_eq!(
            memory.release_thread_local_region(address + 1),
            Err(MemoryError::InvalidInput)
        );
        memory.release_thread_local_region(address).unwrap();
        assert_eq!(
            memory.release_thread_local_region(address),
            Err(MemoryError::MissingMapping)
        );
    }

    #[test]
    fn protect_and_lock_applies_read_only_permissions_atomically() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x70000, PAGE_SIZE * 3, Permissions::READ_WRITE, None).unwrap();
        memory.write_u64(0x70000, 1).unwrap();
        memory.write_u64(0x71000, 2).unwrap();
        memory.write_u64(0x72000, 3).unwrap();
        let committed_before = memory.committed_bytes();

        memory.protect_and_lock(0x71000, PAGE_SIZE, Permissions::READ).unwrap();

        assert_eq!(memory.read_u64(0x71000).unwrap(), 2);
        assert_eq!(
            memory.write_u64(0x71000, 9),
            Err(MemoryError::PermissionDenied)
        );
        assert_eq!(
            memory.protect(0x71000, PAGE_SIZE, Permissions::READ_WRITE),
            Err(MemoryError::PermissionLocked)
        );
        assert_eq!(
            memory.protect_and_lock(0x71000, PAGE_SIZE, Permissions::READ_WRITE),
            Err(MemoryError::PermissionLocked)
        );

        // Neither adjacent page is accidentally protected or locked.
        memory.write_u64(0x70000, 4).unwrap();
        memory.write_u64(0x72000, 5).unwrap();
        assert_eq!(memory.committed_bytes(), committed_before);
    }

    #[test]
    fn protect_and_lock_rejects_invalid_ranges_without_partial_state() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x80000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();

        assert_eq!(
            memory.protect_and_lock(0x80001, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::UnalignedProtection)
        );
        assert_eq!(
            memory.protect_and_lock(0x80000, PAGE_SIZE * 3, Permissions::READ),
            Err(MemoryError::MissingMapping)
        );
        assert_eq!(
            memory.protect_and_lock(0x80000, PAGE_SIZE, Permissions { read: false, write: true, execute: false }),
            Err(MemoryError::InvalidInput)
        );
        memory.write_u64(0x80000, 0x1234).unwrap();
        assert_eq!(memory.read_u64(0x80000).unwrap(), 0x1234);

        memory.protect_and_lock(0x80000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(memory.write_u64(0x80000, 0x5678), Err(MemoryError::PermissionDenied));
        memory.write_u64(0x81000, 0x9abc).unwrap();
    }

    #[test]
    fn locked_permissions_reject_later_protection_changes_transactionally() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x50000, PAGE_SIZE * 3, Permissions::READ_WRITE, None).unwrap();
        memory.write_u64(0x50000, 1).unwrap();
        memory.write_u64(0x51000, 2).unwrap();
        memory.write_u64(0x52000, 3).unwrap();

        memory.protect(0x51000, PAGE_SIZE, Permissions::READ).unwrap();
        memory.lock_permissions(0x51000, PAGE_SIZE).unwrap();

        assert_eq!(
            memory.protect(0x51000, PAGE_SIZE, Permissions::READ_WRITE),
            Err(MemoryError::PermissionLocked)
        );
        assert_eq!(memory.write_u64(0x51000, 9), Err(MemoryError::PermissionDenied));
        memory.write_u64(0x50000, 4).unwrap();
        memory.write_u64(0x52000, 5).unwrap();

        // A request spanning the locked page is rejected as a whole; neither
        // neighboring page has its permission changed.
        assert_eq!(
            memory.protect(0x50000, PAGE_SIZE * 3, Permissions::READ),
            Err(MemoryError::PermissionLocked)
        );
        memory.write_u64(0x50000, 6).unwrap();
        memory.write_u64(0x52000, 7).unwrap();
    }

    #[test]
    fn permission_locks_are_page_aligned_bounded_and_coalesced() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x60000, PAGE_SIZE * 3, Permissions::READ_WRITE, None).unwrap();

        assert_eq!(
            memory.lock_permissions(0x60001, PAGE_SIZE),
            Err(MemoryError::UnalignedProtection)
        );
        assert_eq!(
            memory.lock_permissions(0x60000, PAGE_SIZE * 4),
            Err(MemoryError::MissingMapping)
        );

        memory.lock_permissions(0x60000, PAGE_SIZE).unwrap();
        memory.lock_permissions(0x61000, PAGE_SIZE).unwrap();
        memory.lock_permissions(0x60000, PAGE_SIZE * 2).unwrap();
        assert_eq!(
            memory.protect(0x60000, PAGE_SIZE * 2, Permissions::READ),
            Err(MemoryError::PermissionLocked)
        );

        // The adjacent unlocked page remains mutable.
        memory.protect(0x62000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(
            memory.protect(0x62000, PAGE_SIZE, Permissions::READ_WRITE),
            Ok(())
        );
    }

    #[test]
    fn page_range_protection_changes_only_the_requested_pages() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        memory.map(0x4000, PAGE_SIZE * 3, Permissions::READ_WRITE, None).unwrap();
        memory.write_u64(0x4000, 0x1111).unwrap();
        memory.write_u64(0x5000, 0x2222).unwrap();
        memory.write_u64(0x6000, 0x3333).unwrap();
        let committed_before = memory.committed_bytes();

        memory.protect(0x5000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(memory.read_u64(0x5000).unwrap(), 0x2222);
        assert_eq!(memory.write_u64(0x5000, 0xaaaa), Err(MemoryError::PermissionDenied));
        memory.write_u64(0x4000, 0x4444).unwrap();
        memory.write_u64(0x6000, 0x6666).unwrap();
        assert_eq!(memory.committed_bytes(), committed_before);

        memory.protect(0x5000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        memory.write_u64(0x5000, 0x5555).unwrap();
        assert_eq!(memory.read_u64(0x5000).unwrap(), 0x5555);
    }

    #[test]
    fn free_range_search_and_resize_preserve_heap_contents() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 32) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE * 2, Permissions::READ_EXECUTE, None).unwrap();
        memory.map(0x6000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(
            memory.find_free_range(0x1000, 0x20_000, PAGE_SIZE as u64 * 2, PAGE_SIZE as u64),
            Ok(0x3000),
        );
        let heap_base = memory.find_free_range(
            0x20_000, 0x80_000, (PAGE_SIZE * 2) as u64, (PAGE_SIZE * 2) as u64,
        ).unwrap();
        memory.map(heap_base, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        memory.write(heap_base, b"heap-data").unwrap();
        memory.resize_region(heap_base, PAGE_SIZE * 4).unwrap();
        let mut output = [0u8; 9];
        memory.read(heap_base, &mut output).unwrap();
        assert_eq!(&output, b"heap-data");
        memory.write(heap_base + (PAGE_SIZE * 3) as u64, b"tail").unwrap();
        memory.resize_region(heap_base, PAGE_SIZE * 2).unwrap();
        assert_eq!(memory.read(heap_base, &mut output), Ok(()));
        assert_eq!(memory.find_free_range(
            heap_base + (PAGE_SIZE * 2) as u64,
            heap_base + (PAGE_SIZE * 4) as u64,
            PAGE_SIZE as u64,
            PAGE_SIZE as u64,
        ), Ok(heap_base + (PAGE_SIZE * 2) as u64));
    }

    #[test]
    fn page_range_protection_can_grant_permissions_beyond_region_defaults() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x7000, PAGE_SIZE * 2, Permissions::READ, None).unwrap();
        assert_eq!(memory.write_u64(0x7000, 1), Err(MemoryError::PermissionDenied));
        memory.protect(0x8000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        memory.write_u64(0x8000, 0x1122).unwrap();
        assert_eq!(memory.read_u64(0x8000).unwrap(), 0x1122);
        assert_eq!(memory.write_u64(0x7000, 2), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn page_range_protection_preserves_overrides_on_both_sides() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        memory.map(0x8000, PAGE_SIZE * 4, Permissions::READ_WRITE, None).unwrap();
        memory.protect(0x9000, PAGE_SIZE * 3, Permissions::READ).unwrap();
        memory.protect(0xa000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();

        assert_eq!(memory.write_u64(0x9000, 1), Err(MemoryError::PermissionDenied));
        memory.write_u64(0xa000, 2).unwrap();
        assert_eq!(memory.write_u64(0xb000, 3), Err(MemoryError::PermissionDenied));
        memory.write_u64(0x8000, 4).unwrap();
        assert_eq!(memory.write_u64(0xbff8, 5), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn invalid_page_protection_is_rejected_without_changing_permissions() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x10000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.protect(0x10001, PAGE_SIZE, Permissions::READ), Err(MemoryError::UnalignedProtection));
        assert_eq!(memory.protect(0x10000, PAGE_SIZE * 3, Permissions::READ), Err(MemoryError::MissingMapping));
        assert_eq!(memory.protect(0x10000, PAGE_SIZE, Permissions { read: false, write: true, execute: false }), Err(MemoryError::InvalidInput));
        memory.write_u64(0x10000, 7).unwrap();
        assert_eq!(memory.read_u64(0x10000).unwrap(), 7);
    }

    #[test]
    fn one_cross_override_write_advances_a_region_generation_once() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 3) as u64).unwrap();
        memory.map(0x30000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        memory.protect(0x31000, PAGE_SIZE, Permissions::READ).unwrap();
        memory.regions.get_mut(&0x30000).unwrap().write_version = u64::MAX - 1;
        memory.initialize(0x30ffc, &[0x5a; 8]).unwrap();
        assert_eq!(memory.regions.get(&0x30000).unwrap().write_version, u64::MAX);
        let mut output = [0u8; 8];
        memory.read(0x30ffc, &mut output).unwrap();
        assert_eq!(output, [0x5a; 8]);
    }

    #[test]
    fn protection_changes_invalidate_exclusive_store_versions() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x20000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let (_, version) = memory.load_exclusive_u64(0x20000).unwrap();
        memory.protect(0x20000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(
            memory.store_exclusive_u64(0x20000, version, 9),
            Err(MemoryError::PermissionDenied)
        );
        memory.protect(0x20000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        assert!(!memory.store_exclusive_u64(0x20000, version, 9).unwrap());
    }

    #[test]
    fn loader_initialization_populates_executable_mapping_without_guest_write_access() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory
            .map(0x4000, 4096, Permissions::READ_EXECUTE, None)
            .unwrap();
        memory.initialize(0x4000, b"CODE").unwrap();

        let mut code = [0u8; 4];
        memory.read(0x4000, &mut code).unwrap();
        assert_eq!(&code, b"CODE");
        assert_eq!(memory.fetch_u32(0x4000).unwrap(), u32::from_le_bytes(*b"CODE"));
        assert_eq!(
            memory.write(0x4000, b"FAIL"),
            Err(MemoryError::PermissionDenied)
        );
    }

    #[test]
    fn snapshot_read_returns_region_revision_and_rejects_cross_region_ranges() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.map(0x2000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut bytes = [0u8; 4];
        let initial_revision = memory.read_with_revision(0x1000, &mut bytes).unwrap();
        assert!(initial_revision > 0);
        assert_eq!(bytes, [0; 4]);

        memory.write(0x1000, &[1, 2, 3, 4]).unwrap();
        let updated_revision = memory.read_with_revision(0x1000, &mut bytes).unwrap();
        assert!(updated_revision > initial_revision);
        assert_eq!(bytes, [1, 2, 3, 4]);
        assert_eq!(memory.read_revision(0x1000, 4), Ok(updated_revision));

        // The two regions are adjacent and individually readable, but there is
        // no single revision that describes a range crossing both regions.
        assert_eq!(
            memory.read_revision(0x1ffe, 4),
            Err(MemoryError::InvalidInput)
        );
        assert_eq!(
            memory.read_with_revision(0x1ffe, &mut [0u8; 4]),
            Err(MemoryError::InvalidInput)
        );

        let mut no_read = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        no_read.map(
            0x4000,
            PAGE_SIZE,
            Permissions { read: false, write: true, execute: false },
            None,
        ).unwrap();
        assert_eq!(
            no_read.read_revision(0x4000, 4),
            Err(MemoryError::PermissionDenied)
        );
    }

    

    

    

    #[test]
    fn guest_memory_enforces_four_gib_dram_and_switch_application_pool_backing_cap() {
        let mut memory = GuestMemory::new(MAXIMUM_GUEST_MEMORY_BUDGET_BYTES).unwrap();
        assert_eq!(memory.budget_bytes(), SWITCH_STANDARD_DRAM_BYTES);
        assert_eq!(memory.backing_budget_bytes(), DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(memory.backing_budget_limit_bytes(), SWITCH_STANDARD_APPLICATION_POOL_BYTES);
        assert_eq!(memory.committed_bytes(), 0);

        let (previous, applied, committed) =
            memory.set_backing_budget_limit(1024 * 1024 * 1024);
        assert_eq!(previous, DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(applied, 1024 * 1024 * 1024);
        assert_eq!(committed, 0);

        // A large Android sample cannot raise resident backing above the exact
        // Switch title ApplicationPool.
        let (_, capped, _) = memory.set_backing_budget_limit(
            MAXIMUM_GUEST_MEMORY_BUDGET_BYTES + PAGE_SIZE as u64,
        );
        assert_eq!(capped, SWITCH_STANDARD_APPLICATION_POOL_BYTES);
        assert!(matches!(
            GuestMemory::new(MAXIMUM_GUEST_MEMORY_BUDGET_BYTES + PAGE_SIZE as u64),
            Err(MemoryError::BudgetExceeded)
        ));
    }

    #[test]
    fn title_logical_pool_is_separate_from_android_resident_backing() {
        let mut memory = GuestMemory::new_with_backing_budget(
            SWITCH_STANDARD_APPLICATION_POOL_BYTES,
            2 * PAGE_SIZE as u64,
        ).unwrap();
        assert_eq!(memory.budget_bytes(), SWITCH_STANDARD_APPLICATION_POOL_BYTES);
        assert_eq!(memory.backing_budget_bytes(), 2 * PAGE_SIZE as u64);
        memory.map(0x1000, 3 * PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory.write_u64(0x1000, 1).unwrap();
        memory.write_u64(0x2000, 2).unwrap();
        assert_eq!(memory.committed_bytes(), 2 * PAGE_SIZE as u64);
        assert_eq!(
            memory.write_u64(0x3000, 3),
            Err(MemoryError::BackingBudgetExceeded)
        );
        assert_eq!(memory.mapped_bytes(), 3 * PAGE_SIZE as u64);
        assert_eq!(memory.read_u64(0x3000).unwrap(), 0);
    }

    #[test]
    fn maps_reads_writes_and_enforces_permissions() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory.map(0x1000, 4096, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.committed_bytes(), 0);
        memory.write_u64(0x1000, 0x1122334455667788).unwrap();
        assert_eq!(memory.read_u64(0x1000).unwrap(), 0x1122334455667788);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.fetch_u32(0x1000), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn large_guest_regions_remain_metadata_sparse_until_written() {
        let mut memory = GuestMemory::new(MAXIMUM_GUEST_MEMORY_BUDGET_BYTES).unwrap();
        memory.map(0x1000, 2 * 1024 * 1024 * 1024usize, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.mapped_bytes(), 2 * 1024 * 1024 * 1024);
        assert_eq!(memory.committed_bytes(), 0);
        let region = memory.regions.get(&0x1000).unwrap();
        assert_eq!(region.pages.len(), (2 * 1024 * 1024 * 1024usize) / PAGE_SIZE);
        assert!(region.pages.iter().all(Option::is_none));

        let address = 0x1000 + 1024 * 1024 * 1024;
        memory.write_u64(address, 7).unwrap();
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.read_u64(address).unwrap(), 7);
        let region = memory.regions.get(&0x1000).unwrap();
        assert_eq!(region.pages.iter().filter(|slot| slot.is_some()).count(), 1);
    }

    #[test]
    fn failed_transfer_alias_does_not_mutate_source_sparse_slots() {
        let mut memory = GuestMemory::new(16 * PAGE_SIZE as u64).unwrap();
        memory.map(0x1000, 2 * PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let source = memory.mapped_region_identity(0x1000, 2 * PAGE_SIZE).unwrap();
        memory.next_mapping_generation = 0;

        assert_eq!(
            memory.map_transfer_memory_alias(
                0x4000, 0x1000, 2 * PAGE_SIZE, Permissions::READ_WRITE, source,
            ),
            Err(MemoryError::MappingGenerationExhausted)
        );
        let source_region = memory.regions.get(&0x1000).unwrap();
        assert!(!source_region.has_shared_page_aliases);
        assert!(source_region.pages.iter().all(Option::is_none));
        assert!(!memory.regions.contains_key(&0x4000));
        assert_eq!(memory.mapped_bytes(), 2 * PAGE_SIZE as u64);
        assert_eq!(memory.committed_bytes(), 0);
    }

    #[test]
    fn query_memory_distinguishes_transfer_and_stack_alias_states() {
        const SOURCE: u64 = USER_ADDRESS_SPACE_START + 0x1000;
        let mut memory = GuestMemory::new(16 * PAGE_SIZE as u64).unwrap();
        memory.map(SOURCE, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let identity = memory.mapped_region_identity(SOURCE, PAGE_SIZE).unwrap();

        // A normal RW transfer-memory owner is exposed as SharedTransfered.
        let shared_destination = SOURCE + 0x3000;
        memory.map_transfer_memory_alias(
            shared_destination, SOURCE, PAGE_SIZE, Permissions::READ_WRITE, identity,
        ).unwrap();
        assert_eq!(memory.query_info(shared_destination).state, MEMORY_STATE_SHARED_TRANSFERED);
        memory.unmap_transfer_memory_alias(shared_destination, PAGE_SIZE).unwrap();

        // A None-permission transfer owner is exposed as Transfered.
        memory.protect_and_lock(SOURCE, PAGE_SIZE, Permissions::default()).unwrap();
        let none_destination = SOURCE + 0x5000;
        memory.map_transfer_memory_alias(
            none_destination, SOURCE, PAGE_SIZE, Permissions::READ_WRITE, identity,
        ).unwrap();
        assert_eq!(memory.query_info(none_destination).state, MEMORY_STATE_TRANSFERED);
        memory.unmap_transfer_memory_alias(none_destination, PAGE_SIZE).unwrap();
        memory.unlock_transfer_memory_range(
            SOURCE,
            PAGE_SIZE,
            identity,
            Permissions::default(),
            Permissions::READ_WRITE,
        ).unwrap();

        // SVC 0x04 MapMemory uses the Stack state, not transfer-memory states.
        let stack_destination = SOURCE + 0x7000;
        memory.map_memory_alias(stack_destination, SOURCE, PAGE_SIZE).unwrap();
        assert_eq!(memory.query_info(stack_destination).state, MEMORY_STATE_STACK);
        let destination = memory.mapped_region_identity(stack_destination, PAGE_SIZE).unwrap();
        memory.unmap_memory_alias(
            stack_destination, SOURCE, PAGE_SIZE, identity, destination,
        ).unwrap();
    }

    #[test]
    fn transfer_memory_alias_materializes_only_shared_slots_and_retires_once() {
        let mut memory = GuestMemory::new(16 * PAGE_SIZE as u64).unwrap();
        memory.map(0x1000, 2 * PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let source = memory.mapped_region_identity(0x1000, 2 * PAGE_SIZE).unwrap();
        let alias = memory.map_transfer_memory_alias(
            0x4000, 0x1000, 2 * PAGE_SIZE, Permissions::READ_WRITE, source,
        ).unwrap();

        assert_eq!(memory.committed_bytes(), 0);
        assert!(memory.regions.get(&0x1000).unwrap().pages.iter().all(Option::is_some));
        assert!(memory.regions.get(&0x4000).unwrap().pages.iter().all(Option::is_some));

        memory.write_u64(0x4008, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(memory.read_u64(0x1008).unwrap(), 0x1122_3344_5566_7788);
        assert_eq!(memory.read_u64(0x4008).unwrap(), 0x1122_3344_5566_7788);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.read_revision(0x1008, 8).unwrap(), memory.read_revision(0x4008, 8).unwrap());

        // Cloning deep-copies the address space but preserves relationships
        // among the clone's own aliases, never sharing pages with the source.
        let mut cloned = memory.clone();
        cloned.write_u64(0x4008, 0xAABB_CCDD_EEFF_0011).unwrap();
        assert_eq!(cloned.read_u64(0x1008).unwrap(), 0xAABB_CCDD_EEFF_0011);
        assert_eq!(memory.read_u64(0x1008).unwrap(), 0x1122_3344_5566_7788);

        memory.unmap_transfer_memory_alias(alias.base, 2 * PAGE_SIZE).unwrap();
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        memory.unmap(source.base).unwrap();
        assert_eq!(memory.committed_bytes(), 0);
    }

    #[test]
    fn partial_initialization_keeps_bss_pages_sparse() {
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        memory.map_with_data(
            0x1000,
            64 * 1024,
            Permissions::READ_WRITE,
            0,
            Some(&[0xAA, 0xBB, 0xCC, 0xDD]),
        ).unwrap();
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        let mut code = [0u8; 4];
        memory.read(0x1000, &mut code).unwrap();
        assert_eq!(code, [0xAA, 0xBB, 0xCC, 0xDD]);
        let mut bss = [0xFFu8; 16];
        memory.read(0x5000, &mut bss).unwrap();
        assert_eq!(bss, [0; 16]);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
    }

    #[test]
    fn backing_budget_failure_does_not_partially_write() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 4, Permissions::READ_WRITE, Some(&[1, 2, 3, 4])).unwrap();
        memory.map(0x1004, 4, Permissions::READ_WRITE, None).unwrap();
        let input = [9, 9, 9, 9, 8, 8, 8, 8];
        assert_eq!(
            memory.write(0x1000, &input),
            Err(MemoryError::BackingBudgetExceeded)
        );
        let mut observed = [0u8; 8];
        memory.read(0x1000, &mut observed).unwrap();
        assert_eq!(observed, [1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        // A rejected commitment must not leave an empty Arc/RwLock slot behind.
        assert!(memory.regions.get(&0x1004).unwrap().pages[0].is_none());
    }

    #[test]
    fn rejects_overlap_overflow_and_budget_exhaustion() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 2048, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.map(0x17FF, 2048, Permissions::READ_WRITE, None), Err(MemoryError::OverlappingMapping));
        assert_eq!(memory.map(u64::MAX - 2, 8, Permissions::READ_WRITE, None), Err(MemoryError::AddressOverflow));
        assert_eq!(memory.map(0x3000, 2049, Permissions::READ_WRITE, None), Err(MemoryError::BudgetExceeded));
    }

    #[test]
    fn cross_region_transfer_requires_contiguous_permissions() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory.map(0x1000, 4, Permissions::READ_WRITE, Some(&[1,2,3,4])).unwrap();
        memory.map(0x1004, 4, Permissions::READ, Some(&[5,6,7,8])).unwrap();
        let mut bytes = [0u8; 8];
        memory.read(0x1000, &mut bytes).unwrap();
        assert_eq!(bytes, [1,2,3,4,5,6,7,8]);
        assert_eq!(memory.write(0x1000, &bytes), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn exclusive_store_observes_intervening_writes() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 4096, Permissions::READ_WRITE, None).unwrap();
        let (_, version) = memory.load_exclusive_u64(0x1000).unwrap();
        memory.write_u64(0x1000, 9).unwrap();
        assert!(!memory.store_exclusive_u64(0x1000, version, 11).unwrap());
        let (_, version) = memory.load_exclusive_u64(0x1000).unwrap();
        assert!(memory.store_exclusive_u64(0x1000, version, 11).unwrap());
        assert_eq!(memory.read_u64(0x1000).unwrap(), 11);
    }
    #[test]
    fn full_zstd_frame_round_trips_non_constant_guest_pages() {
        let mut page = [0u8; PAGE_SIZE];
        for (index, byte) in page.iter_mut().enumerate() {
            *byte = ((index / 64) % 7) as u8 ^ ((index % 13) as u8);
        }
        let frame = rusty_zstd::compress(&page, 1).unwrap();
        assert!(frame.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]));
        assert!(frame.len() < PAGE_SIZE);
        let compressed = CompressedGuestPage {
            codec: GuestPageCompressionCodec::ZstdFrame,
            bytes: frame,
        };
        let mut decoded = [0u8; PAGE_SIZE];
        decompress_guest_page(&compressed, &mut decoded).unwrap();
        assert_eq!(decoded, page);
    }

    #[test]
    fn lz4_block_decoder_round_trips_general_guest_pages() {
        let mut page = [0u8; PAGE_SIZE];
        for (index, byte) in page.iter_mut().enumerate() {
            *byte = (index % 16) as u8;
        }
        let compressed = lz4_compress_page(&page).unwrap();
        assert!(compressed.len() < PAGE_SIZE);
        let mut decoded = [0u8; PAGE_SIZE];
        lz4_decompress_page(&compressed, &mut decoded).unwrap();
        assert_eq!(decoded, page);
    }

    #[test]
    fn lz4_and_zstd_page_backing_round_trip_and_restore_on_write() {
        let mut memory = GuestMemory::new_with_backing_budget(
            (PAGE_SIZE * 4) as u64,
            (PAGE_SIZE * 2) as u64,
        ).unwrap();
        let zeros = [0u8; PAGE_SIZE];
        let mut repeating = [0u8; PAGE_SIZE];
        for (index, byte) in repeating.iter_mut().enumerate() {
            *byte = (index % 16) as u8;
        }
        memory.map(0x4000, PAGE_SIZE, Permissions::READ_WRITE, Some(&zeros)).unwrap();
        memory.map(0x5000, PAGE_SIZE, Permissions::READ_WRITE, Some(&repeating)).unwrap();
        assert_eq!(memory.committed_bytes(), (PAGE_SIZE * 2) as u64);

        let report = memory.compress_backing_pages().unwrap();
        assert_eq!(report.pages_examined, 2);
        assert_eq!(report.zstd_pages, 0, "Tier 1 must not run Zstandard");
        assert_eq!(report.lz4_pages, 2);
        assert_eq!(report.resident_bytes_released, (PAGE_SIZE * 2) as u64);
        assert_eq!(memory.committed_bytes(), 0);
        assert_eq!(memory.compressed_backing_page_count(), 2);
        assert!(memory.compressed_backing_bytes() < (PAGE_SIZE * 2) as u64);

        let secondary = memory.recompress_idle_backing_pages_zstd(2).unwrap();
        assert_eq!(secondary.pages_examined, 2);
        assert!(secondary.pages_recompressed >= 1);
        assert!(secondary.bytes_reclaimed > 0);

        let mut read_zeros = [0u8; PAGE_SIZE];
        let mut read_repeating = [0u8; PAGE_SIZE];
        memory.read(0x4000, &mut read_zeros).unwrap();
        memory.read(0x5000, &mut read_repeating).unwrap();
        assert_eq!(read_zeros, zeros);
        assert_eq!(read_repeating, repeating);

        // Cloning remaps compressed slot identities but retains their payloads.
        let cloned = memory.clone();
        let mut cloned_bytes = [0u8; PAGE_SIZE];
        cloned.read(0x5000, &mut cloned_bytes).unwrap();
        assert_eq!(cloned_bytes, repeating);

        // A CPU write materializes only the touched page, decompressing its
        // previous bytes before applying the change.
        memory.write(0x4007, &[0xA5]).unwrap();
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.compressed_backing_page_count(), 1);
        let mut one = [0u8; 1];
        memory.read(0x4007, &mut one).unwrap();
        assert_eq!(one, [0xA5]);
        let mut preserved = [0u8; PAGE_SIZE];
        memory.read(0x4000, &mut preserved).unwrap();
        assert_eq!(preserved[0..7], [0; 7]);
        assert_eq!(preserved[7], 0xA5);
        assert_eq!(preserved[8..], [0; PAGE_SIZE - 8]);

        memory.unmap(0x5000).unwrap();
        assert_eq!(memory.compressed_backing_page_count(), 0);
        assert_eq!(memory.compressed_backing_bytes(), 0);
    }

    #[test]
    fn backing_budget_retains_cached_pages_in_its_floor() {
        let mut memory = GuestMemory::new_with_backing_budget(
            1024 * 1024,
            1024 * 1024,
        ).unwrap();
        memory.release_backing_page(GuestMemory::zero_page().unwrap());
        assert_eq!(memory.committed_bytes(), 0);
        assert_eq!(memory.cached_backing_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.pool_auxiliary_backing_bytes(), PAGE_SIZE as u64);
        let (_, applied, committed) = memory.set_backing_budget_limit(0);
        assert_eq!(committed, 0);
        assert_eq!(applied, PAGE_SIZE as u64);
        assert_eq!(memory.backing_budget_bytes(), PAGE_SIZE as u64);
    }

    #[test]
    fn compressed_shared_transfer_alias_is_restored_once_for_both_views() {
        let mut memory = GuestMemory::new_with_backing_budget(
            (PAGE_SIZE * 3) as u64,
            PAGE_SIZE as u64,
        ).unwrap();
        let source = [0x5Au8; PAGE_SIZE];
        memory.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, Some(&source)).unwrap();
        let identity = memory.region_identity(0x8000, PAGE_SIZE).unwrap();
        memory.map_transfer_memory_alias(
            0xA000, 0x8000, PAGE_SIZE, Permissions::READ_WRITE, identity,
        ).unwrap();
        let report = memory.compress_backing_pages().unwrap();
        assert_eq!(report.zstd_pages, 0);
        assert_eq!(report.lz4_pages, 1);
        assert_eq!(memory.committed_bytes(), 0);
        assert_eq!(memory.compressed_backing_page_count(), 1);

        memory.write(0xA001, &[0x33]).unwrap();
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.compressed_backing_page_count(), 0);
        let mut source_read = [0u8; PAGE_SIZE];
        let mut alias_read = [0u8; PAGE_SIZE];
        memory.read(0x8000, &mut source_read).unwrap();
        memory.read(0xA000, &mut alias_read).unwrap();
        assert_eq!(source_read[1], 0x33);
        assert_eq!(alias_read[1], 0x33);
        assert_eq!(source_read, alias_read);
    }

    #[test]
    fn remapping_same_guest_address_gets_a_new_region_identity() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        memory.map(0x5000, PAGE_SIZE, Permissions::READ_WRITE, Some(&[0x11; 4])).unwrap();
        let first = memory.region_identity(0x5000, 4).unwrap();

        memory.unmap(0x5000).unwrap();
        memory.map(0x5000, PAGE_SIZE, Permissions::READ_WRITE, Some(&[0x22; 4])).unwrap();
        let second = memory.region_identity(0x5000, 4).unwrap();

        assert_eq!(first.base, second.base);
        assert_ne!(first.generation, second.generation);

        let mut bytes = [0u8; 4];
        assert_eq!(
            memory.read_with_revision_in_region(first, 0x5000, &mut bytes),
            Err(MemoryError::StaleMappingIdentity)
        );
        let revision = memory.read_with_revision_in_region(second, 0x5000, &mut bytes).unwrap();
        assert_eq!(revision, 1);
        assert_eq!(bytes, [0x22; 4]);
        assert_eq!(
            memory.read_revision_in_region(first, 0x5000, 4),
            Err(MemoryError::StaleMappingIdentity)
        );
    }


}
