//! Rust-owned static ELF execution diagnostic.
//! The diagnostic stop is SVC #0 only; this is not a Horizon ABI or a game launcher.

use crate::a64_cpu::{A64Cpu, CpuExit, CpuFault};
use crate::elf_loader::{load_static_elf64_aarch64, ElfLoadError};

pub const ABI_VERSION: u32 = 1;
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_CYCLES: u32 = 1_000;
pub const MAX_INSTRUCTIONS: u64 = 1_000_000;
pub const DEFAULT_MEMORY_BUDGET: u64 = 64 * 1024 * 1024;
pub const MAX_MEMORY_BUDGET: u64 = 4 * 1024 * 1024 * 1024;

pub const STATUS_OK: i32 = 0;
pub const STATUS_INVALID_ARGUMENT: i32 = -1;
pub const STATUS_LOAD_FAILED: i32 = -2;
pub const STATUS_CPU_FAULT: i32 = -3;
pub const STATUS_UNEXPECTED_EXIT: i32 = -4;
pub const STATUS_INSTRUCTION_BUDGET: i32 = -5;
pub const STATUS_NONDETERMINISTIC: i32 = -6;

pub const EXIT_NONE: u32 = 0;
pub const EXIT_SVC: u32 = 1;
pub const EXIT_BUDGET: u32 = 2;
pub const EXIT_HALTED: u32 = 3;
pub const EXIT_FAULT: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RustGuestElfRunReport {
    pub abi_version: u32,
    pub status: i32,
    pub exit_kind: u32,
    pub svc_immediate: u32,
    pub segment_count: u32,
    pub cycles_requested: u32,
    pub cycles_completed: u32,
    pub error_code: u32,
    pub entry_point: u64,
    pub stack_pointer: u64,
    pub mapped_image_bytes: u64,
    pub first_guest_result_x0: u64,
    pub last_guest_result_x0: u64,
    pub guest_pc: u64,
    pub executed_instructions: u64,
}

impl Default for RustGuestElfRunReport {
    fn default() -> Self {
        Self {
            abi_version: ABI_VERSION,
            status: STATUS_INVALID_ARGUMENT,
            exit_kind: EXIT_NONE,
            svc_immediate: u32::MAX,
            segment_count: 0,
            cycles_requested: 0,
            cycles_completed: 0,
            error_code: 0,
            entry_point: 0,
            stack_pointer: 0,
            mapped_image_bytes: 0,
            first_guest_result_x0: 0,
            last_guest_result_x0: 0,
            guest_pc: 0,
            executed_instructions: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OneRun {
    status: i32,
    /// True only after the ELF loader returned a complete guest address space.
    /// A rejected image did not start a cycle and must not inflate the counter.
    loaded: bool,
    exit_kind: u32,
    svc_immediate: u32,
    error_code: u32,
    entry_point: u64,
    stack_pointer: u64,
    mapped_image_bytes: u64,
    result_x0: u64,
    guest_pc: u64,
    executed_instructions: u64,
    segment_count: u32,
}

fn elf_error_code(error: &ElfLoadError) -> u32 {
    match error {
        ElfLoadError::InvalidImageSize => 1,
        ElfLoadError::InvalidIdentification => 2,
        ElfLoadError::UnsupportedHeader => 3,
        ElfLoadError::InvalidProgramHeaderCount => 4,
        ElfLoadError::ProgramHeaderTableOutOfBounds => 5,
        ElfLoadError::UnsupportedSegmentType => 6,
        ElfLoadError::InvalidSegmentFlagsOrSize => 7,
        ElfLoadError::SegmentRangeOrAlignmentInvalid => 8,
        ElfLoadError::PageRangeOverflow => 9,
        ElfLoadError::ImageMemoryBudgetExceeded => 10,
        ElfLoadError::OverlappingSegments => 11,
        ElfLoadError::InvalidEntryPoint => 12,
        ElfLoadError::StackOverlap => 13,
        ElfLoadError::ProcessMemoryBudgetExceeded => 14,
        ElfLoadError::Memory(_) => 15,
    }
}

fn cpu_fault_code(error: &CpuFault) -> u32 {
    match error {
        CpuFault::Memory(_) => 1,
        CpuFault::MisalignedProgramCounter => 2,
        CpuFault::AddressOverflow => 3,
        CpuFault::UnsupportedInstruction(_) => 4,
    }
}

fn execute_one(image: &[u8], memory_budget: u64, instruction_budget: u64) -> OneRun {
    let mut loaded = match load_static_elf64_aarch64(image, memory_budget) {
        Ok(value) => value,
        Err(error) => {
            return OneRun {
                status: STATUS_LOAD_FAILED,
                loaded: false,
                exit_kind: EXIT_NONE,
                svc_immediate: u32::MAX,
                error_code: elf_error_code(&error),
                entry_point: 0,
                stack_pointer: 0,
                mapped_image_bytes: 0,
                result_x0: 0,
                guest_pc: 0,
                executed_instructions: 0,
                segment_count: 0,
            };
        }
    };

    let entry = loaded.entry_point;
    let stack = loaded.stack_pointer;
    let mapped = loaded.mapped_image_bytes;
    let segment_count = u32::try_from(loaded.segment_count).unwrap_or(u32::MAX);
    let mut cpu = A64Cpu::new(entry, stack);
    cpu.state.pstate = 0xA000_0000;
    let exit = cpu.run_slice(&mut loaded.memory, instruction_budget);

    let mut result = OneRun {
        status: STATUS_UNEXPECTED_EXIT,
        loaded: true,
        exit_kind: EXIT_NONE,
        svc_immediate: u32::MAX,
        error_code: 0,
        entry_point: entry,
        stack_pointer: stack,
        mapped_image_bytes: mapped,
        result_x0: cpu.state.x[0],
        guest_pc: cpu.state.pc,
        executed_instructions: cpu.executed_instructions,
        segment_count,
    };
    match exit {
        CpuExit::SupervisorCall { immediate } => {
            result.exit_kind = EXIT_SVC;
            result.svc_immediate = u32::from(immediate);
            if immediate == 0 {
                result.status = STATUS_OK;
            } else {
                result.error_code = u32::from(immediate);
            }
        }
        CpuExit::SliceBudgetExhausted => {
            result.status = STATUS_INSTRUCTION_BUDGET;
            result.exit_kind = EXIT_BUDGET;
        }
        CpuExit::Halted => {
            result.exit_kind = EXIT_HALTED;
        }
        CpuExit::Fault(error) => {
            result.status = STATUS_CPU_FAULT;
            result.exit_kind = EXIT_FAULT;
            result.error_code = cpu_fault_code(&error);
        }
    }
    result
}

pub fn run_static_elf_aarch64(
    image: &[u8],
    memory_budget: u64,
    instruction_budget: u64,
    cycles: u32,
) -> RustGuestElfRunReport {
    let mut report = RustGuestElfRunReport {
        cycles_requested: cycles,
        ..RustGuestElfRunReport::default()
    };
    if image.is_empty()
        || image.len() > MAX_IMAGE_BYTES
        || memory_budget == 0
        || memory_budget > MAX_MEMORY_BUDGET
        || instruction_budget == 0
        || instruction_budget > MAX_INSTRUCTIONS
        || cycles == 0
        || cycles > MAX_CYCLES
    {
        report.status = STATUS_INVALID_ARGUMENT;
        return report;
    }

    let mut baseline: Option<OneRun> = None;
    for cycle in 0..cycles {
        // execute_one creates and drops a fresh GuestMemory on each iteration.
        let current = execute_one(image, memory_budget, instruction_budget);
        if current.loaded {
            report.cycles_completed = cycle + 1;
        }
        if cycle == 0 {
            baseline = Some(current);
            report.status = current.status;
            report.exit_kind = current.exit_kind;
            report.svc_immediate = current.svc_immediate;
            report.segment_count = current.segment_count;
            report.error_code = current.error_code;
            report.entry_point = current.entry_point;
            report.stack_pointer = current.stack_pointer;
            report.mapped_image_bytes = current.mapped_image_bytes;
            report.first_guest_result_x0 = current.result_x0;
            report.last_guest_result_x0 = current.result_x0;
            report.guest_pc = current.guest_pc;
            report.executed_instructions = current.executed_instructions;
        } else {
            report.last_guest_result_x0 = current.result_x0;
            if Some(current) != baseline {
                report.status = STATUS_NONDETERMINISTIC;
                report.error_code = 1;
                break;
            }
        }
        if current.status != STATUS_OK {
            report.status = current.status;
            break;
        }
    }
    report
}

/// C ABI entry point. Image and output memory must be non-overlapping.
///
/// # Safety
/// image must reference image_size readable bytes. output must point to one
/// writable RustGuestElfRunReport.
#[no_mangle]
pub unsafe extern "C" fn peanuts_rust_guest_elf_run(
    image: *const u8,
    image_size: usize,
    memory_budget: u64,
    instruction_budget: u64,
    cycles: u32,
    output: *mut RustGuestElfRunReport,
) -> i32 {
    if output.is_null() {
        return STATUS_INVALID_ARGUMENT;
    }
    unsafe { core::ptr::write(output, RustGuestElfRunReport::default()) };
    if image.is_null() || image_size == 0 || image_size > MAX_IMAGE_BYTES {
        let mut report = RustGuestElfRunReport::default();
        report.cycles_requested = cycles;
        unsafe { core::ptr::write(output, report) };
        return report.status;
    }
    let bytes = unsafe { core::slice::from_raw_parts(image, image_size) };
    let report = run_static_elf_aarch64(bytes, memory_budget, instruction_budget, cycles);
    let status = report.status;
    unsafe { core::ptr::write(output, report) };
    status
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<usize>() == 8
        && core::mem::size_of::<RustGuestElfRunReport>() == 88
        && ABI_VERSION == 1
        && MAX_IMAGE_BYTES == 32 * 1024 * 1024
        && MAX_CYCLES == 1_000
        && MAX_INSTRUCTIONS == 1_000_000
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

    fn fixture(instructions: &[u32]) -> Vec<u8> {
        let code_bytes = instructions.len() * 4;
        let mut image = vec![0u8; 0x1000 + code_bytes];
        image[0..4].copy_from_slice(b"\x7fELF");
        image[4] = 2;
        image[5] = 1;
        image[6] = 1;
        put16(&mut image, 16, 2);
        put16(&mut image, 18, 183);
        put32(&mut image, 20, 1);
        put64(&mut image, 24, 0x10000);
        put64(&mut image, 32, 64);
        put16(&mut image, 52, 64);
        put16(&mut image, 54, 56);
        put16(&mut image, 56, 1);
        put32(&mut image, 64, 1);
        put32(&mut image, 68, 5);
        put64(&mut image, 72, 0x1000);
        put64(&mut image, 80, 0x10000);
        put64(&mut image, 88, 0);
        put64(&mut image, 96, code_bytes as u64);
        put64(&mut image, 104, 0x1000);
        put64(&mut image, 112, 0x1000);
        for (index, instruction) in instructions.iter().copied().enumerate() {
            put32(&mut image, 0x1000 + index * 4, instruction);
        }
        image
    }

    #[test]
    fn executes_static_aarch64_elf_with_rust_loader_and_interpreter() {
        let image = fixture(&[0xD280_0540, 0xD400_0001]);
        let report = run_static_elf_aarch64(&image, DEFAULT_MEMORY_BUDGET, 100, 1);
        assert_eq!(report.status, STATUS_OK);
        assert_eq!(report.exit_kind, EXIT_SVC);
        assert_eq!(report.svc_immediate, 0);
        assert_eq!(report.first_guest_result_x0, 42);
        assert_eq!(report.last_guest_result_x0, 42);
        assert_eq!(report.guest_pc, 0x10008);
        assert_eq!(report.executed_instructions, 2);
        assert_eq!(report.entry_point, 0x10000);
        assert_eq!(report.cycles_completed, 1);
    }

    #[test]
    fn repeats_execution_in_fresh_guest_memory_for_one_hundred_cycles() {
        let image = fixture(&[0xD280_0540, 0xD400_0001]);
        let report = run_static_elf_aarch64(&image, DEFAULT_MEMORY_BUDGET, 100, 100);
        assert_eq!(report.status, STATUS_OK);
        assert_eq!(report.cycles_requested, 100);
        assert_eq!(report.cycles_completed, 100);
        assert_eq!(report.first_guest_result_x0, 42);
        assert_eq!(report.last_guest_result_x0, 42);
    }

    #[test]
    fn rejected_elf_does_not_count_as_a_completed_execution_cycle() {
        let mut image = fixture(&[0xD280_0540, 0xD400_0001]);
        image[0] = 0;
        let report = run_static_elf_aarch64(
            &image,
            DEFAULT_MEMORY_BUDGET,
            100,
            100,
        );
        assert_eq!(report.status, STATUS_LOAD_FAILED);
        assert_eq!(report.error_code, 2);
        assert_eq!(report.cycles_requested, 100);
        assert_eq!(report.cycles_completed, 0);
        assert_eq!(report.executed_instructions, 0);
    }

    #[test]
    fn unsupported_instruction_is_reported_as_a_cpu_fault() {
        let image = fixture(&[0xFFFF_FFFF]);
        let report = run_static_elf_aarch64(&image, DEFAULT_MEMORY_BUDGET, 100, 1);
        assert_eq!(report.status, STATUS_CPU_FAULT);
        assert_eq!(report.exit_kind, EXIT_FAULT);
        assert_eq!(report.error_code, 4);
    }

    #[test]
    fn non_diagnostic_svc_is_not_reported_as_success() {
        let image = fixture(&[0xD280_0540, 0xD400_0141]);
        let report = run_static_elf_aarch64(&image, DEFAULT_MEMORY_BUDGET, 100, 1);
        assert_eq!(report.status, STATUS_UNEXPECTED_EXIT);
        assert_eq!(report.svc_immediate, 0x0A);
    }

    #[test]
    fn instruction_budget_exhaustion_is_not_reported_as_success() {
        let image = fixture(&[
            0xD503_201F,
            0xD503_201F,
            0xD503_201F,
            0xD400_0001,
        ]);
        let report = run_static_elf_aarch64(&image, DEFAULT_MEMORY_BUDGET, 1, 1);
        assert_eq!(report.status, STATUS_INSTRUCTION_BUDGET);
        assert_eq!(report.exit_kind, EXIT_BUDGET);
        assert_eq!(report.executed_instructions, 1);
        assert_eq!(report.cycles_completed, 1);
    }

    #[test]
    fn request_limits_and_c_report_layout_are_checked() {
        let image = fixture(&[0xD280_0540, 0xD400_0001]);
        assert_eq!(run_static_elf_aarch64(&image, 0, 100, 1).status, STATUS_INVALID_ARGUMENT);
        assert_eq!(run_static_elf_aarch64(&image, DEFAULT_MEMORY_BUDGET, 0, 1).status, STATUS_INVALID_ARGUMENT);
        assert_eq!(run_static_elf_aarch64(&image, DEFAULT_MEMORY_BUDGET, 100, 0).status, STATUS_INVALID_ARGUMENT);
        assert!(abi_self_check());
    }
}
