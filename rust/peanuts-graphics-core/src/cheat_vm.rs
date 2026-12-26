//! Bounded Atmosphere DMNT base-opcode interpreter.
//!
//! This implements the classic 0x0-0x8 DMNT VM instruction family and the
//! standard 16-register/32-bit-word program representation. Extended-width
//! opcodes (0xC0+, 0xFF0+) are rejected explicitly until their full decoder and
//! semantics are ported. Memory access is delegated to a caller-owned adapter
//! that must enforce guest address-space permissions and mapping bounds.

use crate::guest_memory::GuestMemory;
use std::cell::Cell;

/// One Atmosphère cheat memory area, expressed as a checked guest VA extent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheatMemoryRegion {
    pub base: u64,
    pub size: u64,
}

impl CheatMemoryRegion {
    pub fn is_present(self) -> bool {
        self.base != 0 && self.size != 0 && self.base.checked_add(self.size).is_some()
    }
}

/// Memory layout matching dmnt::cheat::CheatProcessMetadata.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheatProcessMemoryLayout {
    pub main_nso: CheatMemoryRegion,
    pub heap: CheatMemoryRegion,
    pub alias: CheatMemoryRegion,
    pub aslr: CheatMemoryRegion,
}

/// Bounded adapter from the DMNT VM to the active Rust-owned process address
/// space. Region-relative accesses are confined to their declared extent;
/// absolute register-pointer operations are still checked by GuestMemory's
/// mapping and read/write permissions.
pub struct GuestProcessCheatMemory<'a> {
    memory: &'a mut GuestMemory,
    layout: CheatProcessMemoryLayout,
    pending_region_bound: Cell<Option<(u64, u64)>>,
}

impl<'a> GuestProcessCheatMemory<'a> {
    pub fn new(memory: &'a mut GuestMemory, layout: CheatProcessMemoryLayout) -> Self {
        Self {
            memory,
            layout,
            pending_region_bound: Cell::new(None),
        }
    }

    fn region_for_type(&self, memory_type: u8) -> Result<CheatMemoryRegion, ()> {
        let region = match memory_type {
            0 => self.layout.main_nso,
            1 => self.layout.heap,
            2 => self.layout.alias,
            3 => self.layout.aslr,
            4 => return Err(()),
            _ => return Err(()),
        };
        if !region.is_present() {
            return Err(());
        }
        Ok(region)
    }

    fn validate_pending_bound(&self, address: u64, length: usize) -> Result<(), ()> {
        let Some((base, end)) = self.pending_region_bound.take() else {
            return Ok(());
        };
        let access_end = address.checked_add(u64::try_from(length).map_err(|_| ())?)
            .ok_or(())?;
        if address < base || access_end > end || access_end < address {
            return Err(());
        }
        Ok(())
    }
}

impl CheatMemory for GuestProcessCheatMemory<'_> {
    fn resolve_address(
        &self,
        memory_type: u8,
        relative_address: u64,
        register_offset: u64,
    ) -> Result<u64, ()> {
        let offset = relative_address.checked_add(register_offset).ok_or(())?;
        if memory_type == 4 {
            self.pending_region_bound.set(None);
            return Ok(offset);
        }
        let region = self.region_for_type(memory_type)?;
        if offset >= region.size {
            return Err(());
        }
        let end = region.base.checked_add(region.size).ok_or(())?;
        let address = region.base.checked_add(offset).ok_or(())?;
        self.pending_region_bound.set(Some((region.base, end)));
        Ok(address)
    }

    fn read_guest(&self, address: u64, output: &mut [u8]) -> Result<(), ()> {
        self.validate_pending_bound(address, output.len())?;
        self.memory.read(address, output).map_err(|_| ())
    }

    fn write_guest(&mut self, address: u64, input: &[u8]) -> Result<(), ()> {
        self.validate_pending_bound(address, input.len())?;
        self.memory.write(address, input).map_err(|_| ())
    }
}


pub const REGISTER_COUNT: usize = 16;
pub const MAX_PROGRAM_WORDS: usize = 16 * 1024;
pub const DEFAULT_INSTRUCTION_BUDGET: usize = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheatVmError {
    ProgramTooLarge,
    TruncatedProgram,
    UnsupportedOpcode(u32),
    InvalidBitWidth(u32),
    InvalidRegister(u32),
    InvalidMemoryType(u32),
    InvalidComparison(u32),
    InvalidLoop,
    UnbalancedConditional,
    UnbalancedLoop,
    AddressOverflow,
    MemoryFault,
    InstructionBudgetExceeded,
}

pub trait CheatMemory {
    /// Resolve one of Atmosphère's memory areas (Main NSO, Heap, Alias, ASLR,
    /// or NonRelative) plus an offset. Implementations must reject unmapped or
    /// permission-incompatible addresses.
    fn resolve_address(
        &self,
        memory_type: u8,
        relative_address: u64,
        register_offset: u64,
    ) -> Result<u64, ()>;

    fn read_guest(&self, address: u64, output: &mut [u8]) -> Result<(), ()>;
    fn write_guest(&mut self, address: u64, input: &[u8]) -> Result<(), ()>;
}

#[derive(Clone, Copy, Debug)]
enum Instruction {
    StoreStatic { width: u8, memory_type: u8, offset_register: u8, address: u64, value: u64 },
    BeginConditional { width: u8, memory_type: u8, comparison: u8, include_offset: bool, offset_register: u8, address: u64, value: u64 },
    EndConditional { is_else: bool },
    Loop { is_start: bool, register: u8, iterations: u32 },
    LoadRegisterStatic { register: u8, value: u64 },
    LoadRegisterMemory { width: u8, memory_type: u8, register: u8, load_from_register: u8, offset_register: u8, address: u64 },
    StoreStaticToAddress { width: u8, register: u8, increment_register: bool, add_offset_register: bool, offset_register: u8, value: u64 },
    ArithmeticStatic { width: u8, register: u8, operation: u8, value: u32 },
    BeginKeypressConditional { key_mask: u32 },
}

#[derive(Default)]
pub struct AtmosphereCheatVm {
    registers: [u64; REGISTER_COUNT],
    loop_tops: [usize; REGISTER_COUNT],
    executed_instructions: u64,
}

impl AtmosphereCheatVm {
    pub fn new() -> Self { Self::default() }

    pub fn reset(&mut self) {
        self.registers = [0; REGISTER_COUNT];
        self.loop_tops = [0; REGISTER_COUNT];
        self.executed_instructions = 0;
    }

    pub fn registers(&self) -> &[u64; REGISTER_COUNT] { &self.registers }
    pub fn executed_instructions(&self) -> u64 { self.executed_instructions }

    pub fn execute<M: CheatMemory>(
        &mut self,
        program_words: &[u32],
        memory: &mut M,
        held_key_mask: u32,
        instruction_budget: usize,
    ) -> Result<u64, CheatVmError> {
        if program_words.len() > MAX_PROGRAM_WORDS {
            return Err(CheatVmError::ProgramTooLarge);
        }
        let program = decode_program(program_words)?;
        let (conditional_else, conditional_end, else_end, loop_start) =
            build_control_flow(&program)?;

        let budget = instruction_budget.min(DEFAULT_INSTRUCTION_BUDGET).max(1);
        let mut pc = 0usize;
        let mut executed = 0usize;

        while pc < program.len() {
            if executed >= budget { return Err(CheatVmError::InstructionBudgetExceeded); }
            executed += 1;
            self.executed_instructions = self.executed_instructions.saturating_add(1);

            match program[pc] {
                Instruction::StoreStatic { width, memory_type, offset_register, address, value } => {
                    let resolved = memory.resolve_address(
                        memory_type, address, self.registers[offset_register as usize],
                    ).map_err(|_| CheatVmError::MemoryFault)?;
                    write_value(memory, resolved, width, value)?;
                }
                Instruction::BeginConditional { width, memory_type, comparison, include_offset, offset_register, address, value } => {
                    let offset = if include_offset { self.registers[offset_register as usize] } else { 0 };
                    let relative = address.checked_add(offset).ok_or(CheatVmError::AddressOverflow)?;
                    let resolved = memory.resolve_address(memory_type, relative, 0)
                        .map_err(|_| CheatVmError::MemoryFault)?;
                    let actual = read_value(memory, resolved, width)?;
                    let expected = value & width_mask(width);
                    if !compare(actual, expected, comparison)? {
                        pc = conditional_else[pc].map(|else_pc| else_pc + 1)
                            .unwrap_or_else(|| conditional_end[pc].unwrap_or(pc) + 1);
                        continue;
                    }
                }
                Instruction::EndConditional { is_else } => {
                    if is_else {
                        pc = else_end[pc].ok_or(CheatVmError::UnbalancedConditional)? + 1;
                        continue;
                    }
                }
                Instruction::Loop { is_start, register, iterations } => {
                    let index = register as usize;
                    if is_start {
                        self.registers[index] = u64::from(iterations);
                        self.loop_tops[index] = pc + 1;
                    } else {
                        if self.registers[index] > 0 { self.registers[index] -= 1; }
                        if self.registers[index] != 0 {
                            pc = self.loop_tops[index];
                            continue;
                        }
                    }
                }
                Instruction::LoadRegisterStatic { register, value } => {
                    self.registers[register as usize] = value;
                }
                Instruction::LoadRegisterMemory { width, memory_type, register, load_from_register, offset_register, address } => {
                    let absolute = match load_from_register {
                        1 => self.registers[register as usize].checked_add(address)
                            .ok_or(CheatVmError::AddressOverflow)?,
                        2 => self.registers[offset_register as usize].checked_add(address)
                            .ok_or(CheatVmError::AddressOverflow)?,
                        3 => {
                            let rel = self.registers[offset_register as usize].checked_add(address)
                                .ok_or(CheatVmError::AddressOverflow)?;
                            memory.resolve_address(memory_type, rel, 0)
                                .map_err(|_| CheatVmError::MemoryFault)?
                        }
                        _ => memory.resolve_address(memory_type, address, 0)
                            .map_err(|_| CheatVmError::MemoryFault)?,
                    };
                    self.registers[register as usize] = read_value(memory, absolute, width)?;
                }
                Instruction::StoreStaticToAddress { width, register, increment_register, add_offset_register, offset_register, value } => {
                    let address = if add_offset_register {
                        self.registers[register as usize].checked_add(self.registers[offset_register as usize])
                            .ok_or(CheatVmError::AddressOverflow)?
                    } else {
                        self.registers[register as usize]
                    };
                    write_value(memory, address, width, value)?;
                    if increment_register {
                        self.registers[register as usize] = self.registers[register as usize]
                            .checked_add(u64::from(width)).ok_or(CheatVmError::AddressOverflow)?;
                    }
                }
                Instruction::ArithmeticStatic { width, register, operation, value } => {
                    let old = self.registers[register as usize];
                    let rhs = u64::from(value);
                    let result = match operation {
                        0 => old.wrapping_add(rhs),
                        1 => old.wrapping_sub(rhs),
                        2 => old.wrapping_mul(rhs),
                        3 => old.wrapping_shl((rhs & 63) as u32),
                        4 => old.wrapping_shr((rhs & 63) as u32),
                        _ => old,
                    };
                    self.registers[register as usize] = result & width_mask(width);
                }
                Instruction::BeginKeypressConditional { key_mask } => {
                    if held_key_mask & key_mask != key_mask {
                        pc = conditional_else[pc].map(|else_pc| else_pc + 1)
                            .unwrap_or_else(|| conditional_end[pc].unwrap_or(pc) + 1);
                        continue;
                    }
                }
            }
            pc += 1;
        }

        Ok(executed as u64)
    }
}

fn valid_width(width: u32) -> Result<u8, CheatVmError> {
    match width { 1 | 2 | 4 | 8 => Ok(width as u8), other => Err(CheatVmError::InvalidBitWidth(other)) }
}

fn valid_register(index: u32) -> Result<u8, CheatVmError> {
    if index < REGISTER_COUNT as u32 { Ok(index as u8) } else { Err(CheatVmError::InvalidRegister(index)) }
}

fn valid_memory_type(index: u32) -> Result<u8, CheatVmError> {
    if index <= 4 { Ok(index as u8) } else { Err(CheatVmError::InvalidMemoryType(index)) }
}

fn next_word(words: &[u32], cursor: &mut usize) -> Result<u32, CheatVmError> {
    let value = *words.get(*cursor).ok_or(CheatVmError::TruncatedProgram)?;
    *cursor += 1;
    Ok(value)
}

fn next_value(words: &[u32], cursor: &mut usize, width: u8) -> Result<u64, CheatVmError> {
    let hi = next_word(words, cursor)?;
    if width == 8 {
        let lo = next_word(words, cursor)?;
        Ok((u64::from(hi) << 32) | u64::from(lo))
    } else {
        Ok(u64::from(hi) & width_mask(width))
    }
}

fn decode_program(words: &[u32]) -> Result<Vec<Instruction>, CheatVmError> {
    let mut program = Vec::new();
    let mut cursor = 0usize;
    while cursor < words.len() {
        if program.len() >= MAX_PROGRAM_WORDS { return Err(CheatVmError::ProgramTooLarge); }
        let first = next_word(words, &mut cursor)?;
        let opcode = first >> 28;
        let instruction = match opcode {
            0 => {
                let width = valid_width((first >> 24) & 0xf)?;
                let memory_type = valid_memory_type((first >> 20) & 0xf)?;
                let offset_register = valid_register((first >> 16) & 0xf)?;
                let second = next_word(words, &mut cursor)?;
                let address = (u64::from(first & 0xff) << 32) | u64::from(second);
                let value = next_value(words, &mut cursor, width)?;
                Instruction::StoreStatic { width, memory_type, offset_register, address, value }
            }
            1 => {
                let width = valid_width((first >> 24) & 0xf)?;
                let memory_type = valid_memory_type((first >> 20) & 0xf)?;
                let comparison = ((first >> 16) & 0xf) as u8;
                let include_offset = ((first >> 12) & 0xf) != 0;
                let offset_register = valid_register((first >> 8) & 0xf)?;
                let second = next_word(words, &mut cursor)?;
                let address = (u64::from(first & 0xff) << 32) | u64::from(second);
                let value = next_value(words, &mut cursor, width)?;
                Instruction::BeginConditional { width, memory_type, comparison, include_offset, offset_register, address, value }
            }
            2 => Instruction::EndConditional { is_else: ((first >> 24) & 0xf) == 1 },
            3 => {
                let is_start = ((first >> 24) & 0xf) == 0;
                let register = valid_register((first >> 16) & 0xf)?;
                let iterations = if is_start { next_word(words, &mut cursor)? } else { 0 };
                if is_start && iterations == 0 { return Err(CheatVmError::InvalidLoop); }
                Instruction::Loop { is_start, register, iterations }
            }
            4 => {
                let register = valid_register((first >> 16) & 0xf)?;
                let value = (u64::from(next_word(words, &mut cursor)?) << 32)
                    | u64::from(next_word(words, &mut cursor)?);
                Instruction::LoadRegisterStatic { register, value }
            }
            5 => {
                let width = valid_width((first >> 24) & 0xf)?;
                let memory_type = valid_memory_type((first >> 20) & 0xf)?;
                let register = valid_register((first >> 16) & 0xf)?;
                let load_from_register = ((first >> 12) & 0xf) as u8;
                let offset_register = valid_register((first >> 8) & 0xf)?;
                if load_from_register > 3 { return Err(CheatVmError::UnsupportedOpcode(opcode)); }
                let second = next_word(words, &mut cursor)?;
                let address = (u64::from(first & 0xff) << 32) | u64::from(second);
                Instruction::LoadRegisterMemory { width, memory_type, register, load_from_register, offset_register, address }
            }
            6 => {
                let width = valid_width((first >> 24) & 0xf)?;
                let register = valid_register((first >> 16) & 0xf)?;
                let increment_register = ((first >> 12) & 0xf) != 0;
                let add_offset_register = ((first >> 8) & 0xf) != 0;
                let offset_register = valid_register((first >> 4) & 0xf)?;
                let value = (u64::from(next_word(words, &mut cursor)?) << 32)
                    | u64::from(next_word(words, &mut cursor)?);
                Instruction::StoreStaticToAddress { width, register, increment_register, add_offset_register, offset_register, value }
            }
            7 => {
                let width = valid_width((first >> 24) & 0xf)?;
                let register = valid_register((first >> 16) & 0xf)?;
                let operation = ((first >> 12) & 0xf) as u8;
                let value = next_word(words, &mut cursor)?;
                Instruction::ArithmeticStatic { width, register, operation, value }
            }
            8 => Instruction::BeginKeypressConditional { key_mask: first & 0x0fff_ffff },
            other => return Err(CheatVmError::UnsupportedOpcode(other)),
        };
        program.push(instruction);
    }
    Ok(program)
}

fn build_control_flow(
    program: &[Instruction],
) -> Result<(Vec<Option<usize>>, Vec<Option<usize>>, Vec<Option<usize>>, Vec<Option<usize>>), CheatVmError> {
    let mut conditional_else = vec![None; program.len()];
    let mut conditional_end = vec![None; program.len()];
    let mut else_end = vec![None; program.len()];
    let mut conditional_stack: Vec<(usize, Option<usize>)> = Vec::new();

    let mut loop_starts: [Vec<usize>; REGISTER_COUNT] = std::array::from_fn(|_| Vec::new());
    let mut loop_start = vec![None; program.len()];

    for (index, instruction) in program.iter().enumerate() {
        match *instruction {
            Instruction::BeginConditional { .. } | Instruction::BeginKeypressConditional { .. } => {
                conditional_stack.push((index, None));
            }
            Instruction::EndConditional { is_else: true } => {
                let Some((begin, else_index)) = conditional_stack.last_mut() else {
                    return Err(CheatVmError::UnbalancedConditional);
                };
                if else_index.is_some() { return Err(CheatVmError::UnbalancedConditional); }
                *else_index = Some(index);
                conditional_else[*begin] = Some(index);
            }
            Instruction::EndConditional { is_else: false } => {
                let Some((begin, else_index)) = conditional_stack.pop() else {
                    return Err(CheatVmError::UnbalancedConditional);
                };
                conditional_end[begin] = Some(index);
                if let Some(else_index) = else_index { else_end[else_index] = Some(index); }
            }
            Instruction::Loop { is_start: true, register, .. } => {
                loop_starts[register as usize].push(index);
            }
            Instruction::Loop { is_start: false, register, .. } => {
                let start = loop_starts[register as usize].pop().ok_or(CheatVmError::UnbalancedLoop)?;
                loop_start[index] = Some(start);
            }
            _ => {}
        }
    }

    if !conditional_stack.is_empty()
        || loop_starts.iter().any(|stack| !stack.is_empty())
        || else_end.iter().enumerate().any(|(index, end)| {
            matches!(program[index], Instruction::EndConditional { is_else: true }) && end.is_none()
        })
    {
        return Err(CheatVmError::UnbalancedConditional);
    }

    Ok((conditional_else, conditional_end, else_end, loop_start))
}

fn width_mask(width: u8) -> u64 {
    match width {
        1 => 0xff,
        2 => 0xffff,
        4 => 0xffff_ffff,
        _ => u64::MAX,
    }
}

fn compare(actual: u64, expected: u64, comparison: u8) -> Result<bool, CheatVmError> {
    match comparison {
        1 => Ok(actual > expected),
        2 => Ok(actual >= expected),
        3 => Ok(actual < expected),
        4 => Ok(actual <= expected),
        5 => Ok(actual == expected),
        6 => Ok(actual != expected),
        other => Err(CheatVmError::InvalidComparison(u32::from(other))),
    }
}

fn read_value<M: CheatMemory>(memory: &M, address: u64, width: u8) -> Result<u64, CheatVmError> {
    let mut bytes = [0u8; 8];
    memory.read_guest(address, &mut bytes[..width as usize]).map_err(|_| CheatVmError::MemoryFault)?;
    Ok(u64::from_le_bytes(bytes) & width_mask(width))
}

fn write_value<M: CheatMemory>(memory: &mut M, address: u64, width: u8, value: u64) -> Result<(), CheatVmError> {
    memory.write_guest(address, &value.to_le_bytes()[..width as usize])
        .map_err(|_| CheatVmError::MemoryFault)
}

pub const fn abi_self_check() -> bool {
    REGISTER_COUNT == 16
        && MAX_PROGRAM_WORDS == 16 * 1024
        && DEFAULT_INSTRUCTION_BUDGET == 1_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Memory {
        base: u64,
        bytes: Vec<u8>,
    }

    impl CheatMemory for Memory {
        fn resolve_address(&self, memory_type: u8, relative_address: u64, register_offset: u64) -> Result<u64, ()> {
            if memory_type > 4 { return Err(()); }
            self.base.checked_add(relative_address)
                .and_then(|value| value.checked_add(register_offset)).ok_or(())
        }

        fn read_guest(&self, address: u64, output: &mut [u8]) -> Result<(), ()> {
            let start = usize::try_from(address.checked_sub(self.base).ok_or(())?).map_err(|_| ())?;
            let end = start.checked_add(output.len()).ok_or(())?;
            output.copy_from_slice(self.bytes.get(start..end).ok_or(())?);
            Ok(())
        }

        fn write_guest(&mut self, address: u64, input: &[u8]) -> Result<(), ()> {
            let start = usize::try_from(address.checked_sub(self.base).ok_or(())?).map_err(|_| ())?;
            let end = start.checked_add(input.len()).ok_or(())?;
            self.bytes.get_mut(start..end).ok_or(())?.copy_from_slice(input);
            Ok(())
        }
    }

    #[test]
    fn decodes_atmosphere_load_register_and_store_to_address() {
        let base = 0x1000;
        let mut memory = Memory { base, bytes: vec![0; 64] };
        let words = [
            0x4001_0000, 0x0000_0000, 0x0000_1004, // R1 = 0x1004
            0x6401_0000, 0x0000_0000, 0x1234_5678, // [R1] = 0x12345678 (32-bit)
        ];
        let mut vm = AtmosphereCheatVm::new();
        assert_eq!(vm.execute(&words, &mut memory, 0, 100).unwrap(), 2);
        assert_eq!(&memory.bytes[4..8], &0x1234_5678u32.to_le_bytes());
    }

    #[test]
    fn decodes_static_memory_store_with_resolved_guest_region() {
        let base = 0x2000;
        let mut memory = Memory { base, bytes: vec![0; 64] };
        let words = [
            0x0400_0000, 0x0000_0008, 0xAABB_CCDD,
        ];
        let mut vm = AtmosphereCheatVm::new();
        assert_eq!(vm.execute(&words, &mut memory, 0, 100).unwrap(), 1);
        assert_eq!(&memory.bytes[8..12], &0xAABB_CCDDu32.to_le_bytes());
    }

    #[test]
    fn live_guest_memory_adapter_enforces_memory_area_and_guest_permissions() {
        use crate::guest_memory::{Permissions, PAGE_SIZE};

        let mut guest = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        guest.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        guest.map(0x3000, PAGE_SIZE, Permissions::READ, None).unwrap();
        let layout = CheatProcessMemoryLayout {
            main_nso: CheatMemoryRegion { base: 0x1000, size: PAGE_SIZE as u64 },
            heap: CheatMemoryRegion::default(),
            alias: CheatMemoryRegion::default(),
            aslr: CheatMemoryRegion::default(),
        };
        let mut memory = GuestProcessCheatMemory::new(&mut guest, layout);
        assert_eq!(memory.resolve_address(0, 0x10, 4), Ok(0x1014));
        memory.write_guest(0x1014, &[0xAA, 0xBB]).unwrap();
        let mut output = [0u8; 2];
        memory.read_guest(0x1014, &mut output).unwrap();
        assert_eq!(output, [0xAA, 0xBB]);

        assert!(memory.resolve_address(0, PAGE_SIZE as u64 - 1, 0).is_ok());
        assert!(memory.write_guest(0x1FFF, &[1, 2]).is_err());
        assert!(memory.resolve_address(1, 0, 0).is_err());
        assert_eq!(memory.resolve_address(4, 0x3000, 0), Ok(0x3000));
        assert!(memory.write_guest(0x3000, &[1]).is_err());
    }

    #[test]
    fn rejects_extended_opcode_and_truncated_program() {
        let mut memory = Memory { base: 0, bytes: vec![0; 64] };
        let mut vm = AtmosphereCheatVm::new();
        assert_eq!(vm.execute(&[0xC000_0000], &mut memory, 0, 100), Err(CheatVmError::UnsupportedOpcode(12)));
        assert_eq!(vm.execute(&[0x4001_0000], &mut memory, 0, 100), Err(CheatVmError::TruncatedProgram));
    }
}
