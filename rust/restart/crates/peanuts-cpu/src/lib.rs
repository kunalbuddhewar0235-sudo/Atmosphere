//! Fail-closed AArch64 interpreter foundation for the clean Rust rewrite.

use peanuts_memory::{GuestMemory, MemoryError, Permissions};

/// Architectural integer and control state for one AArch64 guest thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A64State {
    /// X0..X30 general-purpose registers.
    pub x: [u64; 31],
    /// Stack pointer.
    pub sp: u64,
    /// Program counter.
    pub pc: u64,
    /// NZCV and modeled PSTATE bits.
    pub pstate: u32,
}

impl Default for A64State {
    fn default() -> Self {
        Self { x: [0; 31], sp: 0, pc: 0, pstate: 0 }
    }
}

/// CPU execution termination reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuExit {
    /// The instruction budget was exhausted.
    BudgetExhausted,
    /// A guest supervisor call was encountered.
    SupervisorCall { immediate: u16 },
    /// An instruction is not implemented by this interpreter.
    UnsupportedInstruction { pc: u64, word: u32 },
    /// Guest instruction fetch failed.
    MemoryFault { pc: u64, error: MemoryError },
    /// The guest PC was not four-byte aligned.
    MisalignedProgramCounter { pc: u64 },
    /// A branch target overflowed the guest address representation.
    BranchAddressOverflow { pc: u64 },
}

/// One bounded guest CPU.
#[derive(Debug, Default)]
pub struct A64Interpreter {
    /// Current architectural state.
    pub state: A64State,
}

impl A64Interpreter {
    /// Runs at most the requested number of instructions.
    pub fn run_slice(&mut self, memory: &GuestMemory, instruction_budget: u64) -> CpuExit {
        for _ in 0..instruction_budget {
            match self.step(memory) {
                Ok(Some(exit)) => return exit,
                Ok(None) => {}
                Err(exit) => return exit,
            }
        }
        CpuExit::BudgetExhausted
    }

    fn step(&mut self, memory: &GuestMemory) -> Result<Option<CpuExit>, CpuExit> {
        let pc = self.state.pc;
        if pc & 3 != 0 {
            return Err(CpuExit::MisalignedProgramCounter { pc });
        }
        let mut bytes = [0u8; 4];
        memory.read_into(pc, &mut bytes, Permissions::EXECUTE)
            .map_err(|error| CpuExit::MemoryFault { pc, error })?;
        let instruction = u32::from_le_bytes(bytes);

        if instruction == 0xd503_201f {
            self.state.pc = pc.wrapping_add(4);
            return Ok(None);
        }
        if instruction & 0xffe0_001f == 0xd400_0001 {
            let immediate = ((instruction >> 5) & 0xffff) as u16;
            self.state.pc = pc.wrapping_add(4);
            return Ok(Some(CpuExit::SupervisorCall { immediate }));
        }
        if instruction & 0x7c00_0000 == 0x1400_0000 {
            let link = instruction & 0x8000_0000 != 0;
            let offset = sign_extend(u64::from(instruction & 0x03ff_ffff), 26) * 4;
            let target = pc.checked_add_signed(offset)
                .ok_or(CpuExit::BranchAddressOverflow { pc })?;
            if link {
                self.state.x[30] = pc.wrapping_add(4);
            }
            self.state.pc = target;
            return Ok(None);
        }
        if instruction & 0x7f80_0000 == 0x5280_0000 {
            let is_64 = instruction & 0x8000_0000 != 0;
            let halfword = (instruction >> 21) & 0x3;
            if !is_64 && halfword >= 2 {
                return Err(CpuExit::UnsupportedInstruction { pc, word: instruction });
            }
            let destination = (instruction & 0x1f) as usize;
            let immediate = u64::from((instruction >> 5) & 0xffff);
            let value = immediate << (halfword * 16);
            if destination != 31 {
                self.state.x[destination] = if is_64 { value } else { u64::from(value as u32) };
            }
            self.state.pc = pc.wrapping_add(4);
            return Ok(None);
        }
        if instruction & 0x1f00_0000 == 0x1100_0000 {
            self.execute_add_sub_immediate(instruction);
            self.state.pc = pc.wrapping_add(4);
            return Ok(None);
        }
        if instruction & 0xffff_fc1f == 0xd65f_0000 {
            let register = ((instruction >> 5) & 0x1f) as usize;
            self.state.pc = if register == 31 { self.state.sp } else { self.state.x[register] };
            return Ok(None);
        }
        Err(CpuExit::UnsupportedInstruction { pc, word: instruction })
    }

    fn execute_add_sub_immediate(&mut self, instruction: u32) {
        let is_64 = instruction & 0x8000_0000 != 0;
        let subtract = instruction & (1 << 30) != 0;
        let set_flags = instruction & (1 << 29) != 0;
        let shift = if instruction & (1 << 22) != 0 { 12 } else { 0 };
        let immediate = u64::from((instruction >> 10) & 0xfff) << shift;
        let source = ((instruction >> 5) & 0x1f) as usize;
        let destination = (instruction & 0x1f) as usize;
        let mask = if is_64 { u64::MAX } else { u64::from(u32::MAX) };
        let sign = if is_64 { 1u64 << 63 } else { 1u64 << 31 };
        let left = if source == 31 { self.state.sp & mask } else { self.state.x[source] & mask };
        let right = immediate & mask;

        let (result, carry, overflow) = if subtract {
            let result = left.wrapping_sub(right) & mask;
            let carry = left >= right;
            let overflow = ((left ^ right) & (left ^ result) & sign) != 0;
            (result, carry, overflow)
        } else {
            let wide = u128::from(left) + u128::from(right);
            let result = (wide as u64) & mask;
            let carry = wide > u128::from(mask);
            let overflow = (!(left ^ right) & (left ^ result) & sign) != 0;
            (result, carry, overflow)
        };

        if set_flags {
            let mut flags = 0u32;
            if result & sign != 0 { flags |= 1 << 31; }
            if result == 0 { flags |= 1 << 30; }
            if carry { flags |= 1 << 29; }
            if overflow { flags |= 1 << 28; }
            self.state.pstate = (self.state.pstate & 0x0fff_ffff) | flags;
            if destination != 31 {
                self.state.x[destination] = result;
            }
        } else if destination == 31 {
            self.state.sp = result;
        } else {
            self.state.x[destination] = result;
        }
    }
}

fn sign_extend(value: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((value << shift) as i64) >> shift
}

/// Verifies that the instruction fetch address is executable.
pub fn validate_entry(memory: &GuestMemory, entry: u64) -> Result<(), MemoryError> {
    memory.validate(entry, 4, Permissions::EXECUTE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peanuts_memory::{PAGE_SIZE, Permissions};

    fn code_memory(words: &[u32]) -> GuestMemory {
        let mut memory = GuestMemory::new(0x20_000, PAGE_SIZE as u64 * 4);
        assert!(memory.map(0x1000, PAGE_SIZE as u64, Permissions::ALL).is_ok());
        let mut code = Vec::new();
        for word in words {
            code.extend_from_slice(&word.to_le_bytes());
        }
        assert!(memory.write(0x1000, &code).is_ok());
        memory
    }

    #[test]
    fn executes_nop_then_svc_and_advances_pc() {
        let memory = code_memory(&[0xd503_201f, 0xd400_00e1]);
        let mut cpu = A64Interpreter { state: A64State { pc: 0x1000, ..A64State::default() } };
        assert_eq!(cpu.run_slice(&memory, 8), CpuExit::SupervisorCall { immediate: 7 });
        assert_eq!(cpu.state.pc, 0x1008);
    }

    #[test]
    fn executes_movz_and_add_immediate() {
        let memory = code_memory(&[0xd280_0540, 0x9100_0401, 0xd400_0001]);
        let mut cpu = A64Interpreter { state: A64State { pc: 0x1000, ..A64State::default() } };
        assert_eq!(cpu.run_slice(&memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[0], 42);
        assert_eq!(cpu.state.x[1], 43);
    }

    #[test]
    fn unsupported_instructions_fail_closed() {
        let memory = code_memory(&[0x0000_0000]);
        let mut cpu = A64Interpreter { state: A64State { pc: 0x1000, ..A64State::default() } };
        assert_eq!(
            cpu.run_slice(&memory, 1),
            CpuExit::UnsupportedInstruction { pc: 0x1000, word: 0 }
        );
    }

    #[test]
    fn entry_validation_requires_execute_permission() {
        let memory = code_memory(&[0xd503_201f]);
        assert!(validate_entry(&memory, 0x1000).is_ok());
    }
}
