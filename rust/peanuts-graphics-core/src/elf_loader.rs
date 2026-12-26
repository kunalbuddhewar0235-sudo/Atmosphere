//! Native Rust static ELF64/AArch64 process image loader.
//! Parsing, address-space construction, permissions and rollback are Rust-owned.
use crate::guest_memory::{GuestMemory, MemoryError, Permissions};

pub const ELF_HEADER_SIZE: usize = 64;
pub const PROGRAM_HEADER_SIZE: usize = 56;
pub const MAX_PROGRAM_HEADERS: usize = 128;
pub const MAX_LOAD_SEGMENTS: usize = 16;
pub const PAGE_SIZE: u64 = 4096;
pub const MIN_IMAGE_ADDRESS: u64 = 0x10000;
pub const MAX_IMAGE_ADDRESS: u64 = 0x60000000;
pub const STACK_BASE: u64 = 0x70000000;
pub const STACK_SIZE: u64 = 1024 * 1024;
pub const MAX_IMAGE_SIZE: usize = 32 * 1024 * 1024;
pub const MAX_MAPPED_IMAGE_SIZE: u64 = 64 * 1024 * 1024;

const ET_EXEC: u16 = 2;
const EM_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_TLS: u32 = 7;
const PT_GNU_STACK: u32 = 0x6474_e551;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;
const VALID_FLAGS: u32 = PF_R | PF_W | PF_X;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ElfLoadError {
    InvalidImageSize,
    InvalidIdentification,
    UnsupportedHeader,
    InvalidProgramHeaderCount,
    ProgramHeaderTableOutOfBounds,
    UnsupportedSegmentType,
    InvalidSegmentFlagsOrSize,
    SegmentRangeOrAlignmentInvalid,
    PageRangeOverflow,
    ImageMemoryBudgetExceeded,
    OverlappingSegments,
    InvalidEntryPoint,
    StackOverlap,
    ProcessMemoryBudgetExceeded,
    Memory(MemoryError),
}

impl From<MemoryError> for ElfLoadError {
    fn from(value: MemoryError) -> Self { Self::Memory(value) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadSegment {
    pub page_base: u64,
    pub page_end: u64,
    pub virtual_address: u64,
    pub memory_size: u64,
    pub file_offset: u64,
    pub file_size: u64,
    pub flags: u32,
}

#[derive(Clone, Debug)]
pub struct LoadedElf {
    pub memory: GuestMemory,
    pub entry_point: u64,
    pub stack_pointer: u64,
    pub segment_count: usize,
    pub mapped_image_bytes: u64,
}

fn u16le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}
fn u32le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3],
    ])
}
fn u64le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3],
        bytes[offset + 4], bytes[offset + 5], bytes[offset + 6], bytes[offset + 7],
    ])
}
fn align_up(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 || !alignment.is_power_of_two() { return None; }
    value.checked_add(alignment - 1).map(|v| v & !(alignment - 1))
}
fn permission_from_flags(flags: u32) -> Permissions {
    Permissions {
        read: flags & PF_R != 0,
        write: flags & PF_W != 0,
        execute: flags & PF_X != 0,
    }
}

fn build_plan(
    image: &[u8],
    process_memory_budget: u64,
) -> Result<(Vec<LoadSegment>, u64, u64), ElfLoadError> {
    if image.len() < ELF_HEADER_SIZE || image.len() > MAX_IMAGE_SIZE {
        return Err(ElfLoadError::InvalidImageSize);
    }
    if &image[..4] != b"\x7fELF" || image[4] != 2 || image[5] != 1 || image[6] != 1 {
        return Err(ElfLoadError::InvalidIdentification);
    }
    if u16le(image, 16) != ET_EXEC
        || u16le(image, 18) != EM_AARCH64
        || u32le(image, 20) != 1
        || u16le(image, 52) as usize != ELF_HEADER_SIZE
        || u16le(image, 54) as usize != PROGRAM_HEADER_SIZE
    {
        return Err(ElfLoadError::UnsupportedHeader);
    }

    let entry = u64le(image, 24);
    let phoff = u64le(image, 32);
    let phnum = u16le(image, 56) as usize;
    if phnum == 0 || phnum > MAX_PROGRAM_HEADERS {
        return Err(ElfLoadError::InvalidProgramHeaderCount);
    }
    let ph_bytes = (phnum as u64)
        .checked_mul(PROGRAM_HEADER_SIZE as u64)
        .ok_or(ElfLoadError::ProgramHeaderTableOutOfBounds)?;
    let ph_end = phoff
        .checked_add(ph_bytes)
        .ok_or(ElfLoadError::ProgramHeaderTableOutOfBounds)?;
    if phoff < ELF_HEADER_SIZE as u64 || ph_end > image.len() as u64 {
        return Err(ElfLoadError::ProgramHeaderTableOutOfBounds);
    }

    let mut segments = Vec::new();
    segments.try_reserve_exact(MAX_LOAD_SEGMENTS)
        .map_err(|_| ElfLoadError::ImageMemoryBudgetExceeded)?;
    let mut total_mapped = 0u64;
    let mut entry_executable = false;

    for index in 0..phnum {
        let base = phoff as usize + index * PROGRAM_HEADER_SIZE;
        let kind = u32le(image, base);
        let flags = u32le(image, base + 4);
        let file_offset = u64le(image, base + 8);
        let virtual_address = u64le(image, base + 16);
        let file_size = u64le(image, base + 32);
        let memory_size = u64le(image, base + 40);
        let alignment = u64le(image, base + 48);

        if kind == PT_INTERP || kind == PT_DYNAMIC || kind == PT_TLS {
            return Err(ElfLoadError::UnsupportedSegmentType);
        }
        if kind == PT_GNU_STACK && flags & PF_X != 0 {
            return Err(ElfLoadError::UnsupportedSegmentType);
        }
        if kind != PT_LOAD { continue; }
        if segments.len() >= MAX_LOAD_SEGMENTS
            || memory_size == 0
            || file_size > memory_size
            || flags & !VALID_FLAGS != 0
            || flags & VALID_FLAGS == 0
            || (flags & PF_W != 0 && flags & PF_X != 0)
        {
            return Err(ElfLoadError::InvalidSegmentFlagsOrSize);
        }

        let file_end = file_offset.checked_add(file_size)
            .ok_or(ElfLoadError::SegmentRangeOrAlignmentInvalid)?;
        let memory_end = virtual_address.checked_add(memory_size)
            .ok_or(ElfLoadError::SegmentRangeOrAlignmentInvalid)?;
        if file_end > image.len() as u64
            || virtual_address < MIN_IMAGE_ADDRESS
            || memory_end > MAX_IMAGE_ADDRESS
            || (alignment > 1
                && (!alignment.is_power_of_two()
                    || virtual_address % alignment != file_offset % alignment))
            || virtual_address % PAGE_SIZE != file_offset % PAGE_SIZE
        {
            return Err(ElfLoadError::SegmentRangeOrAlignmentInvalid);
        }

        let page_base = virtual_address & !(PAGE_SIZE - 1);
        let page_end = align_up(memory_end, PAGE_SIZE)
            .ok_or(ElfLoadError::PageRangeOverflow)?;
        if page_end <= page_base { return Err(ElfLoadError::PageRangeOverflow); }
        let span = page_end - page_base;
        total_mapped = total_mapped.checked_add(span)
            .ok_or(ElfLoadError::ImageMemoryBudgetExceeded)?;
        if total_mapped > MAX_MAPPED_IMAGE_SIZE {
            return Err(ElfLoadError::ImageMemoryBudgetExceeded);
        }
        if segments.iter().any(|prior: &LoadSegment| {
            page_base < prior.page_end && prior.page_base < page_end
        }) {
            return Err(ElfLoadError::OverlappingSegments);
        }
        if flags & PF_X != 0 && entry >= virtual_address && entry < memory_end {
            entry_executable = true;
        }
        segments.push(LoadSegment {
            page_base, page_end, virtual_address, memory_size,
            file_offset, file_size, flags,
        });
    }

    if segments.is_empty() || !entry_executable || entry & 3 != 0 {
        return Err(ElfLoadError::InvalidEntryPoint);
    }
    let stack_end = STACK_BASE.checked_add(STACK_SIZE)
        .ok_or(ElfLoadError::StackOverlap)?;
    if segments.iter().any(|segment| {
        segment.page_base < stack_end && STACK_BASE < segment.page_end
    }) {
        return Err(ElfLoadError::StackOverlap);
    }
    let required = total_mapped.checked_add(STACK_SIZE)
        .ok_or(ElfLoadError::ProcessMemoryBudgetExceeded)?;
    if required > process_memory_budget {
        return Err(ElfLoadError::ProcessMemoryBudgetExceeded);
    }
    Ok((segments, entry, total_mapped))
}

/// Fully constructs a fresh guest address space and returns it only after every
/// image and stack mapping has succeeded. No native bridge or C++ loader exists.
pub fn load_static_elf64_aarch64(
    image: &[u8],
    process_memory_budget: u64,
) -> Result<LoadedElf, ElfLoadError> {
    let (segments, entry_point, mapped_image_bytes) =
        build_plan(image, process_memory_budget)?;
    let mut memory = GuestMemory::new(process_memory_budget)?;
    for segment in &segments {
        let span_u64 = segment.page_end - segment.page_base;
        let span = usize::try_from(span_u64)
            .map_err(|_| ElfLoadError::ImageMemoryBudgetExceeded)?;
        let destination_offset = usize::try_from(segment.virtual_address - segment.page_base)
            .map_err(|_| ElfLoadError::SegmentRangeOrAlignmentInvalid)?;
        let source_start = usize::try_from(segment.file_offset)
            .map_err(|_| ElfLoadError::SegmentRangeOrAlignmentInvalid)?;
        let file_size = usize::try_from(segment.file_size)
            .map_err(|_| ElfLoadError::SegmentRangeOrAlignmentInvalid)?;
        let source_end = source_start.checked_add(file_size)
            .ok_or(ElfLoadError::SegmentRangeOrAlignmentInvalid)?;
        let destination_end = destination_offset.checked_add(file_size)
            .ok_or(ElfLoadError::SegmentRangeOrAlignmentInvalid)?;
        if source_end > image.len() || destination_end > span {
            return Err(ElfLoadError::SegmentRangeOrAlignmentInvalid);
        }
        let source = if file_size == 0 {
            None
        } else {
            Some(&image[source_start..source_end])
        };
        memory.map_with_data(
            segment.page_base,
            span,
            permission_from_flags(segment.flags),
            destination_offset,
            source,
        )?;
    }
    memory.map(
        STACK_BASE,
        usize::try_from(STACK_SIZE).map_err(|_| ElfLoadError::ProcessMemoryBudgetExceeded)?,
        Permissions::READ_WRITE,
        None,
    )?;
    Ok(LoadedElf {
        memory,
        entry_point,
        stack_pointer: (STACK_BASE + STACK_SIZE) & !15,
        segment_count: segments.len(),
        mapped_image_bytes,
    })
}


/// Stable C ABI for the Rust-owned static ELF64/AArch64 load planner.
pub const STATIC_ELF_PLAN_ABI_VERSION: u32 = 1;
pub const STATIC_ELF_PLAN_OK: i32 = 0;
pub const STATIC_ELF_PLAN_INVALID_ARGUMENT: i32 = -1;
pub const STATIC_ELF_PLAN_INVALID_IMAGE: i32 = -2;
pub const STATIC_ELF_PLAN_SEGMENT_CAPACITY_TOO_SMALL: i32 = -3;
pub const STATIC_ELF_PLAN_CAPACITY_EXCEEDED: i32 = -4;
pub const STATIC_ELF_PLAN_INVALID_IMAGE_SIZE: i32 = -5;
pub const STATIC_ELF_PLAN_INVALID_IDENTIFICATION: i32 = -6;
pub const STATIC_ELF_PLAN_UNSUPPORTED_HEADER: i32 = -7;
pub const STATIC_ELF_PLAN_INVALID_PROGRAM_HEADER_COUNT: i32 = -8;
pub const STATIC_ELF_PLAN_PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS: i32 = -9;
pub const STATIC_ELF_PLAN_UNSUPPORTED_SEGMENT_TYPE: i32 = -10;
pub const STATIC_ELF_PLAN_INVALID_SEGMENT_FLAGS_OR_SIZE: i32 = -11;
pub const STATIC_ELF_PLAN_SEGMENT_RANGE_OR_ALIGNMENT_INVALID: i32 = -12;
pub const STATIC_ELF_PLAN_PAGE_RANGE_OVERFLOW: i32 = -13;
pub const STATIC_ELF_PLAN_IMAGE_MEMORY_BUDGET_EXCEEDED: i32 = -14;
pub const STATIC_ELF_PLAN_OVERLAPPING_SEGMENTS: i32 = -15;
pub const STATIC_ELF_PLAN_INVALID_ENTRY_POINT: i32 = -16;
pub const STATIC_ELF_PLAN_STACK_OVERLAP: i32 = -17;
pub const STATIC_ELF_PLAN_PROCESS_MEMORY_BUDGET_EXCEEDED: i32 = -18;
pub const STATIC_ELF_PLAN_INTERNAL_MEMORY_ERROR: i32 = -19;

fn static_elf_plan_error_status(error: ElfLoadError) -> i32 {
    match error {
        ElfLoadError::InvalidImageSize => STATIC_ELF_PLAN_INVALID_IMAGE_SIZE,
        ElfLoadError::InvalidIdentification => STATIC_ELF_PLAN_INVALID_IDENTIFICATION,
        ElfLoadError::UnsupportedHeader => STATIC_ELF_PLAN_UNSUPPORTED_HEADER,
        ElfLoadError::InvalidProgramHeaderCount => STATIC_ELF_PLAN_INVALID_PROGRAM_HEADER_COUNT,
        ElfLoadError::ProgramHeaderTableOutOfBounds => STATIC_ELF_PLAN_PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS,
        ElfLoadError::UnsupportedSegmentType => STATIC_ELF_PLAN_UNSUPPORTED_SEGMENT_TYPE,
        ElfLoadError::InvalidSegmentFlagsOrSize => STATIC_ELF_PLAN_INVALID_SEGMENT_FLAGS_OR_SIZE,
        ElfLoadError::SegmentRangeOrAlignmentInvalid => STATIC_ELF_PLAN_SEGMENT_RANGE_OR_ALIGNMENT_INVALID,
        ElfLoadError::PageRangeOverflow => STATIC_ELF_PLAN_PAGE_RANGE_OVERFLOW,
        ElfLoadError::ImageMemoryBudgetExceeded => STATIC_ELF_PLAN_IMAGE_MEMORY_BUDGET_EXCEEDED,
        ElfLoadError::OverlappingSegments => STATIC_ELF_PLAN_OVERLAPPING_SEGMENTS,
        ElfLoadError::InvalidEntryPoint => STATIC_ELF_PLAN_INVALID_ENTRY_POINT,
        ElfLoadError::StackOverlap => STATIC_ELF_PLAN_STACK_OVERLAP,
        ElfLoadError::ProcessMemoryBudgetExceeded => STATIC_ELF_PLAN_PROCESS_MEMORY_BUDGET_EXCEEDED,
        ElfLoadError::Memory(_) => STATIC_ELF_PLAN_INTERNAL_MEMORY_ERROR,
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StaticElfLoadPlanFfi {
    pub abi_version: u32,
    pub segment_count: u32,
    pub entry_point: u64,
    pub stack_base: u64,
    pub stack_size: u64,
    pub stack_pointer: u64,
    pub mapped_image_bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StaticElfLoadSegmentFfi {
    pub page_base: u64,
    pub page_end: u64,
    pub virtual_address: u64,
    pub memory_size: u64,
    pub file_offset: u64,
    pub file_size: u64,
    pub flags: u32,
    pub reserved: u32,
}

/// Validate an ELF image and return its complete PT_LOAD mapping plan.
///
/// The caller owns the input image for this synchronous call. The function
/// does not retain pointers or map memory. Both output buffers are written only
/// after the entire image and output capacity have been validated. The
/// segments pointer must reference segment_capacity writable, aligned
/// descriptors when capacity is nonzero.
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_elf64_aarch64_plan(
    image: *const u8,
    image_size: usize,
    process_memory_budget: u64,
    summary: *mut StaticElfLoadPlanFfi,
    segments: *mut StaticElfLoadSegmentFfi,
    segment_capacity: usize,
) -> i32 {
    if image.is_null() || summary.is_null() {
        return STATIC_ELF_PLAN_INVALID_ARGUMENT;
    }
    // Check the length before from_raw_parts: Rust slices cannot exceed
    // isize::MAX, and this loader's format budget is much smaller.
    if image_size > MAX_IMAGE_SIZE {
        return STATIC_ELF_PLAN_INVALID_IMAGE_SIZE;
    }
    if segment_capacity > MAX_LOAD_SEGMENTS {
        return STATIC_ELF_PLAN_CAPACITY_EXCEEDED;
    }
    if segment_capacity != 0 && segments.is_null() {
        return STATIC_ELF_PLAN_INVALID_ARGUMENT;
    }

    // SAFETY: the caller promises that image points to image_size readable bytes.
    let image = unsafe { core::slice::from_raw_parts(image, image_size) };
    let (planned_segments, entry_point, mapped_image_bytes) =
        match build_plan(image, process_memory_budget) {
            Ok(plan) => plan,
            Err(error) => return static_elf_plan_error_status(error),
        };

    if planned_segments.len() > segment_capacity {
        return STATIC_ELF_PLAN_SEGMENT_CAPACITY_TOO_SMALL;
    }

    let output = StaticElfLoadPlanFfi {
        abi_version: STATIC_ELF_PLAN_ABI_VERSION,
        segment_count: planned_segments.len() as u32,
        entry_point,
        stack_base: STACK_BASE,
        stack_size: STACK_SIZE,
        stack_pointer: (STACK_BASE + STACK_SIZE) & !15,
        mapped_image_bytes,
    };
    for (index, segment) in planned_segments.iter().enumerate() {
        let descriptor = StaticElfLoadSegmentFfi {
            page_base: segment.page_base,
            page_end: segment.page_end,
            virtual_address: segment.virtual_address,
            memory_size: segment.memory_size,
            file_offset: segment.file_offset,
            file_size: segment.file_size,
            flags: segment.flags,
            reserved: 0,
        };
        // SAFETY: capacity was checked and the caller supplied an aligned,
        // writable descriptor array with enough slots.
        unsafe { segments.add(index).write(descriptor) };
    }
    // SAFETY: summary was checked non-null and the caller supplied a writable,
    // properly aligned output descriptor.
    unsafe { summary.write(output) };
    STATIC_ELF_PLAN_OK
}

/// Fixed C ABI/layout guard shared by the Android native loader adapter.
pub fn abi_self_check() -> bool {
    core::mem::size_of::<StaticElfLoadPlanFfi>() == 48
        && core::mem::size_of::<StaticElfLoadSegmentFfi>() == 56
        && STACK_BASE.is_multiple_of(PAGE_SIZE)
        && STACK_SIZE.is_multiple_of(PAGE_SIZE)
        && MAX_LOAD_SEGMENTS == 16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    fn fixture() -> Vec<u8> {
        let mut elf = vec![0u8; 0x1008];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2; elf[5] = 1; elf[6] = 1;
        put16(&mut elf, 16, ET_EXEC);
        put16(&mut elf, 18, EM_AARCH64);
        put32(&mut elf, 20, 1);
        put64(&mut elf, 24, 0x10000);
        put64(&mut elf, 32, 64);
        put16(&mut elf, 52, 64);
        put16(&mut elf, 54, 56);
        put16(&mut elf, 56, 1);
        put32(&mut elf, 64, PT_LOAD);
        put32(&mut elf, 68, PF_R | PF_X);
        put64(&mut elf, 72, 0x1000);
        put64(&mut elf, 80, 0x10000);
        put64(&mut elf, 96, 8);
        put64(&mut elf, 104, 0x1000);
        put64(&mut elf, 112, 0x1000);
        put32(&mut elf, 0x1000, 0xd2800540);
        put32(&mut elf, 0x1004, 0xd4000001);
        elf
    }

    #[test]
    fn loads_executable_segment_and_zero_fills_bss_and_stack() {
        let loaded = load_static_elf64_aarch64(&fixture(), 4 * 1024 * 1024).unwrap();
        assert_eq!(loaded.entry_point, 0x10000);
        assert_eq!(loaded.stack_pointer, 0x70100000);
        assert_eq!(loaded.segment_count, 1);
        assert_eq!(loaded.mapped_image_bytes, 4096);
        assert_eq!(loaded.memory.region_count(), 2);
        assert_eq!(loaded.memory.mapped_bytes(), 4096 + STACK_SIZE);
        assert_eq!(loaded.memory.fetch_u32(0x10000).unwrap(), 0xd2800540);
        assert_eq!(loaded.memory.fetch_u32(0x10004).unwrap(), 0xd4000001);
        assert_eq!(loaded.memory.read_u64(0x10008).unwrap(), 0);
        assert_eq!(loaded.memory.fetch_u32(0x70100000 - 4), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn rejects_bad_ident_header_and_program_table() {
        let mut elf = fixture();
        elf[0] = 0;
        assert_eq!(load_static_elf64_aarch64(&elf, 4 * 1024 * 1024).unwrap_err(), ElfLoadError::InvalidIdentification);
        elf = fixture();
        put16(&mut elf, 16, 3);
        assert_eq!(load_static_elf64_aarch64(&elf, 4 * 1024 * 1024).unwrap_err(), ElfLoadError::UnsupportedHeader);
        elf = fixture();
        put64(&mut elf, 32, u64::MAX - 8);
        assert_eq!(load_static_elf64_aarch64(&elf, 4 * 1024 * 1024).unwrap_err(), ElfLoadError::ProgramHeaderTableOutOfBounds);
    }

    #[test]
    fn rejects_writable_executable_or_overlapping_segments() {
        let mut elf = fixture();
        put32(&mut elf, 68, PF_R | PF_W | PF_X);
        assert_eq!(load_static_elf64_aarch64(&elf, 4 * 1024 * 1024).unwrap_err(), ElfLoadError::InvalidSegmentFlagsOrSize);
        elf = fixture();
        elf.resize(0x2004, 0);
        put16(&mut elf, 56, 2);
        put32(&mut elf, 120, PT_LOAD);
        put32(&mut elf, 124, PF_R);
        put64(&mut elf, 128, 0x1800);
        put64(&mut elf, 136, 0x10800);
        put64(&mut elf, 152, 4);
        put64(&mut elf, 160, 0x1000);
        put64(&mut elf, 168, 0x1000);
        assert_eq!(load_static_elf64_aarch64(&elf, 8 * 1024 * 1024).unwrap_err(), ElfLoadError::OverlappingSegments);
    }

    #[test]
    fn rejects_filesystem_ranges_and_low_memory_budgets() {
        let mut elf = fixture();
        put64(&mut elf, 72, u64::MAX - 4);
        assert_eq!(load_static_elf64_aarch64(&elf, 4 * 1024 * 1024).unwrap_err(), ElfLoadError::SegmentRangeOrAlignmentInvalid);
        assert_eq!(load_static_elf64_aarch64(&fixture(), 1024 * 1024).unwrap_err(), ElfLoadError::ProcessMemoryBudgetExceeded);
    }
    #[test]
    fn ffi_planner_preserves_specific_input_rejection_reasons() {
        assert_eq!(static_elf_plan_error_status(ElfLoadError::UnsupportedHeader), STATIC_ELF_PLAN_UNSUPPORTED_HEADER);
        assert_eq!(static_elf_plan_error_status(ElfLoadError::UnsupportedSegmentType), STATIC_ELF_PLAN_UNSUPPORTED_SEGMENT_TYPE);
        assert_eq!(static_elf_plan_error_status(ElfLoadError::ProcessMemoryBudgetExceeded), STATIC_ELF_PLAN_PROCESS_MEMORY_BUDGET_EXCEEDED);
    }

    #[test]
    fn ffi_plan_is_atomic_and_returns_the_rust_validated_load_segments() {
        let image = fixture();
        let mut summary = StaticElfLoadPlanFfi {
            abi_version: 77,
            segment_count: 88,
            entry_point: 99,
            stack_base: 111,
            stack_size: 222,
            stack_pointer: 333,
            mapped_image_bytes: 444,
        };
        let mut output = [StaticElfLoadSegmentFfi::default(); MAX_LOAD_SEGMENTS];
        let status = unsafe {
            peanuts_elf64_aarch64_plan(
                image.as_ptr(),
                image.len(),
                4 * 1024 * 1024,
                &mut summary,
                output.as_mut_ptr(),
                output.len(),
            )
        };
        assert_eq!(status, STATIC_ELF_PLAN_OK);
        assert_eq!(summary.abi_version, STATIC_ELF_PLAN_ABI_VERSION);
        assert_eq!(summary.segment_count, 1);
        assert_eq!(summary.entry_point, 0x10000);
        assert_eq!(summary.stack_base, STACK_BASE);
        assert_eq!(summary.stack_size, STACK_SIZE);
        assert_eq!(summary.stack_pointer, STACK_BASE + STACK_SIZE);
        assert_eq!(summary.mapped_image_bytes, PAGE_SIZE as u64);
        assert_eq!(
            output[0],
            StaticElfLoadSegmentFfi {
                page_base: 0x10000,
                page_end: 0x11000,
                virtual_address: 0x10000,
                memory_size: 0x1000,
                file_offset: 0x1000,
                file_size: 8,
                flags: PF_R | PF_X,
                reserved: 0,
            }
        );

        // An undersized output must leave both caller-owned buffers untouched.
        summary.entry_point = 0xfeed;
        let untouched_summary = summary;
        let original_segment = output[0];
        let status = unsafe {
            peanuts_elf64_aarch64_plan(
                image.as_ptr(),
                image.len(),
                4 * 1024 * 1024,
                &mut summary,
                output.as_mut_ptr(),
                0,
            )
        };
        assert_eq!(status, STATIC_ELF_PLAN_SEGMENT_CAPACITY_TOO_SMALL);
        assert_eq!(summary, untouched_summary);
        assert_eq!(output[0], original_segment);
    }

    #[test]
    fn ffi_plan_rejects_invalid_images_and_invalid_pointer_contracts() {
        let image = fixture();
        let mut summary = StaticElfLoadPlanFfi::default();
        let mut output = [StaticElfLoadSegmentFfi::default(); MAX_LOAD_SEGMENTS];
        let mut invalid = image.clone();
        invalid[0] = 0;
        assert_eq!(
            unsafe {
                peanuts_elf64_aarch64_plan(
                    invalid.as_ptr(),
                    invalid.len(),
                    4 * 1024 * 1024,
                    &mut summary,
                    output.as_mut_ptr(),
                    output.len(),
                )
            },
            STATIC_ELF_PLAN_INVALID_IDENTIFICATION
        );
        let mut dynamic = image.clone();
        put16(&mut dynamic, 16, 3);
        assert_eq!(
            unsafe {
                peanuts_elf64_aarch64_plan(
                    dynamic.as_ptr(),
                    dynamic.len(),
                    4 * 1024 * 1024,
                    &mut summary,
                    output.as_mut_ptr(),
                    output.len(),
                )
            },
            STATIC_ELF_PLAN_UNSUPPORTED_HEADER
        );
        assert_eq!(
            unsafe {
                peanuts_elf64_aarch64_plan(
                    core::ptr::null(),
                    image.len(),
                    4 * 1024 * 1024,
                    &mut summary,
                    output.as_mut_ptr(),
                    output.len(),
                )
            },
            STATIC_ELF_PLAN_INVALID_ARGUMENT
        );

        // Reject an impossible caller length before any raw slice is formed.
        assert_eq!(
            unsafe {
                peanuts_elf64_aarch64_plan(
                    image.as_ptr(),
                    usize::MAX,
                    4 * 1024 * 1024,
                    &mut summary,
                    output.as_mut_ptr(),
                    output.len(),
                )
            },
            STATIC_ELF_PLAN_INVALID_IMAGE_SIZE
        );
        assert_eq!(
            unsafe {
                peanuts_elf64_aarch64_plan(
                    image.as_ptr(),
                    image.len(),
                    4 * 1024 * 1024,
                    &mut summary,
                    output.as_mut_ptr(),
                    MAX_LOAD_SEGMENTS + 1,
                )
            },
            STATIC_ELF_PLAN_CAPACITY_EXCEEDED
        );
    }

}
