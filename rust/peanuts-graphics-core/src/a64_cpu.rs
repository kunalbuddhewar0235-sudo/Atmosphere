//! Native Rust AArch64 guest interpreter foundation.
//! This is an instruction interpreter, not yet a complete Switch CPU/JIT.
use crate::guest_memory::{GuestMemory, MemoryError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CpuFault {
    Memory(MemoryError),
    MisalignedProgramCounter,
    AddressOverflow,
    UnsupportedInstruction(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CpuExit {
    SliceBudgetExhausted,
    SupervisorCall { immediate: u16 },
    Halted,
    Fault(CpuFault),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A64State {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: u32,
    pub fpcr: u32,
    pub fpsr: u32,
    pub tpidr_el0: u64,
    pub tpidrro_el0: u64,
}
impl Default for A64State {
    fn default() -> Self {
        Self {
            x: [0; 31], sp: 0, pc: 0, pstate: 0,
            fpcr: 0, fpsr: 0, tpidr_el0: 0, tpidrro_el0: 0,
        }
    }
}
impl A64State {
    fn read_x(&self, register: u32) -> u64 {
        if register == 31 { 0 } else { self.x[register as usize] }
    }
    fn write_x(&mut self, register: u32, value: u64, is_64: bool) {
        if register != 31 {
            self.x[register as usize] = if is_64 { value } else { value as u32 as u64 };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reservation { address: u64, write_version: u64 }

#[derive(Clone, Debug, Default)]
pub struct A64Cpu {
    pub state: A64State,
    reservation: Option<Reservation>,
    pub executed_instructions: u64,
}

impl A64Cpu {
    pub fn new(entry_point: u64, stack_pointer: u64) -> Self {
        Self {
            state: A64State { pc: entry_point, sp: stack_pointer, ..A64State::default() },
            reservation: None,
            executed_instructions: 0,
        }
    }

    pub fn restore_state(&mut self, state: A64State) {
        self.state = state;
        self.reservation = None;
    }

    pub fn clear_exclusive_state(&mut self) { self.reservation = None; }

    /// Execute at most instruction_budget guest instructions.
    pub fn run_slice(&mut self, memory: &mut GuestMemory, instruction_budget: u64) -> CpuExit {
        if instruction_budget == 0 { return CpuExit::SliceBudgetExhausted; }
        for _ in 0..instruction_budget {
            if self.state.pc & 3 != 0 {
                return CpuExit::Fault(CpuFault::MisalignedProgramCounter);
            }
            let instruction = match memory.fetch_u32(self.state.pc) {
                Ok(value) => value,
                Err(error) => return CpuExit::Fault(CpuFault::Memory(error)),
            };
            match self.execute_one(memory, instruction) {
                Ok(Some(exit)) => {
                    self.executed_instructions = self.executed_instructions.saturating_add(1);
                    return exit;
                }
                Ok(None) => self.executed_instructions = self.executed_instructions.saturating_add(1),
                Err(fault) => return CpuExit::Fault(fault),
            }
        }
        CpuExit::SliceBudgetExhausted
    }

    fn execute_one(
        &mut self,
        memory: &mut GuestMemory,
        instruction: u32,
    ) -> Result<Option<CpuExit>, CpuFault> {
        let pc = self.state.pc;
        let next_pc = pc.checked_add(4).ok_or(CpuFault::AddressOverflow)?;

        // SVC #imm16. Architecturally the saved PC points after the SVC.
        if instruction & 0xFFE0_001F == 0xD400_0001 {
            let immediate = ((instruction >> 5) & 0xffff) as u16;
            self.state.pc = next_pc;
            return Ok(Some(CpuExit::SupervisorCall { immediate }));
        }

        if instruction == 0xD503_201F { // NOP
            self.state.pc = next_pc;
            return Ok(None);
        }

        // MOVZ Wd/Xd, #imm16, LSL #shift.
        if instruction & 0xFF80_0000 == 0xD280_0000
            || instruction & 0xFF80_0000 == 0x5280_0000
        {
            let is_64 = instruction >> 31 != 0;
            let halfword = (instruction >> 21) & 0x3;
            if !is_64 && halfword > 1 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let immediate = u64::from((instruction >> 5) & 0xffff) << (halfword * 16);
            self.state.write_x(instruction & 0x1f, immediate, is_64);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // ADD Xd, Xn, #imm12, optionally shifted by 12.
        if instruction & 0xFF00_0000 == 0x9100_0000 {
            let source = (instruction >> 5) & 0x1f;
            let destination = instruction & 0x1f;
            let immediate = u64::from((instruction >> 10) & 0xfff)
                << (if instruction & (1 << 22) != 0 { 12 } else { 0 });
            let value = self.state.read_x(source)
                .checked_add(immediate)
                .ok_or(CpuFault::AddressOverflow)?;
            self.state.write_x(destination, value, true);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // STR Xrt, [Xrn, #imm12*8].
        if instruction & 0xFFC0_0000 == 0xF900_0000 {
            let base = self.state.read_x((instruction >> 5) & 0x1f);
            let offset = u64::from((instruction >> 10) & 0xfff) * 8;
            let address = base.checked_add(offset).ok_or(CpuFault::AddressOverflow)?;
            memory.write_u64(address, self.state.read_x(instruction & 0x1f))
                .map_err(CpuFault::Memory)?;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // LDR Xrt, [Xrn, #imm12*8].
        if instruction & 0xFFC0_0000 == 0xF940_0000 {
            let base = self.state.read_x((instruction >> 5) & 0x1f);
            let offset = u64::from((instruction >> 10) & 0xfff) * 8;
            let address = base.checked_add(offset).ok_or(CpuFault::AddressOverflow)?;
            let value = memory.read_u64(address).map_err(CpuFault::Memory)?;
            self.state.write_x(instruction & 0x1f, value, true);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // LDXR Xrt, [Xrn]. Region generations conservatively invalidate
        // reservations after any write to the containing guest mapping.
        if instruction & 0xFFFF_FC00 == 0xC85F_7C00 {
            let base = self.state.read_x((instruction >> 5) & 0x1f);
            let (value, write_version) =
                memory.load_exclusive_u64(base).map_err(CpuFault::Memory)?;
            self.state.write_x(instruction & 0x1f, value, true);
            self.reservation = Some(Reservation { address: base, write_version });
            self.state.pc = next_pc;
            return Ok(None);
        }

        // STXR Wstatus, Xrt, [Xrn].
        if instruction & 0xFFE0_FC00 == 0xC800_7C00 {
            let status_register = (instruction >> 16) & 0x1f;
            let base_register = (instruction >> 5) & 0x1f;
            let value_register = instruction & 0x1f;
            let address = self.state.read_x(base_register);
            let value = self.state.read_x(value_register);
            let succeeded = match self.reservation.take() {
                Some(reservation) if reservation.address == address => {
                    memory.store_exclusive_u64(address, reservation.write_version, value)
                        .map_err(CpuFault::Memory)?
                }
                _ => false,
            };
            self.state.write_x(status_register, if succeeded { 0 } else { 1 }, false);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // CLREX: clear this guest CPU's local exclusive reservation.
        if instruction & 0xFFFF_F0FF == 0xD503_305F {
            self.reservation = None;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // B imm26.
        if instruction & 0xFC00_0000 == 0x1400_0000 {
            let immediate = (instruction & 0x03ff_ffff) as i32;
            let signed = (immediate << 6) >> 6;
            let displacement = i64::from(signed) * 4;
            let target = if displacement >= 0 {
                pc.checked_add(displacement as u64)
            } else {
                pc.checked_sub(displacement.unsigned_abs())
            }.ok_or(CpuFault::AddressOverflow)?;
            self.state.pc = target;
            self.reservation = None;
            return Ok(None);
        }

        if instruction == 0xD440_0000 {
            self.state.pc = next_pc;
            return Ok(Some(CpuExit::Halted));
        }

        Err(CpuFault::UnsupportedInstruction(instruction))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::Permissions;
    use crate::elf_loader::load_static_elf64_aarch64;

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn fixture(code: &[u32]) -> Vec<u8> {
        let mut elf = vec![0u8; 0x1000 + code.len() * 4];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2; elf[5] = 1; elf[6] = 1;
        elf[16..18].copy_from_slice(&2u16.to_le_bytes());
        elf[18..20].copy_from_slice(&183u16.to_le_bytes());
        elf[20..24].copy_from_slice(&1u32.to_le_bytes());
        elf[24..32].copy_from_slice(&0x10000u64.to_le_bytes());
        elf[32..40].copy_from_slice(&64u64.to_le_bytes());
        elf[52..54].copy_from_slice(&64u16.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&1u16.to_le_bytes());
        put32(&mut elf, 64, 1);
        put32(&mut elf, 68, 5);
        elf[72..80].copy_from_slice(&0x1000u64.to_le_bytes());
        elf[80..88].copy_from_slice(&0x10000u64.to_le_bytes());
        elf[96..104].copy_from_slice(&((code.len() * 4) as u64).to_le_bytes());
        elf[104..112].copy_from_slice(&0x1000u64.to_le_bytes());
        elf[112..120].copy_from_slice(&0x1000u64.to_le_bytes());
        for (index, instruction) in code.iter().enumerate() {
            put32(&mut elf, 0x1000 + index * 4, *instruction);
        }
        elf
    }

    #[test]
    fn executes_arithmetic_store_and_supervisor_call() {
        let image = fixture(&[
            0xD282_0001, // MOVZ X1, #0x1000
            0xD280_0542, // MOVZ X2, #42
            0xF900_0022, // STR X2, [X1]
            0x9100_0440, // ADD X0, X2, #1
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(0x1000, 4096, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(
            cpu.run_slice(&mut memory, 32),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.pc, 0x10014);
        assert_eq!(cpu.state.x[0], 43);
        assert_eq!(memory.read_u64(0x1000).unwrap(), 42);
        assert_eq!(cpu.executed_instructions, 5);
    }

    #[test]
    fn slice_budget_is_honoured_and_branch_loops_are_deterministic() {
        let image = fixture(&[
            0xD280_0000, // MOVZ X0, #0
            0x1400_0000, // B to self
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pc, 0x10004);
        assert_eq!(cpu.run_slice(&mut memory, 3), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pc, 0x10004);
        assert_eq!(cpu.executed_instructions, 4);
    }

    #[test]
    fn exclusive_load_store_detects_intervening_write() {
        let image = fixture(&[
            0xD286_0001, // MOVZ X1, #0x3000
            0xC85F_7C20, // LDXR X0, [X1]
            0xD280_0063, // MOVZ X3, #3
            0xC802_7C23, // STXR W2, X3, [X1]
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(0x3000, 4096, Permissions::READ_WRITE, Some(&7u64.to_le_bytes())).unwrap();
        assert_eq!(cpu.run_slice(&mut memory, 2), CpuExit::SliceBudgetExhausted);
        memory.write_u64(0x3000, 9).unwrap();
        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[2], 1);
        assert_eq!(memory.read_u64(0x3000).unwrap(), 9);
    }

    #[test]
    fn permission_faults_and_unknown_instructions_fail_closed() {
        let image = fixture(&[0xF940_0020, 0xD400_0001]); // LDR X0, [X1]
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[1] = 0x9000_0000;
        assert!(matches!(cpu.run_slice(&mut memory, 4), CpuExit::Fault(CpuFault::Memory(_))));

        let image = fixture(&[0xFFFFFFFF]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::Fault(CpuFault::UnsupportedInstruction(0xFFFFFFFF)));
    }
}
