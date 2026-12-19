//! Bounded Rust validator and load-plan builder for static ELF64/AArch64 ET_EXEC.
use core::{mem, ptr};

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

pub const OK: i32 = 0;
pub const INVALID_INPUT: i32 = 1;
pub const INVALID_IMAGE_SIZE: i32 = 2;
pub const INVALID_IDENT: i32 = 3;
pub const UNSUPPORTED_HEADER: i32 = 4;
pub const INVALID_PROGRAM_HEADER_COUNT: i32 = 5;
pub const PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS: i32 = 6;
pub const UNSUPPORTED_SEGMENT_TYPE: i32 = 7;
pub const INVALID_SEGMENT_FLAGS_OR_SIZE: i32 = 8;
pub const SEGMENT_RANGE_OR_ALIGNMENT_INVALID: i32 = 9;
pub const PAGE_RANGE_OVERFLOW: i32 = 10;
pub const IMAGE_MEMORY_BUDGET_EXCEEDED: i32 = 11;
pub const OVERLAPPING_SEGMENTS: i32 = 12;
pub const INVALID_ENTRY_POINT: i32 = 13;
pub const STACK_OVERLAP: i32 = 14;
pub const PROCESS_MEMORY_BUDGET_EXCEEDED: i32 = 15;
pub const ALLOCATION_FAILURE: i32 = 16;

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

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ElfLoadSegmentFfi {
    pub page_base: u64,
    pub page_end: u64,
    pub virtual_address: u64,
    pub memory_size: u64,
    pub file_offset: u64,
    pub file_size: u64,
    pub flags: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ElfLoadPlanFfi {
    pub error: i32,
    pub segment_index: u32,
    pub entry_point: u64,
    pub mapped_image_bytes: u64,
    pub segment_count: u32,
    pub reserved: u32,
    pub stack_base: u64,
    pub stack_size: u64,
}

fn u16le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}
fn u32le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}
fn u64le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3],
        bytes[offset + 4], bytes[offset + 5], bytes[offset + 6], bytes[offset + 7],
    ])
}
fn align_up(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return None;
    }
    value.checked_add(alignment - 1).map(|v| v & !(alignment - 1))
}
fn error(code: i32, index: u32) -> Result<(), (i32, u32)> {
    Err((code, index))
}

fn build_plan(
    image: &[u8],
    process_memory_budget: u64,
) -> Result<(Vec<ElfLoadSegmentFfi>, u64, u64), (i32, u32)> {
    if image.len() < ELF_HEADER_SIZE || image.len() > MAX_IMAGE_SIZE {
        return error(INVALID_IMAGE_SIZE, 0);
    }
    if &image[..4] != b"\x7fELF" || image[4] != 2 || image[5] != 1 || image[6] != 1 {
        return error(INVALID_IDENT, 0);
    }
    if u16le(image, 16) != ET_EXEC
        || u16le(image, 18) != EM_AARCH64
        || u32le(image, 20) != 1
        || u16le(image, 52) as usize != ELF_HEADER_SIZE
        || u16le(image, 54) as usize != PROGRAM_HEADER_SIZE
    {
        return error(UNSUPPORTED_HEADER, 0);
    }

    let entry = u64le(image, 24);
    let phoff = u64le(image, 32);
    let phnum = u16le(image, 56) as usize;
    if phnum == 0 || phnum > MAX_PROGRAM_HEADERS {
        return error(INVALID_PROGRAM_HEADER_COUNT, 0);
    }
    let ph_bytes = (phnum as u64)
        .checked_mul(PROGRAM_HEADER_SIZE as u64)
        .ok_or((PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS, 0))?;
    let ph_end = phoff
        .checked_add(ph_bytes)
        .ok_or((PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS, 0))?;
    if phoff < ELF_HEADER_SIZE as u64 || ph_end > image.len() as u64 {
        return error(PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS, 0);
    }

    let mut segments = Vec::new();
    segments
        .try_reserve_exact(MAX_LOAD_SEGMENTS)
        .map_err(|_| (ALLOCATION_FAILURE, 0))?;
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
            return error(UNSUPPORTED_SEGMENT_TYPE, index as u32);
        }
        if kind == PT_GNU_STACK && flags & PF_X != 0 {
            return error(UNSUPPORTED_SEGMENT_TYPE, index as u32);
        }
        if kind != PT_LOAD {
            continue;
        }
        if segments.len() >= MAX_LOAD_SEGMENTS
            || memory_size == 0
            || file_size > memory_size
            || flags & !VALID_FLAGS != 0
            || flags & VALID_FLAGS == 0
            || (flags & PF_W != 0 && flags & PF_X != 0)
        {
            return error(INVALID_SEGMENT_FLAGS_OR_SIZE, index as u32);
        }

        let file_end = file_offset
            .checked_add(file_size)
            .ok_or((SEGMENT_RANGE_OR_ALIGNMENT_INVALID, index as u32))?;
        let memory_end = virtual_address
            .checked_add(memory_size)
            .ok_or((SEGMENT_RANGE_OR_ALIGNMENT_INVALID, index as u32))?;
        if file_end > image.len() as u64
            || virtual_address < MIN_IMAGE_ADDRESS
            || memory_end > MAX_IMAGE_ADDRESS
            || (alignment > 1
                && (!alignment.is_power_of_two()
                    || virtual_address % alignment != file_offset % alignment))
            || virtual_address % PAGE_SIZE != file_offset % PAGE_SIZE
        {
            return error(SEGMENT_RANGE_OR_ALIGNMENT_INVALID, index as u32);
        }

        let page_base = virtual_address & !(PAGE_SIZE - 1);
        let page_end = align_up(memory_end, PAGE_SIZE)
            .ok_or((PAGE_RANGE_OVERFLOW, index as u32))?;
        if page_end <= page_base {
            return error(PAGE_RANGE_OVERFLOW, index as u32);
        }
        let span = page_end - page_base;
        total_mapped = total_mapped
            .checked_add(span)
            .ok_or((IMAGE_MEMORY_BUDGET_EXCEEDED, index as u32))?;
        if total_mapped > MAX_MAPPED_IMAGE_SIZE {
            return error(IMAGE_MEMORY_BUDGET_EXCEEDED, index as u32);
        }

        for prior in &segments {
            if page_base < prior.page_end && prior.page_base < page_end {
                return error(OVERLAPPING_SEGMENTS, index as u32);
            }
        }
        if flags & PF_X != 0 && entry >= virtual_address && entry < memory_end {
            entry_executable = true;
        }
        segments.push(ElfLoadSegmentFfi {
            page_base,
            page_end,
            virtual_address,
            memory_size,
            file_offset,
            file_size,
            flags,
            reserved: 0,
        });
    }

    if segments.is_empty() || !entry_executable || entry & 3 != 0 {
        return error(INVALID_ENTRY_POINT, 0);
    }
    let stack_end = STACK_BASE + STACK_SIZE;
    for (index, segment) in segments.iter().enumerate() {
        if segment.page_base < stack_end && STACK_BASE < segment.page_end {
            return error(STACK_OVERLAP, index as u32);
        }
    }
    let required = total_mapped
        .checked_add(STACK_SIZE)
        .ok_or((PROCESS_MEMORY_BUDGET_EXCEEDED, 0))?;
    if required > process_memory_budget {
        return error(PROCESS_MEMORY_BUDGET_EXCEEDED, 0);
    }
    Ok((segments, entry, total_mapped))
}

/// Build a validated static ELF load plan without modifying guest memory.
/// Safety: pointers must reference their declared spans, and the input and output spans must not overlap.
#[no_mangle]
pub unsafe extern "C" fn peanuts_elf64_aarch64_build_load_plan(
    image: *const u8,
    image_size: usize,
    process_memory_budget: u64,
    segments: *mut ElfLoadSegmentFfi,
    segment_capacity: usize,
    result: *mut ElfLoadPlanFfi,
) -> i32 {
    if result.is_null() {
        return INVALID_INPUT;
    }
    unsafe {
        ptr::write(
            result,
            ElfLoadPlanFfi {
                error: INVALID_INPUT,
                ..Default::default()
            },
        );
    }
    if image.is_null() || segments.is_null() || segment_capacity < MAX_LOAD_SEGMENTS {
        return INVALID_INPUT;
    }
    if image_size < ELF_HEADER_SIZE || image_size > MAX_IMAGE_SIZE {
        unsafe {
            ptr::write(result, ElfLoadPlanFfi {
                error: INVALID_IMAGE_SIZE,
                ..Default::default()
            });
        }
        return INVALID_IMAGE_SIZE;
    }

    let bytes = unsafe { core::slice::from_raw_parts(image, image_size) };
    match build_plan(bytes, process_memory_budget) {
        Ok((plan, entry_point, mapped_image_bytes)) => {
            for (index, segment) in plan.iter().enumerate() {
                unsafe {
                    ptr::write(segments.add(index), *segment);
                }
            }
            unsafe {
                ptr::write(
                    result,
                    ElfLoadPlanFfi {
                        error: OK,
                        segment_index: 0,
                        entry_point,
                        mapped_image_bytes,
                        segment_count: plan.len() as u32,
                        reserved: 0,
                        stack_base: STACK_BASE,
                        stack_size: STACK_SIZE,
                    },
                );
            }
            OK
        }
        Err((code, segment_index)) => {
            unsafe {
                ptr::write(
                    result,
                    ElfLoadPlanFfi {
                        error: code,
                        segment_index,
                        ..Default::default()
                    },
                );
            }
            code
        }
    }
}

pub fn abi_self_check() -> bool {
    mem::size_of::<usize>() == 8
        && mem::size_of::<ElfLoadSegmentFfi>() == 56
        && mem::size_of::<ElfLoadPlanFfi>() == 48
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
    fn builds_valid_static_aarch64_plan() {
        let elf = fixture();
        let (segments, entry, mapped) = build_plan(&elf, 4 * 1024 * 1024).unwrap();
        assert_eq!(entry, 0x10000);
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].page_base, 0x10000);
        assert_eq!(segments[0].page_end, 0x11000);
        assert_eq!(mapped, 4096);
        assert_eq!(segments[0].flags, PF_R | PF_X);
    }

    #[test]
    fn rejects_bad_ident_header_and_program_table() {
        let mut elf = fixture();
        elf[0] = 0;
        assert_eq!(build_plan(&elf, 4 * 1024 * 1024), Err((INVALID_IDENT, 0)));
        elf = fixture();
        put16(&mut elf, 16, 3);
        assert_eq!(build_plan(&elf, 4 * 1024 * 1024), Err((UNSUPPORTED_HEADER, 0)));
        elf = fixture();
        put64(&mut elf, 32, u64::MAX - 8);
        assert_eq!(
            build_plan(&elf, 4 * 1024 * 1024),
            Err((PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS, 0))
        );
    }

    #[test]
    fn rejects_unhandled_segments_and_permissions() {
        let mut elf = fixture();
        put32(&mut elf, 64, PT_INTERP);
        assert_eq!(build_plan(&elf, 4 * 1024 * 1024), Err((UNSUPPORTED_SEGMENT_TYPE, 0)));
        elf = fixture();
        put32(&mut elf, 68, PF_R | PF_W | PF_X);
        assert_eq!(build_plan(&elf, 4 * 1024 * 1024), Err((INVALID_SEGMENT_FLAGS_OR_SIZE, 0)));
    }

    #[test]
    fn rejects_file_range_and_budget_violations() {
        let mut elf = fixture();
        put64(&mut elf, 72, u64::MAX - 4);
        assert_eq!(
            build_plan(&elf, 4 * 1024 * 1024),
            Err((SEGMENT_RANGE_OR_ALIGNMENT_INVALID, 0))
        );
        elf = fixture();
        assert_eq!(
            build_plan(&elf, 1024 * 1024),
            Err((PROCESS_MEMORY_BUDGET_EXCEEDED, 0))
        );
    }

    #[test]
    fn rejects_non_executable_or_unaligned_entry_points() {
        let mut elf = fixture();
        put64(&mut elf, 24, 0x12000);
        assert_eq!(build_plan(&elf, 4 * 1024 * 1024), Err((INVALID_ENTRY_POINT, 0)));
        elf = fixture();
        put64(&mut elf, 24, 0x10002);
        assert_eq!(build_plan(&elf, 4 * 1024 * 1024), Err((INVALID_ENTRY_POINT, 0)));
    }

    #[test]
    fn rejects_stack_collision() {
        let mut elf = fixture();
        put64(&mut elf, 80, STACK_BASE);
        put64(&mut elf, 72, STACK_BASE);
        put64(&mut elf, 96, 8);
        put64(&mut elf, 104, 0x1000);
        put64(&mut elf, 112, 0x1000);
        put64(&mut elf, 24, STACK_BASE);
        assert_eq!(build_plan(&elf, 4 * 1024 * 1024), Err((STACK_OVERLAP, 0)));
    }
}
