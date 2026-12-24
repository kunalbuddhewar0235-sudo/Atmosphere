//! Native Rust AArch64 guest interpreter foundation.
//! This is an instruction interpreter, not yet a complete Switch CPU/JIT.
use crate::a64_fp::A64VectorRegisterFile;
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
    /// Architectural V0..V31 state; persisted with the rest of the guest context.
    pub v: A64VectorRegisterFile,
    pub tpidr_el0: u64,
    pub tpidrro_el0: u64,
    /// EL1 exception link register captured for the most recent AArch64 SVC.
    pub elr_el1: u64,
    /// Saved pre-exception PSTATE for the most recent AArch64 SVC.
    pub spsr_el1: u64,
    /// Exception syndrome for the most recent AArch64 SVC.
    pub esr_el1: u64,
}
impl Default for A64State {
    fn default() -> Self {
        Self {
            x: [0; 31], sp: 0, pc: 0, pstate: 0,
            fpcr: 0, fpsr: 0, v: A64VectorRegisterFile::default(),
            tpidr_el0: 0, tpidrro_el0: 0,
            elr_el1: 0, spsr_el1: 0, esr_el1: 0,
        }
    }
}
impl A64State {
    fn read_x(&self, register: u32) -> u64 {
        if register == 31 { 0 } else { self.x[register as usize] }
    }
    pub(crate) fn write_x(&mut self, register: u32, value: u64, is_64: bool) {
        if register != 31 {
            self.x[register as usize] = if is_64 { value } else { value as u32 as u64 };
        }
    }

    pub(crate) fn read_general(&self, register: u32, is_64: bool, allow_sp: bool) -> u64 {
        if register == 31 {
            if allow_sp { self.sp } else { 0 }
        } else if is_64 {
            self.x[register as usize]
        } else {
            u64::from(self.x[register as usize] as u32)
        }
    }

    pub(crate) fn write_general(&mut self, register: u32, value: u64, is_64: bool, allow_sp: bool) {
        let value = if is_64 { value } else { u64::from(value as u32) };
        if register == 31 {
            if allow_sp { self.sp = value; }
        } else {
            self.x[register as usize] = value;
        }
    }

    pub(crate) fn set_nzcv(&mut self, result: u64, carry: bool, overflow: bool, is_64: bool) {
        let sign_bit = if is_64 { 1u64 << 63 } else { 1u64 << 31 };
        let mask = width_mask(is_64);
        let result = result & mask;
        let mut flags = 0u32;
        if result & sign_bit != 0 { flags |= 1 << 31; }
        if result == 0 { flags |= 1 << 30; }
        if carry { flags |= 1 << 29; }
        if overflow { flags |= 1 << 28; }
        self.pstate = (self.pstate & 0x0fff_ffff) | flags;
    }

    pub(crate) fn arithmetic(
        &mut self,
        left: u64,
        right: u64,
        is_64: bool,
        subtract: bool,
        set_flags: bool,
    ) -> u64 {
        let mask = width_mask(is_64);
        let sign_bit = if is_64 { 1u64 << 63 } else { 1u64 << 31 };
        let left = left & mask;
        let right = right & mask;
        let (result, carry, overflow) = if subtract {
            let result = left.wrapping_sub(right) & mask;
            let carry = left >= right;
            let overflow = ((left ^ right) & (left ^ result) & sign_bit) != 0;
            (result, carry, overflow)
        } else {
            let wide = u128::from(left) + u128::from(right);
            let result = (wide as u64) & mask;
            let carry = wide > u128::from(mask);
            let overflow = (!(left ^ right) & (left ^ result) & sign_bit) != 0;
            (result, carry, overflow)
        };
        if set_flags {
            self.set_nzcv(result, carry, overflow, is_64);
        }
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reservation { address: u64, write_version: u64 }


pub(crate) fn sign_extend(value: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((value << shift) as i64) >> shift
}

pub(crate) fn width_mask(is_64: bool) -> u64 {
    if is_64 { u64::MAX } else { u64::from(u32::MAX) }
}

// ESR_EL1 exception class for an AArch64 SVC, plus the mandatory 32-bit
// instruction-length bit. ISS[15:0] carries the SVC immediate.
const ESR_EL1_EC_SVC64: u64 = 0x15u64 << 26;
const ESR_EL1_IL: u64 = 1u64 << 25;

fn shift_operand(value: u64, shift_type: u32, amount: u32, is_64: bool) -> Option<(u64, bool)> {
    let width = if is_64 { 64 } else { 32 };
    if amount >= width {
        return None;
    }
    let mask = width_mask(is_64);
    let value = value & mask;
    if amount == 0 {
        return Some((value, false));
    }

    let (result, carry) = match shift_type {
        0 => (value.wrapping_shl(amount) & mask, ((value >> (width - amount)) & 1) != 0),
        1 => (value >> amount, ((value >> (amount - 1)) & 1) != 0),
        2 => {
            let signed = if is_64 { value as i64 } else { value as u32 as i32 as i64 };
            (((signed >> amount) as u64) & mask, ((value >> (amount - 1)) & 1) != 0)
        }
        3 => {
            let result = if is_64 {
                value.rotate_right(amount)
            } else {
                u64::from((value as u32).rotate_right(amount))
            };
            (result & mask, (result >> (width - 1)) & 1 != 0)
        }
        _ => return None,
    };
    Some((result, carry))
}

pub(crate) fn condition_passed(condition: u32, pstate: u32) -> bool {
    let negative = pstate & (1 << 31) != 0;
    let zero = pstate & (1 << 30) != 0;
    let carry = pstate & (1 << 29) != 0;
    let overflow = pstate & (1 << 28) != 0;
    match condition & 0xf {
        0 => zero,
        1 => !zero,
        2 => carry,
        3 => !carry,
        4 => negative,
        5 => !negative,
        6 => overflow,
        7 => !overflow,
        8 => carry && !zero,
        9 => !carry || zero,
        10 => negative == overflow,
        11 => negative != overflow,
        12 => !zero && negative == overflow,
        13 => zero || negative != overflow,
        14 => true,
        _ => false,
    }
}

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

    pub(crate) fn set_exclusive_reservation(&mut self, address: u64, write_version: u64) {
        self.reservation = Some(Reservation { address, write_version });
    }

    pub(crate) fn take_exclusive_reservation(&mut self) -> Option<(u64, u64)> {
        self.reservation.take().map(|r| (r.address, r.write_version))
    }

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

        // EL0 thread-ID system registers. TPIDR_EL0 is read/write; TPIDRRO_EL0 is read-only.
        // Other system-register encodings remain unsupported and fail closed.
        match instruction & 0xFFFF_FFE0 {
            0xD53B_4200 => { // MRS Xt, NZCV
                let value = u64::from(self.state.pstate & 0xF000_0000);
                self.state.write_general(instruction & 0x1f, value, true, false);
                self.state.pc = next_pc;
                return Ok(None);
            }
            0xD53B_4400 => { // MRS Xt, FPCR
                self.state.write_general(instruction & 0x1f, u64::from(self.state.fpcr), true, false);
                self.state.pc = next_pc;
                return Ok(None);
            }
            0xD53B_4420 => { // MRS Xt, FPSR
                self.state.write_general(instruction & 0x1f, u64::from(self.state.fpsr), true, false);
                self.state.pc = next_pc;
                return Ok(None);
            }
            0xD51B_4200 => { // MSR NZCV, Xt
                let value = self.state.read_general(instruction & 0x1f, true, false) as u32;
                self.state.pstate = (self.state.pstate & 0x0FFF_FFFF) | (value & 0xF000_0000);
                self.state.pc = next_pc;
                return Ok(None);
            }
            0xD51B_4400 => { // MSR FPCR, Xt
                self.state.fpcr = self.state.read_general(instruction & 0x1f, true, false) as u32;
                self.state.pc = next_pc;
                return Ok(None);
            }
            0xD51B_4420 => { // MSR FPSR, Xt
                self.state.fpsr = self.state.read_general(instruction & 0x1f, true, false) as u32;
                self.state.pc = next_pc;
                return Ok(None);
            }
            0xD53B_D040 => { // MRS Xt, TPIDR_EL0
                self.state.write_x(instruction & 0x1f, self.state.tpidr_el0, true);
                self.state.pc = next_pc;
                return Ok(None);
            }
            0xD51B_D040 => { // MSR TPIDR_EL0, Xt
                self.state.tpidr_el0 = self.state.read_general(instruction & 0x1f, true, false);
                self.state.pc = next_pc;
                return Ok(None);
            }
            0xD53B_D060 => { // MRS Xt, TPIDRRO_EL0
                self.state.write_x(instruction & 0x1f, self.state.tpidrro_el0, true);
                self.state.pc = next_pc;
                return Ok(None);
            }
            0xD51B_D060 => return Err(CpuFault::UnsupportedInstruction(instruction)),
            _ => {}
        }

        // SVC #imm16. Preserve the architectural EL1 exception record while
        // retaining the existing host/HLE handoff contract. ELR_EL1 points
        // after SVC; SPSR_EL1 captures the modeled pre-exception PSTATE; and
        // ESR_EL1 carries EC=SVC64, IL=1 and ISS=imm16. Vector entry is separate.
        if instruction & 0xFFE0_001F == 0xD400_0001 {
            let immediate = ((instruction >> 5) & 0xffff) as u16;
            self.state.elr_el1 = next_pc;
            self.state.spsr_el1 = u64::from(self.state.pstate);
            self.state.esr_el1 =
                ESR_EL1_EC_SVC64 | ESR_EL1_IL | u64::from(immediate);
            self.state.pc = next_pc;
            return Ok(Some(CpuExit::SupervisorCall { immediate }));
        }
        if instruction == 0xD503_201F { // NOP
            self.state.pc = next_pc;
            return Ok(None);
        }
        if instruction == 0xD440_0000 { // HLT #0
            self.state.pc = next_pc;
            return Ok(Some(CpuExit::Halted));
        }

        // B / BL immediate.
        if instruction & 0x7C00_0000 == 0x1400_0000 {
            let immediate = sign_extend(u64::from(instruction & 0x03ff_ffff), 26) * 4;
            let target = if immediate >= 0 {
                pc.checked_add(immediate as u64)
            } else {
                pc.checked_sub(immediate.unsigned_abs())
            }.ok_or(CpuFault::AddressOverflow)?;
            if instruction & 0x8000_0000 != 0 {
                self.state.x[30] = next_pc;
            }
            self.state.pc = target;
            self.reservation = None;
            return Ok(None);
        }

        // B.cond.
        if instruction & 0xFF00_0010 == 0x5400_0000 {
            let condition = instruction & 0xf;
            if condition_passed(condition, self.state.pstate) {
                let immediate = sign_extend(u64::from((instruction >> 5) & 0x7ffff), 19) * 4;
                self.state.pc = if immediate >= 0 {
                    pc.checked_add(immediate as u64)
                } else {
                    pc.checked_sub(immediate.unsigned_abs())
                }.ok_or(CpuFault::AddressOverflow)?;
                self.reservation = None;
            } else {
                self.state.pc = next_pc;
            }
            return Ok(None);
        }

        // CBZ / CBNZ Wt/Xt.
        if instruction & 0x7E00_0000 == 0x3400_0000 {
            let is_64 = instruction >> 31 != 0;
            let nonzero = instruction & (1 << 24) != 0;
            let register = instruction & 0x1f;
            let value = self.state.read_general(register, is_64, false);
            let take = if nonzero { value != 0 } else { value == 0 };
            if take {
                let immediate = sign_extend(u64::from((instruction >> 5) & 0x7ffff), 19) * 4;
                self.state.pc = if immediate >= 0 {
                    pc.checked_add(immediate as u64)
                } else {
                    pc.checked_sub(immediate.unsigned_abs())
                }.ok_or(CpuFault::AddressOverflow)?;
                self.reservation = None;
            } else {
                self.state.pc = next_pc;
            }
            return Ok(None);
        }

        // TBZ / TBNZ Xt, #bit, label.
        if instruction & 0x7E00_0000 == 0x3600_0000 {
            let bit = (((instruction >> 31) & 1) << 5) | ((instruction >> 19) & 0x1f);
            let nonzero = instruction & (1 << 24) != 0;
            let register = instruction & 0x1f;
            let value = self.state.read_general(register, true, false);
            let set = (value & (1u64 << bit)) != 0;
            if set == nonzero {
                let immediate = sign_extend(u64::from((instruction >> 5) & 0x3fff), 14) * 4;
                self.state.pc = if immediate >= 0 {
                    pc.checked_add(immediate as u64)
                } else {
                    pc.checked_sub(immediate.unsigned_abs())
                }.ok_or(CpuFault::AddressOverflow)?;
                self.reservation = None;
            } else {
                self.state.pc = next_pc;
            }
            return Ok(None);
        }

        // BR, BLR and RET.
        let register_branch = instruction & 0xFFFF_FC1F;
        if register_branch == 0xD61F_0000
            || register_branch == 0xD63F_0000
            || register_branch == 0xD65F_0000
        {
            let register = (instruction >> 5) & 0x1f;
            let target = self.state.read_general(register, true, false);
            if target & 3 != 0 {
                return Err(CpuFault::MisalignedProgramCounter);
            }
            if register_branch == 0xD63F_0000 {
                self.state.x[30] = next_pc;
            }
            self.state.pc = target;
            self.reservation = None;
            return Ok(None);
        }

        // ADR / ADRP.
        if instruction & 0x1F00_0000 == 0x1000_0000 {
            let immediate = (((instruction >> 5) & 0x7ffff) << 2)
                | ((instruction >> 29) & 0x3);
            let displacement = sign_extend(u64::from(immediate), 21);
            let page_relative = instruction & 0x8000_0000 != 0;
            let base = if page_relative { pc & !0xfff } else { pc };
            let scaled = if page_relative {
                displacement.checked_mul(4096).ok_or(CpuFault::AddressOverflow)?
            } else {
                displacement
            };
            let result = if scaled >= 0 {
                base.checked_add(scaled as u64)
            } else {
                base.checked_sub(scaled.unsigned_abs())
            }.ok_or(CpuFault::AddressOverflow)?;
            self.state.write_x(instruction & 0x1f, result, true);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // MOVN / MOVZ / MOVK Wd/Xd, #imm16, LSL #shift.
        let move_wide = instruction & 0x7F80_0000;
        if move_wide == 0x1280_0000
            || move_wide == 0x5280_0000
            || move_wide == 0x7280_0000
        {
            let is_64 = instruction >> 31 != 0;
            let halfword = (instruction >> 21) & 3;
            if !is_64 && halfword > 1 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let shift = halfword * 16;
            let lane_mask = 0xffffu64 << shift;
            let immediate = u64::from((instruction >> 5) & 0xffff) << shift;
            let value = match move_wide {
                0x1280_0000 => !immediate,
                0x5280_0000 => immediate,
                0x7280_0000 => {
                    let previous = self.state.read_general(instruction & 0x1f, is_64, false);
                    (previous & !lane_mask) | immediate
                }
                _ => unreachable!(),
            };
            self.state.write_x(instruction & 0x1f, value, is_64);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // ADD/SUB (immediate), including W/X and flag-setting variants.
        if instruction & 0x1F00_0000 == 0x1100_0000 {
            let is_64 = instruction >> 31 != 0;
            let subtract = instruction & (1 << 30) != 0;
            let set_flags = instruction & (1 << 29) != 0;
            let shift = if instruction & (1 << 22) != 0 { 12 } else { 0 };
            let immediate = u64::from((instruction >> 10) & 0xfff) << shift;
            let source_register = (instruction >> 5) & 0x1f;
            let destination = instruction & 0x1f;
            let left = self.state.read_general(source_register, is_64, true);
            let result = self.state.arithmetic(left, immediate, is_64, subtract, set_flags);
            self.state.write_general(destination, result, is_64, !set_flags);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // MADD / MSUB (32-bit and 64-bit). Ra uses ordinary X/W register
        // semantics (register 31 is XZR/WZR); these instructions do not set NZCV.
        if instruction & 0x7FE0_0000 == 0x1B00_0000 {
            let is_64 = instruction >> 31 != 0;
            let subtract = instruction & (1 << 15) != 0;
            let rm = (instruction >> 16) & 0x1f;
            let ra = (instruction >> 10) & 0x1f;
            let rn = (instruction >> 5) & 0x1f;
            let rd = instruction & 0x1f;
            let left = self.state.read_general(rn, is_64, false);
            let right = self.state.read_general(rm, is_64, false);
            let addend = self.state.read_general(ra, is_64, false);
            let product = if is_64 {
                left.wrapping_mul(right)
            } else {
                u64::from((left as u32).wrapping_mul(right as u32))
            };
            let result = if subtract { addend.wrapping_sub(product) } else { addend.wrapping_add(product) };
            self.state.write_x(rd, result, is_64);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // ADD/SUB (shifted register).
        if instruction & 0x1F20_0000 == 0x0B00_0000 {
            let is_64 = instruction >> 31 != 0;
            let subtract = instruction & (1 << 30) != 0;
            let set_flags = instruction & (1 << 29) != 0;
            let shift_type = (instruction >> 22) & 3;
            if instruction & (1 << 21) != 0 || shift_type == 3 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let shift = (instruction >> 10) & 0x3f;
            let left = self.state.read_general((instruction >> 5) & 0x1f, is_64, false);
            let right = self.state.read_general((instruction >> 16) & 0x1f, is_64, false);
            let Some((right, _)) = shift_operand(right, shift_type, shift, is_64) else {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            };
            let result = self.state.arithmetic(left, right, is_64, subtract, set_flags);
            self.state.write_general(instruction & 0x1f, result, is_64, false);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // AND/ORR/EOR/ANDS (shifted register), including inverted operand.
        if instruction & 0x1F00_0000 == 0x0A00_0000 {
            let is_64 = instruction >> 31 != 0;
            let opc = (instruction >> 29) & 3;
            let shift_type = (instruction >> 22) & 3;
            let invert = instruction & (1 << 21) != 0;
            let shift = (instruction >> 10) & 0x3f;
            let left = self.state.read_general((instruction >> 5) & 0x1f, is_64, false);
            let right_source = self.state.read_general((instruction >> 16) & 0x1f, is_64, false);
            let Some((mut right, carry)) = shift_operand(right_source, shift_type, shift, is_64) else {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            };
            let mask = width_mask(is_64);
            if invert {
                right = !right & mask;
            }
            let result = match opc {
                0 => left & right,
                1 => left | right,
                2 => left ^ right,
                3 => left & right,
                _ => unreachable!(),
            } & mask;
            if opc == 3 {
                self.state.set_nzcv(result, carry, false, is_64);
            }
            self.state.write_general(instruction & 0x1f, result, is_64, false);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // Extended Step 7a AArch64 encodings (bitmask/bitfield/EXTR, extended
        // ADD/SUB, ADC/SBC, CCMN/CCMP, UDIV/SDIV/shifts/1-src, 64-bit mul-high,
        // barriers/hints/DC ZVA/counters, signed loads, LDNP/STNP, SIMD/FP
        // load/store, and full acquire/release/exclusive).
        if crate::a64_ext::try_execute_ext(self, memory, instruction, next_pc)? {
            return Ok(None);
        }
        if crate::a64_simd_lse::try_execute_simd_lse(self, memory, instruction, next_pc)? {
            return Ok(None);
        }

        // LDR literal W/X and LDRSW X.
        if instruction & 0x3B00_0000 == 0x1800_0000 {
            if instruction & (1 << 26) != 0 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let opc = (instruction >> 30) & 3;
            if opc == 3 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let register = instruction & 0x1f;
            let immediate = sign_extend(u64::from((instruction >> 5) & 0x7ffff), 19) * 4;
            let address = if immediate >= 0 {
                pc.checked_add(immediate as u64)
            } else {
                pc.checked_sub(immediate.unsigned_abs())
            }.ok_or(CpuFault::AddressOverflow)?;
            let size = if opc == 0 { 4 } else { 8 };
            if opc == 2 { // LDRSW Xt reads one signed 32-bit word.
                let mut bytes = [0u8; 4];
                memory.read(address, &mut bytes).map_err(CpuFault::Memory)?;
                let value = i32::from_le_bytes(bytes) as i64 as u64;
                self.state.write_general(register, value, true, false);
            } else {
                let mut bytes = [0u8; 8];
                memory.read(address, &mut bytes[..size]).map_err(CpuFault::Memory)?;
                let value = u64::from_le_bytes(bytes);
                self.state.write_general(register, value, size == 8, false);
            }
            self.state.pc = next_pc;
            return Ok(None);
        }

        // LDP/STP W/X register pairs with signed scaled offset, pre-index
        // and post-index addressing. Non-temporal and SIMD pairs are rejected.
        if instruction & 0x3A00_0000 == 0x2800_0000 {
            if instruction & (1 << 26) != 0 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let opc = (instruction >> 30) & 3;
            if opc == 3 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let mode = (instruction >> 23) & 3;
            if mode == 0 { // STNP/LDNP are not implemented in this stage.
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let is_load = instruction & (1 << 22) != 0;
            if opc == 1 && !is_load { // STGP/reserved pair variant is not implemented.
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let size = if opc == 2 { 8usize } else { 4usize };
            let offset = sign_extend(u64::from((instruction >> 15) & 0x7f), 7)
                .checked_mul(size as i64)
                .ok_or(CpuFault::AddressOverflow)?;
            let base_register = (instruction >> 5) & 0x1f;
            let first_register = instruction & 0x1f;
            let second_register = (instruction >> 10) & 0x1f;
            let writeback = mode == 1 || mode == 3;
            if writeback
                && (base_register == first_register || base_register == second_register)
            {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            if is_load && first_register == second_register {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }

            let base = self.state.read_general(base_register, true, true);
            let updated_base = if offset >= 0 {
                base.checked_add(offset as u64)
            } else {
                base.checked_sub(offset.unsigned_abs())
            }.ok_or(CpuFault::AddressOverflow)?;
            let address = if mode == 1 { base } else { updated_base };
            let total_size = size * 2;
            address.checked_add(total_size as u64).ok_or(CpuFault::AddressOverflow)?;

            if is_load {
                let mut bytes = [0u8; 16];
                memory.read(address, &mut bytes[..total_size]).map_err(CpuFault::Memory)?;
                let mut first_bytes = [0u8; 8];
                let mut second_bytes = [0u8; 8];
                first_bytes[..size].copy_from_slice(&bytes[..size]);
                second_bytes[..size].copy_from_slice(&bytes[size..total_size]);
                let mut first = u64::from_le_bytes(first_bytes);
                let mut second = u64::from_le_bytes(second_bytes);
                if opc == 1 { // LDPSW sign-extends each loaded 32-bit word.
                    first = (first as u32 as i32 as i64) as u64;
                    second = (second as u32 as i32 as i64) as u64;
                }
                let destination_is_64 = opc != 0;
                self.state.write_general(first_register, first, destination_is_64, false);
                self.state.write_general(second_register, second, destination_is_64, false);
            } else {
                let first = self.state.read_general(first_register, opc == 2, false);
                let second = self.state.read_general(second_register, opc == 2, false);
                let mut bytes = [0u8; 16];
                bytes[..size].copy_from_slice(&first.to_le_bytes()[..size]);
                bytes[size..total_size].copy_from_slice(&second.to_le_bytes()[..size]);
                memory.write(address, &bytes[..total_size]).map_err(CpuFault::Memory)?;
            }

            if writeback {
                self.state.write_general(base_register, updated_base, true, true);
            }
            self.state.pc = next_pc;
            return Ok(None);
        }

        // LDR/STR register-offset forms. Only the architecturally defined
        // UXTW, UXTX, SXTW and SXTX index extensions are accepted.
        if instruction & 0x3B20_0C00 == 0x3820_0800 {
            if instruction & (1 << 26) != 0 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let size_log2 = (instruction >> 30) & 3;
            let size = 1usize << size_log2;
            let opc = (instruction >> 22) & 3;
            if (opc == 2 && size == 8) || (opc == 3 && size >= 4) {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let option = (instruction >> 13) & 7;
            let index_register = (instruction >> 16) & 0x1f;
            let index = self.state.read_general(index_register, true, false);
            let extended = match option {
                2 => u64::from(index as u32),
                3 => index,
                6 => (index as u32 as i32 as i64) as u64,
                7 => index,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let scaled = if instruction & (1 << 12) != 0 {
                extended.wrapping_shl(size_log2)
            } else {
                extended
            };
            let offset = if option == 6 || option == 7 {
                scaled as i64
            } else {
                i64::try_from(scaled).map_err(|_| CpuFault::AddressOverflow)?
            };
            let base_register = (instruction >> 5) & 0x1f;
            let base = self.state.read_general(base_register, true, true);
            let address = if offset >= 0 {
                base.checked_add(offset as u64)
            } else {
                base.checked_sub(offset.unsigned_abs())
            }.ok_or(CpuFault::AddressOverflow)?;
            let register = instruction & 0x1f;
            if opc == 0 {
                let value = self.state.read_general(register, true, false);
                memory.write(address, &value.to_le_bytes()[..size]).map_err(CpuFault::Memory)?;
            } else {
                let mut bytes = [0u8; 8];
                memory.read(address, &mut bytes[..size]).map_err(CpuFault::Memory)?;
                let mut value = u64::from_le_bytes(bytes);
                if opc == 2 || opc == 3 {
                    value = sign_extend(value, (size * 8) as u32) as u64;
                }
                let destination_is_64 = opc == 2 || (opc == 1 && size == 8);
                self.state.write_general(register, value, destination_is_64, false);
            }
            self.state.pc = next_pc;
            return Ok(None);
        }

        // LDUR/STUR and unscaled/pre-index/post-index immediate loads/stores.
        // Unprivileged mode and unsupported SIMD/PRFM forms fail closed.
        if instruction & 0x3B20_0000 == 0x3800_0000 {
            if instruction & (1 << 26) != 0 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let size = 1usize << ((instruction >> 30) & 3);
            let opc = (instruction >> 22) & 3;
            // opc=2/3 are signed loads to X/W. A 64-bit memory
            // access cannot be sign-extended into X; that encoding is reserved.
            if (opc == 2 && size == 8) || (opc == 3 && size >= 4) {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let mode = (instruction >> 10) & 3;
            if mode == 2 { // LDTR/STTR unprivileged form.
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }

            let is_store = opc == 0;
            let signed_to_x = opc == 2;
            let signed_to_w = opc == 3;
            let register = instruction & 0x1f;
            let base_register = (instruction >> 5) & 0x1f;
            let writeback = mode == 1 || mode == 3;
            if writeback && base_register == register {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }

            let base = self.state.read_general(base_register, true, true);
            let offset = sign_extend(u64::from((instruction >> 12) & 0x1ff), 9);
            let updated_base = if offset >= 0 {
                base.checked_add(offset as u64)
            } else {
                base.checked_sub(offset.unsigned_abs())
            }.ok_or(CpuFault::AddressOverflow)?;
            let address = if mode == 1 { base } else { updated_base };

            if is_store {
                let value = self.state.read_general(register, true, false);
                let bytes = value.to_le_bytes();
                memory.write(address, &bytes[..size]).map_err(CpuFault::Memory)?;
            } else {
                let mut bytes = [0u8; 8];
                memory.read(address, &mut bytes[..size]).map_err(CpuFault::Memory)?;
                let mut value = u64::from_le_bytes(bytes);
                if signed_to_x || signed_to_w {
                    let bits = (size * 8) as u32;
                    value = sign_extend(value, bits) as u64;
                }
                let destination_is_64 = signed_to_x || (!signed_to_w && size == 8);
                self.state.write_general(register, value, destination_is_64, false);
            }

            if writeback {
                self.state.write_general(base_register, updated_base, true, true);
            }
            self.state.pc = next_pc;
            return Ok(None);
        }

        // Scalar FCVT precision conversion: binary64 D -> binary32 S,
        // and binary32 S -> binary64 D.
        let scalar_fcvt_d_to_s = instruction & 0xFFFF_FC00 == 0x1E62_4000;
        let scalar_fcvt_s_to_d = instruction & 0xFFFF_FC00 == 0x1E22_C000;
        if scalar_fcvt_d_to_s || scalar_fcvt_s_to_d {
            let (source_bits, destination_bits) = if scalar_fcvt_d_to_s {
                (64, 32)
            } else {
                (32, 64)
            };
            let source = ((instruction >> 5) & 0x1f) as usize;
            let destination = (instruction & 0x1f) as usize;
            let operand = self.state.v.read_lane(source, source_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let (result, exception_flags) = crate::a64_fp::scalar_convert_precision(
                operand,
                source_bits,
                destination_bits,
                self.state.fpcr,
            ).map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.v.write_raw(destination, u128::from(result))
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.fpsr |= exception_flags;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // Scalar FRINTN/A/P/M/Z/I/X, preserving the S/D payload format.
        let scalar_frint_opcode = instruction & 0xFF3F_FC00;
        let scalar_frint_mode = match scalar_frint_opcode {
            0x1E24_4000 => Some((crate::a64_fp::ScalarFpToIntRounding::NearestTiesEven, false)),
            0x1E26_4000 => Some((crate::a64_fp::ScalarFpToIntRounding::NearestTiesAway, false)),
            0x1E24_C000 => Some((crate::a64_fp::ScalarFpToIntRounding::TowardPositiveInfinity, false)),
            0x1E25_4000 => Some((crate::a64_fp::ScalarFpToIntRounding::TowardNegativeInfinity, false)),
            0x1E25_C000 => Some((crate::a64_fp::ScalarFpToIntRounding::TowardZero, false)),
            0x1E27_C000 | 0x1E27_4000 => {
                let rounding = match (self.state.fpcr >> 22) & 3 {
                    0 => crate::a64_fp::ScalarFpToIntRounding::NearestTiesEven,
                    1 => crate::a64_fp::ScalarFpToIntRounding::TowardPositiveInfinity,
                    2 => crate::a64_fp::ScalarFpToIntRounding::TowardNegativeInfinity,
                    3 => crate::a64_fp::ScalarFpToIntRounding::TowardZero,
                    _ => unreachable!(),
                };
                Some((rounding, scalar_frint_opcode == 0x1E27_4000))
            }
            _ => None,
        };
        if let Some((rounding, signal_inexact)) = scalar_frint_mode {
            let element_bits = match (instruction >> 22) & 3 {
                0 => 32,
                1 => 64,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let source = ((instruction >> 5) & 0x1f) as usize;
            let destination = (instruction & 0x1f) as usize;
            let operand = self.state.v.read_raw(source)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let (result, exception_flags) = crate::a64_fp::scalar_round_to_integral(
                operand,
                element_bits,
                rounding,
                self.state.fpcr,
                signal_inexact,
            ).map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.v.write_raw(destination, u128::from(result))
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.fpsr |= exception_flags;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // Scalar FP-to-integer conversion, S/D to W/X.
        let scalar_fcvtns = instruction & 0x5F3F_FC00 == 0x1E20_0000;
        let scalar_fcvtnu = instruction & 0x5F3F_FC00 == 0x1E21_0000;
        let scalar_fcvtas = instruction & 0x5F3F_FC00 == 0x1E24_0000;
        let scalar_fcvtau = instruction & 0x5F3F_FC00 == 0x1E25_0000;
        let scalar_fcvtps = instruction & 0x5F3F_FC00 == 0x1E28_0000;
        let scalar_fcvtpu = instruction & 0x5F3F_FC00 == 0x1E29_0000;
        let scalar_fcvtms = instruction & 0x5F3F_FC00 == 0x1E30_0000;
        let scalar_fcvtmu = instruction & 0x5F3F_FC00 == 0x1E31_0000;
        let scalar_fcvtzs = instruction & 0x5F3F_FC00 == 0x1E38_0000;
        let scalar_fcvtzu = instruction & 0x5F3F_FC00 == 0x1E39_0000;
        if scalar_fcvtns || scalar_fcvtnu || scalar_fcvtas || scalar_fcvtau
            || scalar_fcvtps || scalar_fcvtpu || scalar_fcvtms || scalar_fcvtmu
            || scalar_fcvtzs || scalar_fcvtzu {
            let integer_bits = if instruction >> 31 != 0 { 64 } else { 32 };
            let element_bits = match (instruction >> 22) & 3 {
                0 => 32,
                1 => 64,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let signed = scalar_fcvtns || scalar_fcvtas || scalar_fcvtps
                || scalar_fcvtms || scalar_fcvtzs;
            let rounding = if scalar_fcvtns || scalar_fcvtnu {
                crate::a64_fp::ScalarFpToIntRounding::NearestTiesEven
            } else if scalar_fcvtas || scalar_fcvtau {
                crate::a64_fp::ScalarFpToIntRounding::NearestTiesAway
            } else if scalar_fcvtps || scalar_fcvtpu {
                crate::a64_fp::ScalarFpToIntRounding::TowardPositiveInfinity
            } else if scalar_fcvtms || scalar_fcvtmu {
                crate::a64_fp::ScalarFpToIntRounding::TowardNegativeInfinity
            } else {
                crate::a64_fp::ScalarFpToIntRounding::TowardZero
            };
            let source = (instruction >> 5) & 0x1f;
            let destination = instruction & 0x1f;
            let operand = self.state.v.read_raw(source as usize)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let (result, exception_flags) = crate::a64_fp::scalar_fp_to_int_with_rounding(
                operand,
                element_bits,
                integer_bits,
                signed,
                rounding,
                self.state.fpcr,
            ).map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.write_general(destination, result, integer_bits == 64, false);
            self.state.fpsr |= exception_flags;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // SCVTF/UCVTF scalar integer-to-FP conversion, binary32/binary64.
        // The integer-only helper honors FPCR.RMode[23:22]; other controls fail closed.
        if instruction & 0x7F20_FC00 == 0x1E20_0000 {
            let operation = (instruction >> 16) & 0x1f;
            if operation == 0x02 || operation == 0x03 {
                let integer_bits = if instruction >> 31 != 0 { 64 } else { 32 };
                let element_bits = match (instruction >> 22) & 3 {
                    0 => 32,
                    1 => 64,
                    _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
                };
                let signed = operation == 0x02;
                let source = (instruction >> 5) & 0x1f;
                let destination = (instruction & 0x1f) as usize;
                let integer = self.state.read_general(source, integer_bits == 64, false);
                let (result, exception_flags) = crate::a64_fp::scalar_int_to_fp(
                    integer,
                    integer_bits,
                    signed,
                    element_bits,
                    self.state.fpcr,
                ).map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                self.state.v.write_raw(destination, u128::from(result))
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                self.state.fpsr |= exception_flags;
                self.state.pc = next_pc;
                return Ok(None);
            }
        }

        // AdvSIMD count-leading-bit operations (CLZ and CLS).
        // U selects CLZ (U=1) or CLS (U=0); size selects 8/16/32-bit lanes.
        let simd_count_leading = instruction & 0xBF3F_FC00;
        let simd_count_op = match simd_count_leading {
            0x2E20_4800 => Some(0u8), // CLZ
            0x0E20_4800 => Some(1u8), // CLS
            _ => None,
        };
        if let Some(operation) = simd_count_op {
            let q = (instruction >> 30) & 1;
            let size = (instruction >> 22) & 3;
            if size == 3 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let element_bits = 8u32 << size;
            let data_bits = if q == 0 { 64u32 } else { 128u32 };
            let lane_count = data_bits / element_bits;
            let destination = (instruction & 0x1f) as usize;
            let source = ((instruction >> 5) & 0x1f) as usize;
            // Snapshot Vn before any destination update; Vd may alias Vn.
            let operand = self.state.v.read_raw(source)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            let element_mask = if element_bits == 32 {
                u32::MAX
            } else {
                (1u32 << element_bits) - 1
            };
            let mut result = 0u128;
            for lane in 0..lane_count {
                let shift = (lane * element_bits) as usize;
                let value = ((operand >> shift) as u32) & element_mask;
                let count = if operation == 0 {
                    // CLZ: ignore the zero-extension bits in the 32-bit working lane.
                    value.leading_zeros() - (32 - element_bits)
                } else {
                    // CLS: count bits following the sign bit that repeat that sign.
                    let sign = (value >> (element_bits - 1)) & 1;
                    let extended = if sign == 0 { value } else { value | !element_mask };
                    let leading = if sign == 0 {
                        extended.leading_zeros()
                    } else {
                        extended.leading_ones()
                    };
                    leading - (32 - element_bits) - 1
                };
                result |= u128::from(count) << shift;
            }
            if q == 0 {
                result &= u128::from(u64::MAX);
            }
            self.state.v.write_raw(destination, result)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // AdvSIMD one-source vector operations (NOT, RBIT, CNT and REV16/32/64).
        // The Q bit selects 64-bit or 128-bit vector width.
        let simd_unary = instruction & 0xBFFF_FC00;
        let simd_unary_op = match simd_unary {
            0x2E20_5800 => Some(0u8), // NOT (MVN alias)
            0x2E60_5800 => Some(1u8), // RBIT
            0x0E20_5800 => Some(2u8), // CNT
            0x0E20_1800 => Some(3u8), // REV16.B
            0x2E20_0800 => Some(4u8), // REV32.B
            0x2E60_0800 => Some(5u8), // REV32.H
            0x0E20_0800 => Some(6u8), // REV64.B
            0x0E60_0800 => Some(7u8), // REV64.H
            0x0EA0_0800 => Some(8u8), // REV64.S
            _ => None,
        };
        if let Some(operation) = simd_unary_op {
            let q = (instruction >> 30) & 1;
            let destination = (instruction & 0x1f) as usize;
            let source = ((instruction >> 5) & 0x1f) as usize;
            // Snapshot the source before writing Vd; source and destination
            // are allowed to name the same SIMD register.
            let operand = self.state.v.read_raw(source)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            let active_bytes = if q == 0 { 8usize } else { 16usize };
            let result = match operation {
                0 => !operand,
                1 => {
                    let mut reversed = 0u128;
                    for byte_index in 0..active_bytes {
                        let byte = (operand >> (byte_index * 8)) as u8;
                        reversed |= u128::from(byte.reverse_bits()) << (byte_index * 8);
                    }
                    reversed
                }
                2 => {
                    let mut counts = 0u128;
                    for byte_index in 0..active_bytes {
                        let byte = (operand >> (byte_index * 8)) as u8;
                        counts |= u128::from(byte.count_ones() as u8) << (byte_index * 8);
                    }
                    counts
                }
                3..=8 => {
                    let element_bits = 8usize << ((instruction >> 22) & 3);
                    let container_bits = match operation {
                        3 => 16usize,
                        4 | 5 => 32usize,
                        6..=8 => 64usize,
                        _ => unreachable!(),
                    };
                    let elements_per_container = container_bits / element_bits;
                    let active_bits = active_bytes * 8;
                    let element_mask = (1u128 << element_bits) - 1;
                    let mut reversed = 0u128;
                    for container_start in (0..active_bits).step_by(container_bits) {
                        for element in 0..elements_per_container {
                            let source_shift = container_start + element * element_bits;
                            let destination_shift = container_start
                                + (elements_per_container - 1 - element) * element_bits;
                            let value = (operand >> source_shift) & element_mask;
                            reversed |= value << destination_shift;
                        }
                    }
                    reversed
                }
                _ => unreachable!(),
            };
            let result = if q == 0 {
                result & u128::from(u64::MAX)
            } else {
                result
            };
            self.state.v.write_raw(destination, result)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // AdvSIMD integer logical AND/ORR/EOR (three-same).
        let simd_logical = instruction & 0xBFC0_FC00;
        let simd_logical_op = match simd_logical {
            0x0E00_1C00 => Some(0u8), // AND
            0x0E40_1C00 => Some(1u8), // BIC
            0x0E80_1C00 => Some(2u8), // ORR
            0x0EC0_1C00 => Some(3u8), // ORN
            0x2E00_1C00 => Some(4u8), // EOR
            0x2E40_1C00 => Some(5u8), // BSL
            0x2E80_1C00 => Some(6u8), // BIT
            0x2EC0_1C00 => Some(7u8), // BIF
            _ => None,
        };
        if let Some(operation) = simd_logical_op {
            let q = (instruction >> 30) & 1;
            let destination = (instruction & 0x1f) as usize;
            let first = ((instruction >> 5) & 0x1f) as usize;
            let second = ((instruction >> 16) & 0x1f) as usize;
            // Snapshot both operands before writing Vd; all three registers
            // may legally alias one another.
            let lhs = self.state.v.read_raw(first)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            let rhs = self.state.v.read_raw(second)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            let result = match operation {
                0 => lhs & rhs,
                1 => lhs & !rhs,
                2 => lhs | rhs,
                3 => lhs | !rhs,
                4 => lhs ^ rhs,
                // BSL uses the original destination as its bit mask:
                // select Vn where Vd was 1, otherwise select Vm.
                5 => {
                    let old_destination = self.state.v.read_raw(destination)
                        .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                    rhs ^ ((rhs ^ lhs) & old_destination)
                }
                // BIT inserts Vn into Vd wherever Vm has a 1 bit.
                6 => {
                    let old_destination = self.state.v.read_raw(destination)
                        .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                    old_destination ^ ((old_destination ^ lhs) & rhs)
                }
                // BIF inserts Vn into Vd wherever Vm has a 0 bit.
                7 => {
                    let old_destination = self.state.v.read_raw(destination)
                        .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                    old_destination ^ ((old_destination ^ lhs) & !rhs)
                }
                _ => unreachable!(),
            };
            let result = if q == 0 {
                result & u128::from(u64::MAX)
            } else {
                result
            };
            self.state.v.write_raw(destination, result)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // AdvSIMD integer ADD/SUB (three-same) across 8/16/32/64-bit lanes.
        let simd_three_same = instruction & 0xBF20_FC00;
        let simd_add = simd_three_same == 0x0E20_8400;
        let simd_sub = simd_three_same == 0x2E20_8400;
        if simd_add || simd_sub {
            let q = (instruction >> 30) & 1;
            let size = (instruction >> 22) & 3;
            // A 64-bit lane has no Q=0 .1D arithmetic arrangement.
            if q == 0 && size == 3 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let element_bits = 8u32 << size;
            let lane_count = (if q == 0 { 64 } else { 128 }) / element_bits;
            let destination = (instruction & 0x1f) as usize;
            let first = ((instruction >> 5) & 0x1f) as usize;
            let second = ((instruction >> 16) & 0x1f) as usize;

            // Snapshot all source lanes before writing Vd: AdvSIMD permits
            // destructive overlap (Vd may equal Vn or Vm).
            let mut lhs_lanes = [0u128; 16];
            let mut rhs_lanes = [0u128; 16];
            for lane in 0..lane_count {
                lhs_lanes[lane as usize] = self.state.v.read_lane(first, element_bits, lane as usize)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                rhs_lanes[lane as usize] = self.state.v.read_lane(second, element_bits, lane as usize)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            }

            // Every supported lane is written. Clearing first also models
            // the architectural upper-half zeroing for Q=0 arrangements.
            self.state.v.write_raw(destination, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            for lane in 0..lane_count {
                let lhs = lhs_lanes[lane as usize];
                let rhs = rhs_lanes[lane as usize];
                let result = if simd_add {
                    lhs.wrapping_add(rhs)
                } else {
                    lhs.wrapping_sub(rhs)
                };
                self.state.v.write_lane(destination, element_bits, lane as usize, result)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            }
            self.state.pc = next_pc;
            return Ok(None);
        }

        // Scalar FMAX/FMIN and numeric FMAXNM/FMINNM.
        let scalar_fmax = instruction & 0xFF20_FC00 == 0x1E20_4800;
        let scalar_fmin = instruction & 0xFF20_FC00 == 0x1E20_5800;
        let scalar_fmaxnm = instruction & 0xFF20_FC00 == 0x1E20_6800;
        let scalar_fminnm = instruction & 0xFF20_FC00 == 0x1E20_7800;
        if scalar_fmax || scalar_fmin || scalar_fmaxnm || scalar_fminnm {
            let element_bits = match (instruction >> 22) & 3 {
                0 => 32,
                1 => 64,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let destination = (instruction & 0x1f) as usize;
            let first = ((instruction >> 5) & 0x1f) as usize;
            let second = ((instruction >> 16) & 0x1f) as usize;
            let lhs = self.state.v.read_lane(first, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let rhs = self.state.v.read_lane(second, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let (result, exception_flags) = if scalar_fmaxnm || scalar_fminnm {
                crate::a64_fp::scalar_min_max_number(
                    lhs,
                    rhs,
                    element_bits,
                    self.state.fpcr,
                    scalar_fmaxnm,
                )
            } else {
                crate::a64_fp::scalar_min_max(
                    lhs,
                    rhs,
                    element_bits,
                    self.state.fpcr,
                    scalar_fmax,
                ).map(|value| (value, 0))
            }.map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.v.write_raw(destination, u128::from(result))
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.fpsr |= exception_flags;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // FMOV (scalar, immediate) S/D. Expand the compact immediate to
        // exact IEEE bits; this path performs no host floating-point arithmetic.
        if instruction & 0xFF20_1FE0 == 0x1E20_1000 {
            let element_bits = match (instruction >> 22) & 3 {
                0 => 32,
                1 => 64,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let destination = (instruction & 0x1f) as usize;
            let immediate = ((instruction >> 13) & 0xff) as u8;
            let value = crate::a64_fp::scalar_fmov_immediate(immediate, element_bits)
                .ok_or(CpuFault::UnsupportedInstruction(instruction))?;
            self.state.v.write_raw(destination, u128::from(value))
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // FCSEL (scalar S/D): select raw FP register bits using PSTATE condition flags.
        if instruction & 0xFF20_0C00 == 0x1E20_0C00 {
            let element_bits = match (instruction >> 22) & 3 {
                0 => 32,
                1 => 64,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let destination = (instruction & 0x1f) as usize;
            let first = ((instruction >> 5) & 0x1f) as usize;
            let second = ((instruction >> 16) & 0x1f) as usize;
            let condition = (instruction >> 12) & 0xf;
            // In A64, NV (1111) is treated as always true for ConditionHolds.
            let selected_register = if condition == 0xf || condition_passed(condition, self.state.pstate) {
                first
            } else {
                second
            };
            let value = self.state.v.read_lane(selected_register, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            self.state.v.write_raw(destination, u128::from(value))
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // CSEL, CSINC, CSINV and CSNEG W/X variants.
        if instruction & 0x1FE0_0000 == 0x1A80_0000 {
            let is_64 = instruction >> 31 != 0;
            let invert_or_negate = instruction & (1 << 30) != 0;
            let increment_or_negate = instruction & (1 << 10) != 0;
            if instruction & (1 << 11) != 0 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let condition = (instruction >> 12) & 0xf;
            let first_register = (instruction >> 5) & 0x1f;
            let second_register = (instruction >> 16) & 0x1f;
            let destination = instruction & 0x1f;
            let value = if condition_passed(condition, self.state.pstate) {
                self.state.read_general(first_register, is_64, false)
            } else {
                let source = self.state.read_general(second_register, is_64, false);
                let result = if invert_or_negate {
                    if increment_or_negate { source.wrapping_neg() } else { !source }
                } else if increment_or_negate {
                    source.wrapping_add(1)
                } else {
                    source
                };
                result & width_mask(is_64)
            };
            self.state.write_general(destination, value, is_64, false);
            self.state.pc = next_pc;
            return Ok(None);
        }

        // LDR/STR unsigned-immediate for byte, halfword, word and doubleword.
        if instruction & 0x3B00_0000 == 0x3900_0000 {
            let size_log2 = (instruction >> 30) & 3;
            let size = 1usize << size_log2;
            let opc = (instruction >> 22) & 3;
            if opc > 1 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let base = self.state.read_general((instruction >> 5) & 0x1f, true, true);
            let offset = u64::from((instruction >> 10) & 0xfff)
                .checked_mul(size as u64)
                .ok_or(CpuFault::AddressOverflow)?;
            let address = base.checked_add(offset).ok_or(CpuFault::AddressOverflow)?;
            let register = instruction & 0x1f;
            if opc == 0 {
                let mut bytes = [0u8; 8];
                let value = self.state.read_general(register, true, false);
                bytes[..size].copy_from_slice(&value.to_le_bytes()[..size]);
                memory.write(address, &bytes[..size]).map_err(CpuFault::Memory)?;
            } else {
                let mut bytes = [0u8; 8];
                memory.read(address, &mut bytes[..size]).map_err(CpuFault::Memory)?;
                let mut value_bytes = [0u8; 8];
                value_bytes[..size].copy_from_slice(&bytes[..size]);
                let value = u64::from_le_bytes(value_bytes);
                let is_64 = size == 8;
                self.state.write_general(register, value, is_64, false);
            }
            self.state.pc = next_pc;
            return Ok(None);
        }

        // LDXR Xrt, [Xrn].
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

        // CLREX.
        if instruction & 0xFFFF_F0FF == 0xD503_305F {
            self.reservation = None;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // FCMP/FCMPE (scalar S/D), register-register and immediate-zero forms.
        // FCMP signals only for sNaN; FCMPE signals for every NaN.
        let scalar_fcmp_register = instruction & 0xFF20_FC1F == 0x1E20_2000;
        let scalar_fcmpe_register = instruction & 0xFF20_FC1F == 0x1E20_2010;
        let scalar_fcmp_zero = instruction & 0xFF3F_FC1F == 0x1E20_2008;
        let scalar_fcmpe_zero = instruction & 0xFF3F_FC1F == 0x1E20_2018;
        let compare_register = scalar_fcmp_register || scalar_fcmpe_register;
        let compare_zero = scalar_fcmp_zero || scalar_fcmpe_zero;
        if compare_register || compare_zero {
            let element_bits = match (instruction >> 22) & 3 {
                0 => 32,
                1 => 64,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let first = ((instruction >> 5) & 0x1f) as usize;
            let lhs = self.state.v.read_lane(first, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let rhs = if compare_zero {
                0
            } else {
                let second = ((instruction >> 16) & 0x1f) as usize;
                self.state.v.read_lane(second, element_bits, 0)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64
            };
            let signal_all_nans = scalar_fcmpe_register || scalar_fcmpe_zero;
            let (nzcv, fpsr_flags) = crate::a64_fp::scalar_compare_with_signaling(
                lhs,
                rhs,
                element_bits,
                self.state.fpcr,
                signal_all_nans,
            ).map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.pstate = (self.state.pstate & 0x0fff_ffff) | (nzcv << 28);
            self.state.fpsr |= fpsr_flags;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // FSQRT (scalar S/D). The integer helper computes and rounds the
        // exact square root without routing runtime arithmetic through host FP.
        if instruction & 0xFF3F_FC00 == 0x1E21_C000 {
            let element_bits = match (instruction >> 22) & 3 {
                0 => 32,
                1 => 64,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let destination = (instruction & 0x1f) as usize;
            let source = ((instruction >> 5) & 0x1f) as usize;
            let operand = self.state.v.read_lane(source, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let (result, exception_flags) = crate::a64_fp::scalar_sqrt(
                operand,
                element_bits,
                self.state.fpcr,
            ).map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.v.write_raw(destination, u128::from(result))
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.fpsr |= exception_flags;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // FMADD / FMSUB (scalar S/D). Both variants share one exact integer
        // accumulator and round once; FMSUB negates the product, not the addend.
        let scalar_fma_opcode = instruction & 0xFF20_8000;
        if scalar_fma_opcode == 0x1F00_0000
            || scalar_fma_opcode == 0x1F00_8000
            || scalar_fma_opcode == 0x1F20_0000
            || scalar_fma_opcode == 0x1F20_8000
        {
            let element_bits = match (instruction >> 22) & 3 {
                0 => 32,
                1 => 64,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let destination = (instruction & 0x1f) as usize;
            let first = ((instruction >> 5) & 0x1f) as usize;
            let second = ((instruction >> 16) & 0x1f) as usize;
            let addend_register = ((instruction >> 10) & 0x1f) as usize;
            let lhs = self.state.v.read_lane(first, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let rhs = self.state.v.read_lane(second, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let addend = self.state.v.read_lane(addend_register, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let operation = match scalar_fma_opcode {
                0x1F00_8000 => crate::a64_fp::scalar_fmsub,
                0x1F20_0000 => crate::a64_fp::scalar_fnmadd,
                0x1F20_8000 => crate::a64_fp::scalar_fnmsub,
                _ => crate::a64_fp::scalar_fma,
            };
            let (result, exception_flags) = operation(
                lhs,
                rhs,
                addend,
                element_bits,
                self.state.fpcr,
            ).map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.v.write_raw(destination, u128::from(result))
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.fpsr |= exception_flags;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // FADD / FSUB / FMUL / FDIV (scalar S/D). Only default FPCR mode is modeled.
        // The integer helpers implement nearest-even results and bounded FPSR
        // flags; unsupported modes/non-finite inputs fail closed.
        let scalar_fp_opcode = instruction & 0xFF20_FC00;
        if scalar_fp_opcode == 0x1E20_2800
            || scalar_fp_opcode == 0x1E20_3800
            || scalar_fp_opcode == 0x1E20_0800
            || scalar_fp_opcode == 0x1E20_1800
        {
            let element_bits = match (instruction >> 22) & 3 {
                0 => 32,
                1 => 64,
                _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
            };
            let destination = (instruction & 0x1f) as usize;
            let first = ((instruction >> 5) & 0x1f) as usize;
            let second = ((instruction >> 16) & 0x1f) as usize;
            let lhs = self.state.v.read_lane(first, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let rhs = self.state.v.read_lane(second, element_bits, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            let (result, exception_flags) = match scalar_fp_opcode {
                0x1E20_2800 => crate::a64_fp::scalar_add(lhs, rhs, element_bits, self.state.fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                0x1E20_3800 => crate::a64_fp::scalar_sub(lhs, rhs, element_bits, self.state.fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                0x1E20_0800 => crate::a64_fp::scalar_mul(lhs, rhs, element_bits, self.state.fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                0x1E20_1800 => crate::a64_fp::scalar_div(lhs, rhs, element_bits, self.state.fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                _ => unreachable!(),
            };
            self.state.v.write_raw(destination, u128::from(result))
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            self.state.fpsr |= exception_flags;
            self.state.pc = next_pc;
            return Ok(None);
        }

        // FABS/FNEG (scalar S/D): preserve the IEEE payload bits and
        // manipulate only the sign bit. For this Switch-target baseline
        // (Cortex-A57 / no FEAT_AFP.NEP), scalar results zero the unused
        // upper bits of Vd. FP access-trap controls are not modeled because
        // exception-level/system-register state is not implemented yet.
        match instruction & 0xFFFF_FC00 {
            0x1E20_C000 | 0x1E21_4000 | 0x1E60_C000 | 0x1E61_4000 => {
                let encoding = instruction & 0xFFFF_FC00;
                let is_64 = encoding & 0x0040_0000 != 0;
                let negate = encoding & 0x0000_8000 == 0;
                let element_bits = if is_64 { 64 } else { 32 };
                let sign_bit = 1u128 << (element_bits - 1);
                let source = ((instruction >> 5) & 0x1f) as usize;
                let destination = (instruction & 0x1f) as usize;
                let value = self.state.v.read_lane(source, element_bits, 0)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                let result = if negate { value ^ sign_bit } else { value & !sign_bit };
                self.state.v.write_raw(destination, result)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                self.state.pc = next_pc;
                return Ok(None);
            }
            0x1E27_0000 => { // FMOV Sd, Wn
                let source = (instruction >> 5) & 0x1f;
                let destination = (instruction & 0x1f) as usize;
                let value = self.state.read_general(source, false, false) as u32;
                self.state.v.write_raw(destination, u128::from(value))
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                self.state.pc = next_pc;
                return Ok(None);
            }
            0x1E26_0000 => { // FMOV Wd, Sn
                let source = ((instruction >> 5) & 0x1f) as usize;
                let destination = instruction & 0x1f;
                let value = self.state.v.read_lane(source, 32, 0)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
                self.state.write_general(destination, value, false, false);
                self.state.pc = next_pc;
                return Ok(None);
            }
            0x9E67_0000 => { // FMOV Dd, Xn
                let source = (instruction >> 5) & 0x1f;
                let destination = (instruction & 0x1f) as usize;
                let value = self.state.read_general(source, true, false);
                self.state.v.write_scalar_u64(destination, value)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                self.state.pc = next_pc;
                return Ok(None);
            }
            0x9E66_0000 => { // FMOV Xd, Dn
                let source = ((instruction >> 5) & 0x1f) as usize;
                let destination = instruction & 0x1f;
                let value = self.state.v.read_lane(source, 64, 0)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
                self.state.write_general(destination, value, true, false);
                self.state.pc = next_pc;
                return Ok(None);
            }
            _ => {}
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
    fn all_32_vector_registers_round_trip_and_clone_with_architectural_state() {
        let mut state = A64State::default();
        let mut expected = [0u128; 32];
        for register in 0..32 {
            let value = (u128::from(register as u64 + 1) << 96)
                | (u128::from(register as u64 + 0x40) << 64)
                | (0x1122_3344_5566_7788u128 ^ register as u128);
            expected[register] = value;
            state.v.write_raw(register, value).unwrap();
        }

        let snapshot = state.clone();
        assert_eq!(snapshot, state);
        for (register, expected_value) in expected.iter().copied().enumerate() {
            assert_eq!(snapshot.v.read_raw(register).unwrap(), expected_value);
        }
    }

    #[test]
    fn cpu_restore_state_preserves_complete_context_and_clears_exclusive_reservation() {
        let mut expected = A64State::default();
        for register in 0..31 {
            expected.x[register] = 0x0102_0304_0506_0708u64
                .wrapping_mul(register as u64 + 1);
        }
        expected.sp = 0x0000_0000_7fff_f000;
        expected.pc = 0x0000_0000_0001_2340;
        expected.pstate = 0xA000_0000;
        expected.fpcr = 0x0040_0000;
        expected.fpsr = 0x0800_0000;
        expected.tpidr_el0 = 0x1111_2222_3333_4444;
        expected.tpidrro_el0 = 0x5555_6666_7777_8888;
        for register in 0..32 {
            let value = (u128::from(register as u64 + 1) << 96)
                | (u128::from(register as u64 + 0x40) << 64)
                | (0x8877_6655_4433_2211u128 ^ register as u128);
            expected.v.write_raw(register, value).unwrap();
        }

        let mut cpu = A64Cpu::default();
        cpu.reservation = Some(Reservation {
            address: 0x0000_0000_0000_4000,
            write_version: 17,
        });
        cpu.restore_state(expected.clone());
        assert_eq!(cpu.state, expected);
        assert!(cpu.reservation.is_none());

        // Destroy the current context and restore the same full snapshot again.
        cpu.state = A64State::default();
        cpu.restore_state(expected.clone());
        assert_eq!(cpu.state, expected);
    }

    #[test]
    fn executes_scalar_fmov_between_w_x_and_s_d_registers() {
        let image = fixture(&[
            0x1E27_0001, // FMOV S1, W0
            0x1E26_0022, // FMOV W2, S1
            0x9E67_0083, // FMOV D3, X4
            0x9E66_0065, // FMOV X5, D3
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        // Upper GPR bits and vector bits are deliberately dirty so that the
        // scalar-width and Vpart zero-extension behavior is observable.
        cpu.state.x[0] = 0xfeed_face_89ab_cdef;
        cpu.state.x[2] = u64::MAX;
        cpu.state.x[4] = 0xfedc_ba98_7654_3210;
        cpu.state.x[5] = u64::MAX;
        cpu.state.v.write_raw(1, u128::MAX).unwrap();
        cpu.state.v.write_raw(3, u128::MAX).unwrap();

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(1).unwrap(), 0x89ab_cdef);
        assert_eq!(cpu.state.x[2], 0x0000_0000_89ab_cdef);
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), 0xfedc_ba98_7654_3210);
        assert_eq!(cpu.state.x[5], 0xfedc_ba98_7654_3210);
    }

    #[test]
    fn scalar_fmov_uses_gpr_zero_register_semantics() {
        let image = fixture(&[
            0x1E27_03FF, // FMOV S31, WZR
            0x1E26_03FF, // FMOV WZR, S31
            0x9E67_03FE, // FMOV D30, XZR
            0x9E66_03DF, // FMOV XZR, D30
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(31, u128::MAX).unwrap();
        cpu.state.v.write_raw(30, u128::MAX).unwrap();

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(31).unwrap(), 0);
        assert_eq!(cpu.state.v.read_raw(30).unwrap(), 0);
    }

    #[test]
    fn clrex_clears_a_live_exclusive_reservation_before_stxr() {
        let image = fixture(&[
            0xD286_0000, // MOVZ X0, #0x3000
            0xC85F_7C01, // LDXR X1, [X0]
            0xD503_305F, // CLREX
            0xC803_7C02, // STXR W3, X2, [X0]
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let initial_value = 0x1122_3344_5566_7788u64;
        memory.map(
            0x3000,
            4096,
            Permissions::READ_WRITE,
            Some(&initial_value.to_le_bytes()),
        ).unwrap();
        cpu.state.x[2] = 0xAABB_CCDD_EEFF_0011;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[3], 1, "STXR must fail after CLREX");
        assert_eq!(memory.read_u64(0x3000).unwrap(), initial_value);
    }

    #[test]
    fn executes_scalar_fadd_single_and_double_with_sticky_fpsr() {
        let image = fixture(&[
            0x1E22_2820, // FADD S0, S1, S2
            0x1E65_2883, // FADD D3, D4, D5
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(3, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.5))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.25))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(1.5))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(2.25))).unwrap();
        cpu.state.fpsr = 1; // Preserve a pre-existing IOC cumulative flag.

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(3.75)));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::to_bits(3.75)));
        assert_eq!(cpu.state.fpsr, 1);
    }


    #[test]
    fn executes_scalar_fsub_single_and_double() {
        let image = fixture(&[
            0x1E22_3820, // FSUB S0, S1, S2
            0x1E65_3883, // FSUB D3, D4, D5
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(3, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(5.5))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.25))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(2.25))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(5.5))).unwrap();
        cpu.state.fpsr = 1;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(3.25)));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::to_bits(-3.25)));
        assert_eq!(cpu.state.fpsr, 1);
    }

    #[test]
    fn scalar_fsub_rejects_nonfinite_operands_and_nondefault_fpcr_without_mutation() {
        let image = fixture(&[
            0x1E22_3820, // FSUB S0, S1, S2
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::INFINITY.to_bits())).unwrap();
        cpu.state.fpsr = 0x21;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_3820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.fpcr = 1 << 24;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_3820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);
    }


    #[test]
    fn executes_scalar_fmul_single_and_double() {
        let image = fixture(&[
            0x1E22_0820, // FMUL S0, S1, S2
            0x1E65_0883, // FMUL D3, D4, D5
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(3, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.5))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.25))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(1.5))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(2.25))).unwrap();
        cpu.state.fpsr = 1;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(0x4058_0000u32));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(0x400B_0000_0000_0000u64));
        assert_eq!(cpu.state.fpsr, 1);
    }

    #[test]
    fn scalar_fmul_rejects_nonfinite_operands_and_nondefault_fpcr_without_mutation() {
        let image = fixture(&[
            0x1E22_0820, // FMUL S0, S1, S2
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::INFINITY.to_bits())).unwrap();
        cpu.state.fpsr = 0x21;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_0820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_0820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);
    }


    #[test]
    fn executes_scalar_fdiv_single_and_double() {
        let image = fixture(&[
            0x1E22_1820, // FDIV S0, S1, S2
            0x1E65_1883, // FDIV D3, D4, D5
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(3, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(6.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(2.25))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(1.5))).unwrap();
        cpu.state.fpsr = 1;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(3.0)));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::to_bits(1.5)));
        assert_eq!(cpu.state.fpsr, 1);
    }

    #[test]
    fn executes_scalar_fdiv_divide_by_zero_and_preserves_sticky_flags() {
        let image = fixture(&[
            0x1E22_1820, // FDIV S0, S1, S2
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(-3.0))).unwrap();
        cpu.state.v.write_raw(2, 0).unwrap();
        cpu.state.fpsr = 1;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::NEG_INFINITY.to_bits()));
        assert_eq!(cpu.state.fpsr, 1 | (1 << 1));
    }

    #[test]
    fn scalar_fdiv_rejects_invalid_or_unsupported_inputs_without_mutation() {
        let image = fixture(&[
            0x1E22_1820, // FDIV S0, S1, S2
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, 0).unwrap();
        cpu.state.v.write_raw(2, 0).unwrap();
        cpu.state.fpsr = 0x21;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_1820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::INFINITY.to_bits())).unwrap();
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_1820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_1820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);
    }


    #[test]
    fn executes_scalar_fmadd_single_and_double() {
        let image = fixture(&[
            0x1F02_0C20, // FMADD S0, S1, S2, S3
            0x1F45_1883, // FMADD D3, D4, D5, D6
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.5))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.25))).unwrap();
        // V3 is both the S addend for the first instruction and the D
        // destination for the second; the second instruction overwrites it.
        cpu.state.v.write_raw(3, u128::from(f32::to_bits(0.5))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(-1.25))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(4.0))).unwrap();
        cpu.state.v.write_raw(6, u128::from(f64::to_bits(0.5))).unwrap();
        cpu.state.fpsr = 1;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(3.875)));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::to_bits(-4.5)));
        assert_eq!(cpu.state.fpsr, 1);
    }

    #[test]
    fn executes_scalar_fmadd_with_single_rounding() {
        let image = fixture(&[
            0x1F02_0C20, // FMADD S0, S1, S2, S3
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let lhs = 0x3F80_0001u32;
        let rhs = 0x3F7F_FFFFu32;
        let addend = 0xBF80_0000u32;
        cpu.state.v.write_raw(1, u128::from(lhs)).unwrap();
        cpu.state.v.write_raw(2, u128::from(rhs)).unwrap();
        cpu.state.v.write_raw(3, u128::from(addend)).unwrap();
        let expected = f32::from_bits(lhs)
            .mul_add(f32::from_bits(rhs), f32::from_bits(addend))
            .to_bits();
        let rounded_product = f32::from_bits(lhs) * f32::from_bits(rhs);
        let separate = (rounded_product + f32::from_bits(addend)).to_bits();
        assert_ne!(expected, separate);

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(expected));
    }

    #[test]
    fn scalar_fmadd_rejects_nonfinite_and_nondefault_fpcr_without_mutation() {
        let image = fixture(&[
            0x1F02_0C20, // FMADD S0, S1, S2, S3
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f32::INFINITY.to_bits())).unwrap();
        cpu.state.fpsr = 0x21;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1F02_0C20))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(3, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1F02_0C20))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);
    }


    #[test]
    fn executes_scalar_fmsub_single_and_double() {
        let image = fixture(&[
            0x1F02_8C20, // FMSUB S0, S1, S2, S3
            0x1F45_9883, // FMSUB D3, D4, D5, D6
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(3.0))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f32::to_bits(10.0))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(-1.25))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(4.0))).unwrap();
        cpu.state.v.write_raw(6, u128::from(f64::to_bits(0.5))).unwrap();
        cpu.state.fpsr = 1;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(4.0)));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::to_bits(5.5)));
        assert_eq!(cpu.state.fpsr, 1);
    }

    #[test]
    fn executes_scalar_fmsub_with_single_rounding() {
        let image = fixture(&[
            0x1F02_8C20, // FMSUB S0, S1, S2, S3
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let lhs = 0x3F80_0001u32;
        let rhs = 0x3F7F_FFFFu32;
        let addend = 0x3F80_0000u32;
        cpu.state.v.write_raw(1, u128::from(lhs)).unwrap();
        cpu.state.v.write_raw(2, u128::from(rhs)).unwrap();
        cpu.state.v.write_raw(3, u128::from(addend)).unwrap();
        let expected = (-f32::from_bits(lhs))
            .mul_add(f32::from_bits(rhs), f32::from_bits(addend))
            .to_bits();
        let rounded_product = f32::from_bits(lhs) * f32::from_bits(rhs);
        let separate = (-rounded_product + f32::from_bits(addend)).to_bits();
        assert_ne!(expected, separate);

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(expected));
    }

    #[test]
    fn scalar_fmsub_rejects_nonfinite_and_nondefault_fpcr_without_mutation() {
        let image = fixture(&[
            0x1F02_8C20, // FMSUB S0, S1, S2, S3
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f32::INFINITY.to_bits())).unwrap();
        cpu.state.fpsr = 0x21;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1F02_8C20))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(3, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1F02_8C20))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);
    }


    #[test]
    fn executes_scalar_fnmsub_single_and_double() {
        let image = fixture(&[
            0x1F22_8C20, // FNMSUB S0, S1, S2, S3
            0x1F65_9883, // FNMSUB D3, D4, D5, D6
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(3.0))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f32::to_bits(10.0))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(-1.25))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(4.0))).unwrap();
        cpu.state.v.write_raw(6, u128::from(f64::to_bits(0.5))).unwrap();
        cpu.state.fpsr = 1;
        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(-4.0)));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::to_bits(-5.5)));
        assert_eq!(cpu.state.fpsr, 1);
    }

    #[test]
    fn executes_scalar_fnmadd_single_and_double() {
        let image = fixture(&[
            0x1F22_0C20, // FNMADD S0, S1, S2, S3
            0x1F65_1883, // FNMADD D3, D4, D5, D6
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(3.0))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f32::to_bits(10.0))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(-1.25))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(4.0))).unwrap();
        cpu.state.v.write_raw(6, u128::from(f64::to_bits(0.5))).unwrap();
        cpu.state.fpsr = 1;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(-16.0)));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::to_bits(4.5)));
        assert_eq!(cpu.state.fpsr, 1);
    }

    #[test]
    fn executes_scalar_fnmadd_with_single_rounding() {
        let image = fixture(&[
            0x1F22_0C20, // FNMADD S0, S1, S2, S3
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let lhs = 0x3F80_0001u32;
        let rhs = 0x3F7F_FFFFu32;
        let addend = 0xBF80_0000u32; // -1 distinguishes fused and separate results
        cpu.state.v.write_raw(1, u128::from(lhs)).unwrap();
        cpu.state.v.write_raw(2, u128::from(rhs)).unwrap();
        cpu.state.v.write_raw(3, u128::from(addend)).unwrap();
        let expected = (-f32::from_bits(lhs))
            .mul_add(f32::from_bits(rhs), -f32::from_bits(addend))
            .to_bits();
        let rounded_product = f32::from_bits(lhs) * f32::from_bits(rhs);
        let separate = (-rounded_product - f32::from_bits(addend)).to_bits();
        assert_ne!(expected, separate);

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(expected));
    }

    #[test]
    fn scalar_fnmadd_rejects_nonfinite_and_nondefault_fpcr_without_mutation() {
        let image = fixture(&[
            0x1F22_0C20, // FNMADD S0, S1, S2, S3
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f32::INFINITY.to_bits())).unwrap();
        cpu.state.fpsr = 0x21;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1F22_0C20))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(3, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1F22_0C20))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);
    }




    #[test]
    fn executes_scalar_fcmp_zero_single_and_double() {
        let image = fixture(&[
            0x1E20_2028, // FCMP S1, #0.0
            0x1E60_2068, // FCMP D3, #0.0
            0x1E60_2088, // FCMP D4, #0.0
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(-2.0))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f64::to_bits(-0.0))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(3.0))).unwrap();
        cpu.state.pstate = 0x0123_4567;
        cpu.state.fpsr = 0x21;

        // Negative S operand compares less than zero.
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x8123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);

        // Negative zero equals +0.0.
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x6123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);

        // Positive D operand compares greater than zero.
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x2123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);
    }

    #[test]
    fn scalar_fcmp_zero_orders_infinity_and_rejects_nondefault_fpcr_without_mutation() {
        let image = fixture(&[0x1E20_2028]); // FCMP S1, #0.0
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::INFINITY.to_bits())).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x21;

        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pc, loaded.entry_point + 4);
        assert_eq!(cpu.state.pstate, 0x2123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.pc = loaded.entry_point;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        cpu.state.pstate = 0xA123_4567;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E20_2028))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);
    }

    #[test]
    fn scalar_fcmp_zero_decoder_requires_zero_rm_and_rejects_fp16() {
        // FCMP D0, #0.0 with Rm nonzero is not the immediate-zero encoding.
        let invalid_rm = fixture(&[0x1E61_2008]);
        let loaded = load_static_elf64_aarch64(&invalid_rm, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E61_2008))
        );

        // Reserved FP16 element type is not part of this interpreter baseline.
        let half_compare_zero = fixture(&[0x1EE0_2008]);
        let loaded = load_static_elf64_aarch64(&half_compare_zero, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1EE0_2008))
        );
    }

    #[test]
    fn executes_scalar_fcmp_single_and_double_and_updates_nzcv() {
        let image = fixture(&[
            0x1E21_2020, // FCMP S1, S1? encoded Rn=1,Rm=1
            0x1E63_2040, // FCMP D2, D3
            0x1E65_2080, // FCMP D4, D5
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(-2.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f64::to_bits(-0.0))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f64::to_bits(0.0))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(8.0))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(2.0))).unwrap();
        cpu.state.pstate = 0x0123_4567;
        cpu.state.fpsr = 0x21;

        // Equal single operands set Z and C. The lower PSTATE and FPSR survive.
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x6123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);
        assert_eq!(cpu.state.pc, loaded.entry_point + 4);

        // -0 compares equal to +0, also setting Z and C.
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x6123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);
        assert_eq!(cpu.state.pc, loaded.entry_point + 8);

        // 8.0 > 2.0 sets C, with N/Z/V clear.
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x2123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);
        assert_eq!(cpu.state.pc, loaded.entry_point + 12);
    }

    #[test]
    fn scalar_fcmp_sets_negative_flag_for_less_than_and_branches_conditionally() {
        let image = fixture(&[
            0x1E21_2020, // FCMP S1, S1 (equal)
            0x1E22_2020, // FCMP S1, S2
            0x5400_004B, // B.LT +8 (from current PC)
            0xD440_0000, // HLT #0 (must be skipped)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(-3.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(-1.0))).unwrap();

        // First comparison is equal. Second is less (-3 < -1), yielding N=1.
        assert_eq!(cpu.run_slice(&mut memory, 2), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate >> 28, 0b1000);
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        // B.LT skips HLT at +12 and lands on the SVC at +16.
        assert_eq!(cpu.state.pc, loaded.entry_point + 16);
        assert_eq!(cpu.state.pstate >> 28, 0b1000);
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SupervisorCall { immediate: 0 });
    }

    #[test]
    fn scalar_fcmp_orders_infinity_and_rejects_nondefault_fpcr_without_mutation() {
        let image = fixture(&[0x1E22_2020]); // FCMP S1, S2
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::INFINITY.to_bits())).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x21;

        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pc, loaded.entry_point + 4);
        assert_eq!(cpu.state.pstate, 0x8123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.pc = loaded.entry_point;
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        cpu.state.pstate = 0xA123_4567;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_2020))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);
    }

    #[test]
    fn scalar_fcmp_decoder_rejects_fp16_form() {
        // Reserved FP16 element type is not part of this interpreter baseline.
        let half_compare = fixture(&[0x1E612000 | (3 << 22)]);
        let loaded = load_static_elf64_aarch64(&half_compare, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1EE1_2000))
        );
    }

    #[test]
    fn executes_scalar_fsqrt_single_and_double() {
        let image = fixture(&[
            0x1E21_C020, // FSQRT S0, S1
            0x1E61_C083, // FSQRT D3, D4
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.v.write_raw(3, u128::MAX).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(9.0))).unwrap();
        cpu.state.fpsr = 1 << 1;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(
            cpu.state.v.read_raw(0).unwrap(),
            u128::from(f32::sqrt(2.0).to_bits())
        );
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::to_bits(3.0)));
        assert_eq!(cpu.state.fpsr, (1 << 1) | (1 << 4));
    }

    #[test]
    fn scalar_fsqrt_rejects_negative_and_nondefault_fpcr_without_mutation() {
        let image = fixture(&[
            0x1E21_C020, // FSQRT S0, S1
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(-1.0))).unwrap();
        cpu.state.fpsr = 0x21;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E21_C020))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(1, u128::from(f32::to_bits(4.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E21_C020))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);
    }

    #[test]
    fn scalar_fadd_rounding_sets_fpsr_inexact() {
        let image = fixture(&[
            0x1E22_2820, // FADD S0, S1, S2
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0f32.powi(-24)))).unwrap();

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(1.0)));
        assert_eq!(cpu.state.fpsr & (1 << 4), 1 << 4);
    }

    #[test]
    fn scalar_fadd_rejects_nondefault_fpcr_and_nonfinite_inputs_without_mutation() {
        let image = fixture(&[
            0x1E22_2820, // FADD S0, S1, S2
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::INFINITY.to_bits())).unwrap();
        cpu.state.fpsr = 0x21;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_2820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.fpcr = 1 << 22; // Non-default rounding mode is not modeled.
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_2820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);
    }

    #[test]
    fn executes_scalar_fabs_fneg_s_and_d_as_payload_preserving_sign_bit_ops() {
        let image = fixture(&[
            0x1E20_C062, // FABS S2, S3
            0x1E21_40A4, // FNEG S4, S5
            0x1E60_C0E6, // FABS D6, D7
            0x1E61_4128, // FNEG D8, D9
            0x1E20_C16A, // FABS S10, S11 (positive input)
            0x1E60_C1AC, // FABS D12, D13 (positive input)
            0x1E21_41EE, // FNEG S14, S15 (negative input)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        // Use signed NaN bit patterns to verify FABS/FNEG preserve payloads
        // without routing through host floating-point arithmetic.
        cpu.state.v.write_raw(3, (u128::MAX << 32) | 0xFF82_3456).unwrap();
        cpu.state.v.write_raw(5, (u128::MAX << 32) | 0x7FC0_4567).unwrap();
        cpu.state.v.write_raw(7, (u128::MAX << 64) | 0xFFF0_0000_0000_0123).unwrap();
        cpu.state.v.write_raw(9, (u128::MAX << 64) | 0x7FF8_1111_2222_3333).unwrap();
        cpu.state.v.write_raw(11, (u128::MAX << 32) | 0x7FC1_2345).unwrap();
        cpu.state.v.write_raw(13, (u128::MAX << 64) | 0x7FF8_1122_3344_5566).unwrap();
        cpu.state.v.write_raw(15, (u128::MAX << 32) | 0xFF81_2345).unwrap();
        for destination in [2, 4, 6, 8, 10, 12, 14] {
            cpu.state.v.write_raw(destination, u128::MAX).unwrap();
        }
        cpu.state.fpcr = 0x0040_0000;
        cpu.state.fpsr = 0x0800_0000;

        assert_eq!(cpu.run_slice(&mut memory, 10), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(2).unwrap(), 0x7F82_3456);
        assert_eq!(cpu.state.v.read_raw(4).unwrap(), 0xFFC0_4567);
        assert_eq!(cpu.state.v.read_raw(6).unwrap(), 0x7FF0_0000_0000_0123);
        assert_eq!(cpu.state.v.read_raw(8).unwrap(), 0xFFF8_1111_2222_3333);
        assert_eq!(cpu.state.v.read_raw(10).unwrap(), 0x7FC1_2345);
        assert_eq!(cpu.state.v.read_raw(12).unwrap(), 0x7FF8_1122_3344_5566);
        assert_eq!(cpu.state.v.read_raw(14).unwrap(), 0x7F81_2345);
        assert_eq!(cpu.state.fpcr, 0x0040_0000);
        assert_eq!(cpu.state.fpsr, 0x0800_0000);
    }

    #[test]
    fn scalar_fabs_and_fneg_handle_signed_zero_and_clear_unused_vector_bits() {
        let image = fixture(&[
            0x1E20_C000, // FABS S0, S0
            0x1E61_4021, // FNEG D1, D1
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, (u128::MAX << 32) | 0x8000_0000).unwrap();
        cpu.state.v.write_raw(1, u128::MAX << 64).unwrap(); // D1 starts at +0; unused upper half is dirty.

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), 0);
        assert_eq!(cpu.state.v.read_raw(1).unwrap(), 0x8000_0000_0000_0000);
    }

    #[test]
    fn unsupported_half_precision_fabs_remains_fail_closed() {
        let image = fixture(&[
            0x1EE0_C020, // FABS H0, H1 (FEAT_FP16; not implemented)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1EE0_C020))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
    }

    #[test]
    fn unsupported_half_precision_fmov_remains_fail_closed() {
        let image = fixture(&[
            0x9EE7_0000, // FMOV X0, H0 (FEAT_FP16; not implemented here)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x9EE7_0000))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
    }

    #[test]
    fn default_cpu_state_zeros_all_vector_registers() {
        let state = A64State::default();
        for register in 0..32 {
            assert_eq!(state.v.read_raw(register).unwrap(), 0);
        }
    }

    #[test]
    fn executes_ldr_literal_and_skips_embedded_literal_data() {
        let image = fixture(&[
            0x5800_0040, // LDR X0, PC + 8
            0x1400_0003, // B past the literal to SVC
            0x1122_3344, // literal low word
            0x5566_7788, // literal high word
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[0], 0x5566_7788_1122_3344);
    }

    #[test]
    fn executes_stp_preindex_and_ldp_offset_with_writeback() {
        let image = fixture(&[
            0xD286_0001, // MOVZ X1, #0x3000
            0xD282_2222, // MOVZ X2, #0x1111
            0xD284_4443, // MOVZ X3, #0x2222
            0xA901_0C22, // STP X2, X3, [X1, #16]
            0xA941_1424, // LDP X4, X5, [X1, #16]
            0xA9BF_0C22, // STP X2, X3, [X1, #-16]!
            0xA940_1C26, // LDP X6, X7, [X1]
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(0x2f00, 4096, Permissions::READ_WRITE, None).unwrap();

        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[1], 0x2ff0);
        assert_eq!(cpu.state.x[4], 0x1111);
        assert_eq!(cpu.state.x[5], 0x2222);
        assert_eq!(cpu.state.x[6], 0x1111);
        assert_eq!(cpu.state.x[7], 0x2222);
        assert_eq!(memory.read_u64(0x3010).unwrap(), 0x1111);
        assert_eq!(memory.read_u64(0x3018).unwrap(), 0x2222);
        assert_eq!(memory.read_u64(0x2ff0).unwrap(), 0x1111);
        assert_eq!(memory.read_u64(0x2ff8).unwrap(), 0x2222);
    }

    #[test]
    fn sign_extending_unscaled_loads_write_correct_x_and_w_widths() {
        let image = fixture(&[
            0xD286_0000, // MOVZ X0, #0x3000
            0x3880_0001, // LDRSB X1, [X0]
            0x38C0_0002, // LDRSB W2, [X0]
            0x7880_2003, // LDRSH X3, [X0, #2]
            0x78C0_4004, // LDRSH W4, [X0, #4]
            0xB880_6005, // LDRSW X5, [X0, #6]
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(
            0x3000,
            4096,
            Permissions::READ_WRITE,
            Some(&[0x80, 0x00, 0x00, 0x80, 0x80, 0x00, 0x00, 0x00, 0x00, 0x80]),
        ).unwrap();

        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[1], 0xffff_ffff_ffff_ff80);
        assert_eq!(cpu.state.x[2], 0x0000_0000_ffff_ff80);
        assert_eq!(cpu.state.x[3], 0xffff_ffff_ffff_8000);
        assert_eq!(cpu.state.x[4], 0x0000_0000_0000_0080);
        assert_eq!(cpu.state.x[5], 0xffff_ffff_8000_0000);
    }

    #[test]
    fn rejects_reserved_64_bit_sign_extending_unscaled_load() {
        let image = fixture(&[
            0xD286_0000, // MOVZ X0, #0x3000
            0xF880_0001, // reserved: signed 64-bit memory operand to X1
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(0x3000, 4096, Permissions::READ_WRITE, Some(&[0x80u8; 8])).unwrap();

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0xF880_0001))
        );
        assert_eq!(cpu.state.pc, 0x10004);
    }

    #[test]
    fn executes_postindexed_register_pair_load_and_store() {
        let image = fixture(&[
            0xD286_0001, // MOVZ X1, #0x3000
            0xD280_00C2, // MOVZ X2, #6
            0xD280_00E3, // MOVZ X3, #7
            0xA881_0C22, // STP X2, X3, [X1], #16
            0xA8C1_1424, // LDP X4, X5, [X1], #16
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(0x3000, 4096, Permissions::READ_WRITE, None).unwrap();
        memory.write_u64(0x3010, 0xA).unwrap();
        memory.write_u64(0x3018, 0xB).unwrap();

        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[1], 0x3020);
        assert_eq!(cpu.state.x[4], 0xA);
        assert_eq!(cpu.state.x[5], 0xB);
        assert_eq!(memory.read_u64(0x3000).unwrap(), 6);
        assert_eq!(memory.read_u64(0x3008).unwrap(), 7);
        assert_eq!(memory.read_u64(0x3010).unwrap(), 0xA);
        assert_eq!(memory.read_u64(0x3018).unwrap(), 0xB);
    }

    #[test]
    fn executes_stur_ldur_and_postindexed_writeback() {
        let image = fixture(&[
            0xD286_0000, // MOVZ X0, #0x3000
            0xD282_4681, // MOVZ X1, #0x1234
            0xF800_8001, // STUR X1, [X0, #8]
            0xF840_8002, // LDUR X2, [X0, #8]
            0xF801_4402, // STUR X2, [X0], #20 (post-index)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(0x3000, 4096, Permissions::READ_WRITE, None).unwrap();

        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[2], 0x1234);
        assert_eq!(cpu.state.x[0], 0x3014);
        assert_eq!(memory.read_u64(0x3000).unwrap(), 0x1234);
        assert_eq!(memory.read_u64(0x3008).unwrap(), 0x1234);
    }




    #[test]
    fn executes_scalar_scvtf_ucvtf_single_and_double_and_accumulates_inexact() {
        let image = fixture(&[
            0x1E22_0020, // SCVTF S0, W1
            0x9E23_0062, // UCVTF S2, X3
            0x9E62_00A4, // SCVTF D4, X5
            0x1E63_00E6, // UCVTF D6, W7
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[1] = 16_777_217;
        cpu.state.x[3] = u64::MAX;
        cpu.state.x[5] = i64::MIN as u64;
        cpu.state.x[7] = u64::from(u32::MAX);
        for register in [0usize, 2, 4, 6] {
            cpu.state.v.write_raw(register, u128::MAX).unwrap();
        }
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x20;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(
            cpu.state.v.read_raw(0).unwrap(),
            u128::from(f32::to_bits(16_777_216.0))
        );
        assert_eq!(
            cpu.state.v.read_raw(2).unwrap(),
            u128::from((u64::MAX as f32).to_bits())
        );
        assert_eq!(
            cpu.state.v.read_raw(4).unwrap(),
            u128::from(f64::to_bits(i64::MIN as f64))
        );
        assert_eq!(
            cpu.state.v.read_raw(6).unwrap(),
            u128::from(f64::to_bits(u32::MAX as f64))
        );
        assert_eq!(cpu.state.fpsr, 0x20 | (1 << 4));
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.pc, loaded.entry_point + 20);
    }

    #[test]
    fn scalar_scvtf_ucvtf_reject_nondefault_fpcr_and_reserved_types_transactionally() {
        let image = fixture(&[0x1E22_0020]); // SCVTF S0, W1
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[1] = 16_777_217;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.fpcr = 1 << 24;
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x21;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_0020))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);

        for invalid in [0x1EA2_0020, 0x1EE2_0020] {
            let invalid_image = fixture(&[invalid]);
            let loaded = load_static_elf64_aarch64(&invalid_image, 4 * 1024 * 1024).unwrap();
            let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
            let mut memory = loaded.memory;
            cpu.state.v.write_raw(0, u128::MAX).unwrap();
            assert_eq!(
                cpu.run_slice(&mut memory, 1),
                CpuExit::Fault(CpuFault::UnsupportedInstruction(invalid))
            );
            assert_eq!(cpu.state.pc, loaded.entry_point);
            assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        }
    }

    #[test]
    fn executes_scvtf_with_fpcr_directed_rounding_modes() {
        let image = fixture(&[0x1E22_0020]); // SCVTF S0, W1

        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[1] = 16_777_217;
        cpu.state.fpcr = 1 << 22; // round toward +infinity
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_raw(0).unwrap() as u32, f32::to_bits(16_777_218.0));
        assert_eq!(cpu.state.fpsr & (1 << 4), 1 << 4);

        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[1] = (-16_777_217i32) as u32 as u64;
        cpu.state.fpcr = 2 << 22; // round toward -infinity
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_raw(0).unwrap() as u32, f32::to_bits(-16_777_218.0));
        assert_eq!(cpu.state.fpsr & (1 << 4), 1 << 4);
    }

    #[test]
    fn executes_scalar_fcvtzs_fcvtzu_single_double_and_preserves_state() {
        let image = fixture(&[
            0x1E38_0020, // FCVTZS W0, S1
            0x9E79_0062, // FCVTZU X2, D3
            0x1E78_00A4, // FCVTZS W4, D5
            0x9E39_00E6, // FCVTZU X6, S7
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(-3.75))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f64::to_bits(123.75))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(-2_147_483_648.0))).unwrap();
        cpu.state.v.write_raw(7, u128::from(f32::to_bits(0.5))).unwrap();
        cpu.state.fpcr = 3 << 22; // FCVTZ still uses its fixed toward-zero mode.
        cpu.state.fpsr = 0x20;
        cpu.state.pstate = 0xA123_4567;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.x[0], (-3i32) as u32 as u64);
        assert_eq!(cpu.state.x[2], 123);
        assert_eq!(cpu.state.x[4], 0x8000_0000);
        assert_eq!(cpu.state.x[6], 0);
        assert_eq!(cpu.state.fpsr, 0x20 | (1 << 4));
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.pc, loaded.entry_point + 20);
    }

    #[test]
    fn executes_scalar_fcvtns_fcvtnu_nearest_even_single_double() {
        let image = fixture(&[
            0x1E20_0020, // FCVTNS W0, S1
            0x9E61_0062, // FCVTNU X2, D3
            0x1E60_00A4, // FCVTNS W4, D5
            0x9E21_00E6, // FCVTNU X6, S7
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(-2.5))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f64::to_bits(123.5))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(-3.5))).unwrap();
        cpu.state.v.write_raw(7, u128::from(f32::to_bits(124.5))).unwrap();
        cpu.state.fpcr = 3 << 22; // Fixed instruction rounding ignores FPCR.RMode.
        cpu.state.fpsr = 0x20;
        cpu.state.pstate = 0xA123_4567;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.x[0], (-2i32) as u32 as u64);
        assert_eq!(cpu.state.x[2], 124);
        assert_eq!(cpu.state.x[4], (-4i32) as u32 as u64);
        assert_eq!(cpu.state.x[6], 124);
        assert_eq!(cpu.state.fpsr, 0x20 | (1 << 4));
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.pc, loaded.entry_point + 20);
    }

    #[test]
    fn executes_scalar_fcvtas_fcvtau_nearest_ties_away_single_double() {
        let image = fixture(&[
            0x1E24_0020, // FCVTAS W0, S1
            0x9E65_0062, // FCVTAU X2, D3
            0x1E64_00A4, // FCVTAS W4, D5
            0x9E25_00E6, // FCVTAU X6, S7
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(-2.5))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f64::to_bits(123.5))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(-3.5))).unwrap();
        cpu.state.v.write_raw(7, u128::from(f32::to_bits(124.5))).unwrap();
        cpu.state.fpcr = 3 << 22; // Fixed instruction rounding ignores FPCR.RMode.
        cpu.state.fpsr = 0x20;
        cpu.state.pstate = 0xA123_4567;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.x[0], (-3i32) as u32 as u64);
        assert_eq!(cpu.state.x[2], 124);
        assert_eq!(cpu.state.x[4], (-4i32) as u32 as u64);
        assert_eq!(cpu.state.x[6], 125);
        assert_eq!(cpu.state.fpsr, 0x20 | (1 << 4));
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.pc, loaded.entry_point + 20);
    }

    #[test]
    fn executes_scalar_fcvtps_fcvtpu_fcvtms_fcvtmu_directed_rounding() {
        let image = fixture(&[
            0x1E28_0020, // FCVTPS W0, S1
            0x9E69_0062, // FCVTPU X2, D3
            0x1E70_00A4, // FCVTMS W4, D5
            0x9E31_00E6, // FCVTMU X6, S7
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(2.25))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f64::to_bits(123.25))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(-3.25))).unwrap();
        cpu.state.v.write_raw(7, u128::from(f32::to_bits(4.75))).unwrap();
        cpu.state.fpcr = 3 << 22; // Fixed instruction rounding ignores FPCR.RMode.
        cpu.state.fpsr = 0x20;
        cpu.state.pstate = 0xA123_4567;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.x[0], 3);
        assert_eq!(cpu.state.x[2], 124);
        assert_eq!(cpu.state.x[4], (-4i32) as u32 as u64);
        assert_eq!(cpu.state.x[6], 4);
        assert_eq!(cpu.state.fpsr, 0x20 | (1 << 4));
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.pc, loaded.entry_point + 20);
    }

    #[test]
    fn executes_scalar_frintn_frinta_frintp_frintm_frintz_frinti_frintx() {
        let image = fixture(&[
            0x1E24_4020, // FRINTN S0, S1
            0x1E66_4062, // FRINTA D2, D3
            0x1E24_C0A4, // FRINTP S4, S5
            0x1E65_40E6, // FRINTM D6, D7
            0x1E25_C128, // FRINTZ S8, S9
            0x1E67_C16A, // FRINTI D10, D11
            0x1E27_41AC, // FRINTX S12, S13
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(2.5))).unwrap();
        cpu.state.v.write_raw(3, u128::from(f64::to_bits(-2.5))).unwrap();
        cpu.state.v.write_raw(5, u128::from(f32::to_bits(-2.25))).unwrap();
        cpu.state.v.write_raw(7, u128::from(f64::to_bits(-2.25))).unwrap();
        cpu.state.v.write_raw(9, u128::from(f32::to_bits(-2.25))).unwrap();
        cpu.state.v.write_raw(11, u128::from(f64::to_bits(2.25))).unwrap();
        cpu.state.v.write_raw(13, u128::from(f32::to_bits(-2.25))).unwrap();
        cpu.state.fpcr = 1 << 22; // FRINTI/FRINTX use round toward +infinity.
        cpu.state.fpsr = 0x20;
        cpu.state.pstate = 0xA123_4567;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(2.0)));
        assert_eq!(cpu.state.v.read_raw(2).unwrap(), u128::from(f64::to_bits(-3.0)));
        assert_eq!(cpu.state.v.read_raw(4).unwrap(), u128::from(f32::to_bits(-2.0)));
        assert_eq!(cpu.state.v.read_raw(6).unwrap(), u128::from(f64::to_bits(-3.0)));
        assert_eq!(cpu.state.v.read_raw(8).unwrap(), u128::from(f32::to_bits(-2.0)));
        assert_eq!(cpu.state.v.read_raw(10).unwrap(), u128::from(f64::to_bits(3.0)));
        assert_eq!(cpu.state.v.read_raw(12).unwrap(), u128::from(f32::to_bits(-2.0)));
        assert_eq!(cpu.state.fpsr, 0x20 | (1 << 4)); // Only FRINTX reports IXC.
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.pc, loaded.entry_point + 32);
    }

    #[test]
    fn scalar_frint_rejects_nan_unsupported_controls_and_reserved_types_transactionally() {
        let image = fixture(&[0x1E24_4020]); // FRINTN S0, S1
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::NAN.to_bits())).unwrap();
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.fpsr = 0x21;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E24_4020))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x21);

        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.25))).unwrap();
        cpu.state.fpcr = 1 << 24;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E24_4020))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);

        let invalid = 0x1EA4_4020; // FRINTN with reserved ftype=10.
        let invalid_image = fixture(&[invalid]);
        let loaded = load_static_elf64_aarch64(&invalid_image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.25))).unwrap();
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(invalid))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
    }

    #[test]
    fn scalar_fcvtzs_fcvtzu_reject_unsupported_inputs_transactionally() {
        let image = fixture(&[0x1E38_0020]); // FCVTZS W0, S1
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.5))).unwrap();
        cpu.state.x[0] = 0x55AA;
        cpu.state.fpcr = 1 << 24; // unsupported FPCR control, not RMode
        cpu.state.fpsr = 0x21;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E38_0020))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.x[0], 0x55AA);
        assert_eq!(cpu.state.fpsr, 0x21);

        for (instruction, input) in [
            (0x1E38_0020, u128::from(f32::INFINITY.to_bits())),
            (0x1E38_0020, u128::from(f32::to_bits(2_147_483_648.0))),
            (0x1EB8_0020, u128::from(f32::to_bits(1.0))), // reserved ftype=10
            (0x1EF8_0020, u128::from(f32::to_bits(1.0))), // reserved ftype=11
        ] {
            let invalid_image = fixture(&[instruction]);
            let loaded = load_static_elf64_aarch64(&invalid_image, 4 * 1024 * 1024).unwrap();
            let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
            let mut memory = loaded.memory;
            cpu.state.v.write_raw(1, input).unwrap();
            cpu.state.x[0] = 0x55AA;
            cpu.state.fpsr = 0x21;
            assert_eq!(
                cpu.run_slice(&mut memory, 1),
                CpuExit::Fault(CpuFault::UnsupportedInstruction(instruction))
            );
            assert_eq!(cpu.state.pc, loaded.entry_point);
            assert_eq!(cpu.state.x[0], 0x55AA);
            assert_eq!(cpu.state.fpsr, 0x21);
        }
    }

    #[test]
    fn executes_scalar_fmax_fmin_single_and_double() {
        let image = fixture(&[
            0x1E22_4820, // FMAX S0, S1, S2
            0x1E65_5883, // FMIN D3, D4, D5
            0x1E68_48E6, // FMAX D6, D7, D8
            0x1E2B_5949, // FMIN S9, S10, S11
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        for register in [0usize, 3, 6, 9] {
            cpu.state.v.write_raw(register, u128::MAX).unwrap();
        }
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(-3.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(5.0))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::NEG_INFINITY.to_bits())).unwrap();
        cpu.state.v.write_raw(5, u128::from(f64::to_bits(2.0))).unwrap();
        cpu.state.v.write_raw(7, u128::from(0x8000_0000_0000_0000u64)).unwrap();
        cpu.state.v.write_raw(8, u128::from(0u64)).unwrap();
        cpu.state.v.write_raw(10, u128::from(0x8000_0000u32)).unwrap();
        cpu.state.v.write_raw(11, u128::from(0u32)).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0xA5;

        assert_eq!(cpu.run_slice(&mut memory, 4), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(5.0)));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::NEG_INFINITY.to_bits()));
        assert_eq!(cpu.state.v.read_raw(6).unwrap(), u128::from(0u64));
        assert_eq!(cpu.state.v.read_raw(9).unwrap(), u128::from(0x8000_0000u32));
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0xA5);
    }

    #[test]
    fn scalar_fmax_fmin_reject_nan_and_nondefault_fpcr_transactionally() {
        let image = fixture(&[
            0x1E22_4820, // FMAX S0, S1, S2
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::NAN.to_bits())).unwrap();
        cpu.state.pstate = 0x6123_4567;
        cpu.state.fpsr = 0x21;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_4820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.pstate, 0x6123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(2, u128::from(f32::to_bits(2.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_4820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.pstate, 0x6123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);
    }

    #[test]
    fn scalar_fmax_fmin_reject_reserved_element_type() {
        let image = fixture(&[
            0x1EA2_4820, // FMAX reserved ftype=10
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1EA2_4820))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
    }

    #[test]
    fn executes_scalar_fcvt_d_to_s_and_fcvt_s_to_d_with_sticky_fpsr() {
        let image = fixture(&[
            0x1E62_4020, // FCVT S0, D1
            0x1E22_C062, // FCVT D2, S3
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f64::to_bits(1.0 + 2f64.powi(-24)))).unwrap();
        cpu.state.v.write_raw(3, u128::from(1u32)).unwrap(); // Smallest binary32 subnormal.
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(2, u128::MAX).unwrap();
        cpu.state.fpsr = 0x20;
        cpu.state.pstate = 0xA123_4567;

        assert_eq!(
            cpu.run_slice(&mut memory, 4),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(1.0)));
        assert_eq!(
            cpu.state.v.read_raw(2).unwrap(),
            u128::from(f64::to_bits(f64::from(f32::from_bits(1))))
        );
        assert_eq!(cpu.state.fpsr, 0x20 | (1 << 4));
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.pc, loaded.entry_point + 12);
    }

    #[test]
    fn scalar_fcvt_precision_honors_directed_rounding_and_rejects_nan_transactionally() {
        let image = fixture(&[0x1E62_4020]); // FCVT S0, D1
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(f64::to_bits(1.0 + 2f64.powi(-24)))).unwrap();
        cpu.state.fpcr = 1 << 22; // Toward +infinity.
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(
            cpu.state.v.read_raw(0).unwrap(),
            u128::from(f32::to_bits(1.0 + 2f32.powi(-23)))
        );
        assert_eq!(cpu.state.fpsr & (1 << 4), 1 << 4);

        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(f64::NAN.to_bits())).unwrap();
        cpu.state.fpsr = 0x20;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E62_4020))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x20);
    }

    #[test]
    fn executes_advsimd_integer_and_orr_eor_for_q1_and_q0_vectors() {
        let image = fixture(&[
            0x4E22_1C20, // AND V0.16B, V1.16B, V2.16B
            0x4EA5_1C83, // ORR V3.16B, V4.16B, V5.16B
            0x6E28_1CE6, // EOR V6.16B, V7.16B, V8.16B
            0x0E2B_1D49, // AND V9.8B, V10.8B, V11.8B
            0x0EAE_1DAC, // ORR V12.8B, V13.8B, V14.8B
            0x2E31_1E0F, // EOR V15.8B, V16.8B, V17.8B
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let pattern_a = u128::from(u64::MAX) << 64 | 0xFFFF_0000_FFFF_0000;
        let pattern_b = 0x0F0F_F0F0_00FF_FF00u128 << 64 | 0x0F0F_F0F0_00FF_FF00;
        cpu.state.v.write_raw(1, pattern_a).unwrap();
        cpu.state.v.write_raw(2, pattern_b).unwrap();
        cpu.state.v.write_raw(4, 0x1000_0000_0000_0001_8000_0000_0000_0001).unwrap();
        cpu.state.v.write_raw(5, 0x0000_0000_0000_0002_4000_0000_0000_0002).unwrap();
        cpu.state.v.write_raw(7, 0xAAAA_5555_F0F0_0F0F_1234_5678_9ABC_DEF0).unwrap();
        cpu.state.v.write_raw(8, 0x5555_AAAA_0F0F_F0F0_FFFF_0000_1111_2222).unwrap();

        cpu.state.v.write_raw(10, u128::MAX).unwrap();
        cpu.state.v.write_raw(11, 0x00FF_00FF_00FF_00FF_F0F0_F0F0_F0F0_F0F0).unwrap();
        cpu.state.v.write_raw(13, 0x1000_0000_0000_0001_F000_0000_0000_000F).unwrap();
        cpu.state.v.write_raw(14, 0x0000_0000_0000_0002_0F00_0000_0000_00F0).unwrap();
        cpu.state.v.write_raw(16, u128::MAX).unwrap();
        cpu.state.v.write_raw(17, 0xAAAA_AAAA_5555_5555_F0F0_F0F0_0F0F_0F0F).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x65;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), pattern_a & pattern_b);
        assert_eq!(
            cpu.state.v.read_raw(3).unwrap(),
            0x1000_0000_0000_0003_C000_0000_0000_0003
        );
        assert_eq!(
            cpu.state.v.read_raw(6).unwrap(),
            0xFFFF_FFFF_FFFF_FFFF_EDCB_5678_8BAD_FCD2
        );
        assert_eq!(
            cpu.state.v.read_raw(9).unwrap(),
            u128::from(0xF0F0_F0F0_F0F0_F0F0u64)
        );
        assert_eq!(
            cpu.state.v.read_raw(12).unwrap(),
            0xFF00_0000_0000_00FF
        );
        assert_eq!(
            cpu.state.v.read_raw(15).unwrap(),
            0x0F0F_0F0F_F0F0_F0F0
        );
        assert_eq!(cpu.state.v.read_raw(9).unwrap() >> 64, 0);
        assert_eq!(cpu.state.v.read_raw(12).unwrap() >> 64, 0);
        assert_eq!(cpu.state.v.read_raw(15).unwrap() >> 64, 0);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x65);
    }

    #[test]
    fn advsimd_logical_operations_support_destination_aliasing() {
        let image = fixture(&[
            0x4E22_1C21, // AND V1.16B, V1.16B, V2.16B
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, 0xFFFF_0000_1234_5678_0F0F_F0F0_AAAA_5555).unwrap();
        cpu.state.v.write_raw(2, 0x00FF_FF00_0FFF_FF00_F0F0_0F0F_5555_AAAA).unwrap();
        let expected = cpu.state.v.read_raw(1).unwrap() & cpu.state.v.read_raw(2).unwrap();
        assert_eq!(
            cpu.run_slice(&mut memory, 2),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(1).unwrap(), expected);
    }

    #[test]
    fn executes_advsimd_integer_bic_orn_for_q1_and_q0_vectors() {
        let image = fixture(&[
            0x4E62_1C20, // BIC V0.16B, V1.16B, V2.16B
            0x4EE5_1C83, // ORN V3.16B, V4.16B, V5.16B
            0x0E68_1CE6, // BIC V6.8B, V7.8B, V8.8B
            0x0EEB_1D49, // ORN V9.8B, V10.8B, V11.8B
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        let bic_q1_lhs = 0xFFFF_0000_FFFF_0000_1234_5678_9ABC_DEF0u128;
        let bic_q1_rhs = 0x0F0F_F0F0_00FF_FF00_F0F0_0F0F_5555_AAAAu128;
        let orn_q1_lhs = 0x8000_0000_0000_0001_7FFF_FFFF_FFFF_FFFFu128;
        let orn_q1_rhs = 0x0000_0000_0000_0002_FFFF_0000_0000_0000u128;
        let bic_q0_lhs = 0xFFFF_0000_AAAA_5555_1234_5678_9ABC_DEF0u128;
        let bic_q0_rhs = 0x00FF_FF00_FFFF_0000_F0F0_0F0F_5555_AAAAu128;
        let orn_q0_lhs = 0xAAAA_BBBB_CCCC_DDDD_0123_4567_89AB_CDEFu128;
        let orn_q0_rhs = 0x0000_0000_FFFF_FFFF_FFFF_0000_1357_9BDFu128;

        cpu.state.v.write_raw(1, bic_q1_lhs).unwrap();
        cpu.state.v.write_raw(2, bic_q1_rhs).unwrap();
        cpu.state.v.write_raw(4, orn_q1_lhs).unwrap();
        cpu.state.v.write_raw(5, orn_q1_rhs).unwrap();
        cpu.state.v.write_raw(7, bic_q0_lhs).unwrap();
        cpu.state.v.write_raw(8, bic_q0_rhs).unwrap();
        cpu.state.v.write_raw(10, orn_q0_lhs).unwrap();
        cpu.state.v.write_raw(11, orn_q0_rhs).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x65;

        assert_eq!(
            cpu.run_slice(&mut memory, 5),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), bic_q1_lhs & !bic_q1_rhs);
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), orn_q1_lhs | !orn_q1_rhs);

        let low_64_mask = u128::from(u64::MAX);
        let bic_q0_result = (bic_q0_lhs & !bic_q0_rhs) & low_64_mask;
        let orn_q0_result = (orn_q0_lhs | !orn_q0_rhs) & low_64_mask;
        assert_eq!(cpu.state.v.read_raw(6).unwrap(), bic_q0_result);
        assert_eq!(cpu.state.v.read_raw(9).unwrap(), orn_q0_result);
        assert_eq!(cpu.state.v.read_raw(6).unwrap() >> 64, 0);
        assert_eq!(cpu.state.v.read_raw(9).unwrap() >> 64, 0);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x65);
    }

    #[test]
    fn advsimd_bic_orn_support_destination_aliasing() {
        let image = fixture(&[
            0x4E62_1C21, // BIC V1.16B, V1.16B, V2.16B (Vd = Vn)
            0x4EE5_1C85, // ORN V5.16B, V4.16B, V5.16B (Vd = Vm)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let bic_lhs = 0xFFFF_0000_1234_5678_0F0F_F0F0_AAAA_5555u128;
        let bic_rhs = 0x00FF_FF00_0FFF_FF00_F0F0_0F0F_5555_AAAAu128;
        let orn_lhs = 0x1234_5678_9ABC_DEF0_FFFF_0000_AAAA_5555u128;
        let orn_rhs = 0xFEDC_BA98_7654_3210_0F0F_F0F0_5555_AAAAu128;
        cpu.state.v.write_raw(1, bic_lhs).unwrap();
        cpu.state.v.write_raw(2, bic_rhs).unwrap();
        cpu.state.v.write_raw(4, orn_lhs).unwrap();
        cpu.state.v.write_raw(5, orn_rhs).unwrap();
        let expected_bic = bic_lhs & !bic_rhs;
        let expected_orn = orn_lhs | !orn_rhs;

        assert_eq!(
            cpu.run_slice(&mut memory, 3),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(1).unwrap(), expected_bic);
        assert_eq!(cpu.state.v.read_raw(5).unwrap(), expected_orn);
    }

    #[test]
    fn executes_advsimd_bsl_bit_bif_for_q1_and_q0_vectors() {
        let image = fixture(&[
            0x6E62_1C20, // BSL V0.16B, V1.16B, V2.16B
            0x6EA5_1C83, // BIT V3.16B, V4.16B, V5.16B
            0x6EE8_1CE6, // BIF V6.16B, V7.16B, V8.16B
            0x2E6B_1D49, // BSL V9.8B, V10.8B, V11.8B
            0x2EAE_1DAC, // BIT V12.8B, V13.8B, V14.8B
            0x2EF1_1E0F, // BIF V15.8B, V16.8B, V17.8B
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        let bsl_q1_old = 0xAAAA_AAAA_5555_5555_F0F0_F0F0_0F0F_0F0Fu128;
        let bsl_q1_vn = 0x1234_5678_9ABC_DEF0_1111_2222_3333_4444u128;
        let bsl_q1_vm = 0xFFFF_0000_0000_FFFF_0123_4567_89AB_CDEFu128;
        let bit_q1_old = 0x0F0F_F0F0_AAAA_5555_3333_CCCC_9696_6969u128;
        let bit_q1_vn = 0xFFFF_0000_FFFF_0000_1234_5678_9ABC_DEF0u128;
        let bit_q1_vm = 0xAAAA_5555_0F0F_F0F0_5555_AAAA_F0F0_0F0Fu128;
        let bif_q1_old = 0xFEDC_BA98_7654_3210_0F0F_F0F0_5555_AAAAu128;
        let bif_q1_vn = 0x0000_FFFF_FFFF_0000_1234_5678_9ABC_DEF0u128;
        let bif_q1_vm = 0x3333_CCCC_9696_6969_AAAA_5555_0F0F_F0F0u128;

        let bsl_q0_old = 0x1111_2222_3333_4444_F0F0_0F0F_AAAA_5555u128;
        let bsl_q0_vn = 0x9999_AAAA_BBBB_CCCC_1234_5678_9ABC_DEF0u128;
        let bsl_q0_vm = 0xEEEE_DDDD_CCCC_BBBB_0F0F_F0F0_5555_AAAAu128;
        let bit_q0_old = 0xABCD_EF01_2345_6789_0F0F_F0F0_AAAA_5555u128;
        let bit_q0_vn = 0x0123_4567_89AB_CDEF_FFFF_0000_5555_AAAAu128;
        let bit_q0_vm = 0x7654_3210_FEDC_BA98_3333_CCCC_9696_6969u128;
        let bif_q0_old = 0x1357_9BDF_2468_ACE0_FFFF_0000_0F0F_F0F0u128;
        let bif_q0_vn = 0xAAAA_5555_3333_CCCC_0123_4567_89AB_CDEFu128;
        let bif_q0_vm = 0x0F0F_F0F0_5555_AAAA_9696_6969_3333_CCCCu128;

        cpu.state.v.write_raw(0, bsl_q1_old).unwrap();
        cpu.state.v.write_raw(1, bsl_q1_vn).unwrap();
        cpu.state.v.write_raw(2, bsl_q1_vm).unwrap();
        cpu.state.v.write_raw(3, bit_q1_old).unwrap();
        cpu.state.v.write_raw(4, bit_q1_vn).unwrap();
        cpu.state.v.write_raw(5, bit_q1_vm).unwrap();
        cpu.state.v.write_raw(6, bif_q1_old).unwrap();
        cpu.state.v.write_raw(7, bif_q1_vn).unwrap();
        cpu.state.v.write_raw(8, bif_q1_vm).unwrap();
        cpu.state.v.write_raw(9, bsl_q0_old).unwrap();
        cpu.state.v.write_raw(10, bsl_q0_vn).unwrap();
        cpu.state.v.write_raw(11, bsl_q0_vm).unwrap();
        cpu.state.v.write_raw(12, bit_q0_old).unwrap();
        cpu.state.v.write_raw(13, bit_q0_vn).unwrap();
        cpu.state.v.write_raw(14, bit_q0_vm).unwrap();
        cpu.state.v.write_raw(15, bif_q0_old).unwrap();
        cpu.state.v.write_raw(16, bif_q0_vn).unwrap();
        cpu.state.v.write_raw(17, bif_q0_vm).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x65;

        assert_eq!(
            cpu.run_slice(&mut memory, 7),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        let bsl_q1_result = bsl_q1_vm ^ ((bsl_q1_vm ^ bsl_q1_vn) & bsl_q1_old);
        let bit_q1_result = bit_q1_old ^ ((bit_q1_old ^ bit_q1_vn) & bit_q1_vm);
        let bif_q1_result = bif_q1_old ^ ((bif_q1_old ^ bif_q1_vn) & !bif_q1_vm);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), bsl_q1_result);
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), bit_q1_result);
        assert_eq!(cpu.state.v.read_raw(6).unwrap(), bif_q1_result);

        let low_64_mask = u128::from(u64::MAX);
        let bsl_q0_result = (bsl_q0_vm ^ ((bsl_q0_vm ^ bsl_q0_vn) & bsl_q0_old)) & low_64_mask;
        let bit_q0_result = (bit_q0_old ^ ((bit_q0_old ^ bit_q0_vn) & bit_q0_vm)) & low_64_mask;
        let bif_q0_result = (bif_q0_old ^ ((bif_q0_old ^ bif_q0_vn) & !bif_q0_vm)) & low_64_mask;
        assert_eq!(cpu.state.v.read_raw(9).unwrap(), bsl_q0_result);
        assert_eq!(cpu.state.v.read_raw(12).unwrap(), bit_q0_result);
        assert_eq!(cpu.state.v.read_raw(15).unwrap(), bif_q0_result);
        assert_eq!(cpu.state.v.read_raw(9).unwrap() >> 64, 0);
        assert_eq!(cpu.state.v.read_raw(12).unwrap() >> 64, 0);
        assert_eq!(cpu.state.v.read_raw(15).unwrap() >> 64, 0);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x65);
    }

    #[test]
    fn advsimd_bsl_bit_bif_support_destination_aliasing() {
        let image = fixture(&[
            0x6E62_1C21, // BSL V1.16B, V1.16B, V2.16B (Vd = Vn)
            0x6EA5_1C85, // BIT V5.16B, V4.16B, V5.16B (Vd = Vm)
            0x6EE8_1CE8, // BIF V8.16B, V7.16B, V8.16B (Vd = Vm)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        let bsl_old = 0xF0F0_0F0F_AAAA_5555_1234_5678_9ABC_DEF0u128;
        let bsl_vm = 0x0F0F_F0F0_5555_AAAA_FEDC_BA98_7654_3210u128;
        let bit_old = 0xAAAA_5555_3333_CCCC_0F0F_F0F0_9696_6969u128;
        let bit_vn = 0xFFFF_0000_1234_5678_5555_AAAA_0F0F_F0F0u128;
        let bif_old = 0x0123_4567_89AB_CDEF_FFFF_0000_5555_AAAAu128;
        let bif_vn = 0xFEDC_BA98_7654_3210_0F0F_F0F0_AAAA_5555u128;

        cpu.state.v.write_raw(1, bsl_old).unwrap();
        cpu.state.v.write_raw(2, bsl_vm).unwrap();
        cpu.state.v.write_raw(4, bit_vn).unwrap();
        cpu.state.v.write_raw(5, bit_old).unwrap();
        cpu.state.v.write_raw(7, bif_vn).unwrap();
        cpu.state.v.write_raw(8, bif_old).unwrap();

        let expected_bsl = bsl_vm ^ ((bsl_vm ^ bsl_old) & bsl_old);
        let expected_bit = bit_old ^ ((bit_old ^ bit_vn) & bit_old);
        let expected_bif = bif_old ^ ((bif_old ^ bif_vn) & !bif_old);

        assert_eq!(
            cpu.run_slice(&mut memory, 4),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(1).unwrap(), expected_bsl);
        assert_eq!(cpu.state.v.read_raw(5).unwrap(), expected_bit);
        assert_eq!(cpu.state.v.read_raw(8).unwrap(), expected_bif);
    }

    #[test]
    fn executes_advsimd_not_and_rbit_for_q1_and_q0_vectors() {
        let image = fixture(&[
            0x6E20_5820, // NOT V0.16B, V1.16B
            0x2E20_5862, // NOT V2.8B, V3.8B
            0x6E60_58A4, // RBIT V4.16B, V5.16B
            0x2E60_58E6, // RBIT V6.8B, V7.8B
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        let not_q1_source = 0x0123_4567_89AB_CDEF_F0F0_0F0F_AAAA_5555u128;
        let not_q0_source = 0xFEDC_BA98_7654_3210_1357_9BDF_2468_ACE0u128;
        let rbit_q1_source = 0x0123_4567_89AB_CDEF_F0F0_0F0F_AAAA_5555u128;
        let rbit_q0_source = 0xFEDC_BA98_7654_3210_1357_9BDF_2468_ACE0u128;

        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, not_q1_source).unwrap();
        cpu.state.v.write_raw(2, u128::MAX).unwrap();
        cpu.state.v.write_raw(3, not_q0_source).unwrap();
        cpu.state.v.write_raw(4, 0).unwrap();
        cpu.state.v.write_raw(5, rbit_q1_source).unwrap();
        cpu.state.v.write_raw(6, u128::MAX).unwrap();
        cpu.state.v.write_raw(7, rbit_q0_source).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x65;

        assert_eq!(
            cpu.run_slice(&mut memory, 5),
            CpuExit::SupervisorCall { immediate: 0 }
        );

        let low_64_mask = u128::from(u64::MAX);
        let reverse_bytes = |value: u128, byte_count: usize| {
            let mut result = 0u128;
            for byte_index in 0..byte_count {
                let byte = (value >> (byte_index * 8)) as u8;
                result |= u128::from(byte.reverse_bits()) << (byte_index * 8);
            }
            result
        };

        assert_eq!(cpu.state.v.read_raw(0).unwrap(), !not_q1_source);
        assert_eq!(cpu.state.v.read_raw(2).unwrap(), (!not_q0_source) & low_64_mask);
        assert_eq!(cpu.state.v.read_raw(4).unwrap(), reverse_bytes(rbit_q1_source, 16));
        assert_eq!(cpu.state.v.read_raw(6).unwrap(), reverse_bytes(rbit_q0_source, 8));
        assert_eq!(cpu.state.v.read_raw(2).unwrap() >> 64, 0);
        assert_eq!(cpu.state.v.read_raw(6).unwrap() >> 64, 0);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x65);
    }

    #[test]
    fn advsimd_not_and_rbit_support_destination_aliasing() {
        let image = fixture(&[
            0x6E20_5821, // NOT V1.16B, V1.16B (Vd = Vn)
            0x6E60_58A5, // RBIT V5.16B, V5.16B (Vd = Vn)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let not_source = 0xFFFF_0000_1234_5678_0F0F_F0F0_AAAA_5555u128;
        let rbit_source = 0xFEDC_BA98_7654_3210_1357_9BDF_2468_ACE0u128;
        cpu.state.v.write_raw(1, not_source).unwrap();
        cpu.state.v.write_raw(5, rbit_source).unwrap();

        let mut expected_rbit = 0u128;
        for byte_index in 0..16 {
            let byte = (rbit_source >> (byte_index * 8)) as u8;
            expected_rbit |= u128::from(byte.reverse_bits()) << (byte_index * 8);
        }

        assert_eq!(
            cpu.run_slice(&mut memory, 3),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(1).unwrap(), !not_source);
        assert_eq!(cpu.state.v.read_raw(5).unwrap(), expected_rbit);
    }

    #[test]
    fn executes_advsimd_cnt_for_q1_and_q0_vectors() {
        let image = fixture(&[
            0x4E20_5820, // CNT V0.16B, V1.16B
            0x0E20_5862, // CNT V2.8B, V3.8B
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        let q1_source = 0xFF00_8040_2010_0804_0201_0001_7F80_AA55u128;
        let q0_source = 0xFEDC_BA98_7654_3210_1357_9BDF_2468_ACE0u128;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, q1_source).unwrap();
        cpu.state.v.write_raw(2, u128::MAX).unwrap();
        cpu.state.v.write_raw(3, q0_source).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x65;

        assert_eq!(
            cpu.run_slice(&mut memory, 3),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        let count_bytes = |value: u128, byte_count: usize| {
            let mut result = 0u128;
            for byte_index in 0..byte_count {
                let byte = (value >> (byte_index * 8)) as u8;
                result |= u128::from(byte.count_ones() as u8) << (byte_index * 8);
            }
            result
        };
        let low_64_mask = u128::from(u64::MAX);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), count_bytes(q1_source, 16));
        assert_eq!(cpu.state.v.read_raw(2).unwrap(), count_bytes(q0_source, 8) & low_64_mask);
        assert_eq!(cpu.state.v.read_raw(2).unwrap() >> 64, 0);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x65);
    }

    #[test]
    fn advsimd_cnt_supports_destination_aliasing() {
        let image = fixture(&[
            0x4E20_5821, // CNT V1.16B, V1.16B (Vd = Vn)
            0x0E20_58A5, // CNT V5.8B, V5.8B (Vd = Vn)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let q1_source = 0xFFFF_0000_1234_5678_0F0F_F0F0_AAAA_5555u128;
        let q0_source = 0xFEDC_BA98_7654_3210_1357_9BDF_2468_ACE0u128;
        cpu.state.v.write_raw(1, q1_source).unwrap();
        cpu.state.v.write_raw(5, q0_source).unwrap();

        let count_bytes = |value: u128, byte_count: usize| {
            let mut result = 0u128;
            for byte_index in 0..byte_count {
                let byte = (value >> (byte_index * 8)) as u8;
                result |= u128::from(byte.count_ones() as u8) << (byte_index * 8);
            }
            result
        };
        assert_eq!(
            cpu.run_slice(&mut memory, 3),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(1).unwrap(), count_bytes(q1_source, 16));
        assert_eq!(cpu.state.v.read_raw(5).unwrap(), count_bytes(q0_source, 8));
    }

    #[test]
    fn advsimd_cnt_rejects_reserved_element_sizes_transactionally() {
        for bad_instruction in [0x4E60_5820, 0x4EA0_5820, 0x4EE0_5820] {
            let image = fixture(&[bad_instruction, 0xD400_0001]);
            let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
            let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
            let mut memory = loaded.memory;
            cpu.state.v.write_raw(0, 0xFFFF_0000_1234_5678_9ABC_DEF0_FEDC_BA98).unwrap();
            cpu.state.v.write_raw(1, 0x0123_4567_89AB_CDEF_F0F0_0F0F_AAAA_5555).unwrap();
            cpu.state.pstate = 0xA123_4567;
            cpu.state.fpsr = 0x65;
            let original_destination = cpu.state.v.read_raw(0).unwrap();
            let original_pc = cpu.state.pc;

            assert_eq!(
                cpu.run_slice(&mut memory, 1),
                CpuExit::Fault(CpuFault::UnsupportedInstruction(bad_instruction))
            );
            assert_eq!(cpu.state.pc, original_pc);
            assert_eq!(cpu.state.v.read_raw(0).unwrap(), original_destination);
            assert_eq!(cpu.state.pstate, 0xA123_4567);
            assert_eq!(cpu.state.fpsr, 0x65);
        }
    }

    #[test]
    fn executes_advsimd_clz_cls_for_q1_and_q0_lane_widths() {
        let image = fixture(&[
            0x6E20_4820, // CLZ V0.16B, V1.16B
            0x2E20_4862, // CLZ V2.8B, V3.8B
            0x6E60_48A4, // CLZ V4.8H, V5.8H
            0x2E60_48E6, // CLZ V6.4H, V7.4H
            0x6EA0_4928, // CLZ V8.4S, V9.4S
            0x2EA0_496A, // CLZ V10.2S, V11.2S
            0x4E20_49AC, // CLS V12.16B, V13.16B
            0x0E20_49EE, // CLS V14.8B, V15.8B
            0x4E60_4A30, // CLS V16.8H, V17.8H
            0x0E60_4A72, // CLS V18.4H, V19.4H
            0x4EA0_4AB4, // CLS V20.4S, V21.4S
            0x0EA0_4AF6, // CLS V22.2S, V23.2S
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        // (Vd, Vn, element width, lane count, CLS?)
        let cases = [
            (0usize, 1usize, 8u32, 16usize, false),
            (2, 3, 8, 8, false),
            (4, 5, 16, 8, false),
            (6, 7, 16, 4, false),
            (8, 9, 32, 4, false),
            (10, 11, 32, 2, false),
            (12, 13, 8, 16, true),
            (14, 15, 8, 8, true),
            (16, 17, 16, 8, true),
            (18, 19, 16, 4, true),
            (20, 21, 32, 4, true),
            (22, 23, 32, 2, true),
        ];
        let make_vector = |element_bits: u32, lane_count: usize| {
            let mask = if element_bits == 32 {
                u32::MAX
            } else {
                (1u32 << element_bits) - 1
            };
            let sign = 1u32 << (element_bits - 1);
            let patterns = [
                0,
                mask,
                sign,
                sign | 1,
                sign | (mask >> 1),
                1u32 << (element_bits - 2),
                sign | (1u32 << (element_bits - 2)),
                mask >> 3,
            ];
            let mut vector = 0u128;
            for lane in 0..lane_count {
                vector |= u128::from(patterns[lane % patterns.len()])
                    << (lane * element_bits as usize);
            }
            vector
        };
        let expected = |value: u128, element_bits: u32, lane_count: usize, is_cls: bool| {
            let mut result = 0u128;
            for lane in 0..lane_count {
                let shift = lane * element_bits as usize;
                let lane_value = ((value >> shift) as u32)
                    & if element_bits == 32 {
                        u32::MAX
                    } else {
                        (1u32 << element_bits) - 1
                    };
                let count = if is_cls {
                    let sign = (lane_value >> (element_bits - 1)) & 1;
                    let mut count = 0u32;
                    for bit in (0..(element_bits - 1)).rev() {
                        if ((lane_value >> bit) & 1) == sign {
                            count += 1;
                        } else {
                            break;
                        }
                    }
                    count
                } else {
                    let mut count = 0u32;
                    for bit in (0..element_bits).rev() {
                        if ((lane_value >> bit) & 1) == 0 {
                            count += 1;
                        } else {
                            break;
                        }
                    }
                    count
                };
                result |= u128::from(count) << shift;
            }
            result
        };

        for (_, source, element_bits, lane_count, _) in cases {
            cpu.state.v.write_raw(source, make_vector(element_bits, lane_count)).unwrap();
        }
        for (destination, _, _, _, _) in cases {
            cpu.state.v.write_raw(destination, u128::MAX).unwrap();
        }
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x65;

        assert_eq!(
            cpu.run_slice(&mut memory, 13),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        for (destination, _source, element_bits, lane_count, is_cls) in cases {
            let source_value = make_vector(element_bits, lane_count);
            let expected_value = expected(source_value, element_bits, lane_count, is_cls);
            assert_eq!(cpu.state.v.read_raw(destination).unwrap(), expected_value);
            if lane_count * element_bits as usize == 64 {
                assert_eq!(cpu.state.v.read_raw(destination).unwrap() >> 64, 0);
            }
        }
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x65);
    }

    #[test]
    fn advsimd_clz_cls_support_destination_aliasing() {
        let image = fixture(&[
            0x6E20_4B18, // CLZ V24.16B, V24.16B
            0x4E60_4B39, // CLS V25.8H, V25.8H
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let clz_source = 0x80FF_0001_7F00_AAAA_5555_FF00_0100_0080u128;
        let cls_source = 0x8000_FFFF_4000_7FFF_8001_7FFE_0000_0001u128;
        cpu.state.v.write_raw(24, clz_source).unwrap();
        cpu.state.v.write_raw(25, cls_source).unwrap();

        let mut clz_expected = 0u128;
        for lane in 0..16 {
            let value = (clz_source >> (lane * 8)) as u8;
            clz_expected |= u128::from(value.leading_zeros() as u8) << (lane * 8);
        }
        let mut cls_expected = 0u128;
        for lane in 0..8 {
            let value = (cls_source >> (lane * 16)) as u16;
            let count = if value & 0x8000 == 0 {
                value.leading_zeros() - 1
            } else {
                value.leading_ones() - 1
            };
            cls_expected |= u128::from(count as u16) << (lane * 16);
        }

        assert_eq!(
            cpu.run_slice(&mut memory, 3),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(24).unwrap(), clz_expected);
        assert_eq!(cpu.state.v.read_raw(25).unwrap(), cls_expected);
    }

    #[test]
    fn advsimd_clz_cls_reject_reserved_64_bit_lanes_transactionally() {
        for bad_instruction in [
            0x6EE0_4820, // CLZ V0.1D, V1.1D (reserved)
            0x2EE0_4862, // CLZ Q=0 size=11 (reserved)
            0x4EE0_49AC, // CLS size=11 (reserved)
            0x0EE0_49EE, // CLS Q=0 size=11 (reserved)
        ] {
            let image = fixture(&[bad_instruction]);
            let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
            let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
            let mut memory = loaded.memory;
            let destination = (bad_instruction & 0x1f) as usize;
            cpu.state.v.write_raw(destination, 0xFFFF_0000_1234_5678_9ABC_DEF0_FEDC_BA98).unwrap();
            cpu.state.v.write_raw(1, 0x0123_4567_89AB_CDEF_F0F0_0F0F_AAAA_5555).unwrap();
            cpu.state.pstate = 0xA123_4567;
            cpu.state.fpsr = 0x65;
            let original_destination = cpu.state.v.read_raw(destination).unwrap();
            let original_pc = cpu.state.pc;

            assert_eq!(
                cpu.run_slice(&mut memory, 1),
                CpuExit::Fault(CpuFault::UnsupportedInstruction(bad_instruction))
            );
            assert_eq!(cpu.state.pc, original_pc);
            assert_eq!(cpu.state.v.read_raw(destination).unwrap(), original_destination);
            assert_eq!(cpu.state.pstate, 0xA123_4567);
            assert_eq!(cpu.state.fpsr, 0x65);
        }
    }

    #[test]
    fn executes_el0_tpidr_system_register_reads_and_write() {
        let image = fixture(&[
            0xD51B_D040, // MSR TPIDR_EL0, X0
            0xD53B_D041, // MRS X1, TPIDR_EL0
            0xD53B_D062, // MRS X2, TPIDRRO_EL0
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[0] = 0x1234_5678_9ABC_DEF0;
        cpu.state.tpidrro_el0 = 0x0FED_CBA9_8765_4321;

        assert_eq!(cpu.run_slice(&mut memory, 4), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.tpidr_el0, 0x1234_5678_9ABC_DEF0);
        assert_eq!(cpu.state.x[1], 0x1234_5678_9ABC_DEF0);
        assert_eq!(cpu.state.x[2], 0x0FED_CBA9_8765_4321);
    }

    #[test]
    fn rejects_el0_write_to_read_only_tpidrro_transactionally() {
        let image = fixture(&[0xD51B_D060]); // MSR TPIDRRO_EL0, X0 is not permitted at EL0.
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[0] = 0x1111_2222_3333_4444;
        cpu.state.tpidr_el0 = 0x5555_6666_7777_8888;
        cpu.state.tpidrro_el0 = 0x9999_AAAA_BBBB_CCCC;
        let original_pc = cpu.state.pc;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0xD51B_D060))
        );
        assert_eq!(cpu.state.pc, original_pc);
        assert_eq!(cpu.state.tpidr_el0, 0x5555_6666_7777_8888);
        assert_eq!(cpu.state.tpidrro_el0, 0x9999_AAAA_BBBB_CCCC);
    }

    #[test]
    fn executes_el0_mrs_for_nzcv_fpcr_fpsr_and_xzr() {
        let image = fixture(&[
            0xD53B_4200, // MRS X0, NZCV
            0xD53B_4401, // MRS X1, FPCR
            0xD53B_4422, // MRS X2, FPSR
            0xD53B_421F, // MRS XZR, NZCV
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpcr = 0x00C0_0000;
        cpu.state.fpsr = 0x0000_0015;

        assert_eq!(
            cpu.run_slice(&mut memory, 5),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.x[0], 0xA000_0000);
        assert_eq!(cpu.state.x[1], 0x00C0_0000);
        assert_eq!(cpu.state.x[2], 0x0000_0015);
        // MRS to XZR discards its result.
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpcr, 0x00C0_0000);
        assert_eq!(cpu.state.fpsr, 0x0000_0015);
    }

    #[test]
    fn executes_el0_msr_for_nzcv_fpcr_fpsr_and_xzr() {
        let image = fixture(&[
            0xD51B_4201, // MSR NZCV, X1
            0xD51B_4402, // MSR FPCR, X2
            0xD51B_4423, // MSR FPSR, X3
            0xD51B_421F, // MSR NZCV, XZR
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.pstate = 0x0123_4567;
        cpu.state.x[1] = 0xFFFF_FFFF_A000_0000;
        cpu.state.x[2] = 0xFFFF_FFFF_00C0_0000;
        cpu.state.x[3] = 0xFFFF_FFFF_0000_001F;

        assert_eq!(cpu.run_slice(&mut memory, 3), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpcr, 0x00C0_0000);
        assert_eq!(cpu.state.fpsr, 0x0000_001F);
        // MSR NZCV, XZR clears just NZCV and retains every unrelated PSTATE bit.
        assert_eq!(
            cpu.run_slice(&mut memory, 2),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.pstate, 0x0123_4567);
    }

    #[test]
    fn rejects_privileged_system_register_reads_transactionally() {
        let bad_instruction = 0xD538_000A; // MRS X10, MIDR_EL1: privileged at EL0.
        let image = fixture(&[bad_instruction, 0xD400_0001]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[10] = 0x1122_3344_5566_7788;
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpcr = 0x00C0_0000;
        cpu.state.fpsr = 0x0000_0015;
        let original_pc = cpu.state.pc;
        let original_x = cpu.state.x;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(bad_instruction))
        );
        assert_eq!(cpu.state.pc, original_pc);
        assert_eq!(cpu.state.x, original_x);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpcr, 0x00C0_0000);
        assert_eq!(cpu.state.fpsr, 0x0000_0015);
    }

    #[test]
    fn executes_advsimd_rev16_rev32_rev64_for_q0_and_q1() {
        let image = fixture(&[
            0x0E20_1820, // REV16 V0.8B, V1.8B
            0x4E20_1862, // REV16 V2.16B, V3.16B
            0x2E20_08A4, // REV32 V4.8B, V5.8B
            0x2E60_08E6, // REV32 V6.4H, V7.4H
            0x6E20_0928, // REV32 V8.16B, V9.16B
            0x6E60_096A, // REV32 V10.8H, V11.8H
            0x0E20_09AC, // REV64 V12.8B, V13.8B
            0x0E60_09EE, // REV64 V14.4H, V15.4H
            0x0EA0_0A30, // REV64 V16.2S, V17.2S
            0x4E20_0A72, // REV64 V18.16B, V19.16B
            0x4E60_0AB4, // REV64 V20.8H, V21.8H
            0x4EA0_0AF6, // REV64 V22.4S, V23.4S
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let pattern = 0x0F1E_2D3C_4B5A_6978_8796_A5B4_C3D2_E1F0u128;

        // (Vd, Vn, container width in bits, element width in bits, Q=1?)
        let cases = [
            (0usize, 1usize, 16usize, 8usize, false),
            (2, 3, 16, 8, true),
            (4, 5, 32, 8, false),
            (6, 7, 32, 16, false),
            (8, 9, 32, 8, true),
            (10, 11, 32, 16, true),
            (12, 13, 64, 8, false),
            (14, 15, 64, 16, false),
            (16, 17, 64, 32, false),
            (18, 19, 64, 8, true),
            (20, 21, 64, 16, true),
            (22, 23, 64, 32, true),
        ];
        let expected = |input: u128, container_bits: usize, element_bits: usize, q1: bool| {
            let active_bits = if q1 { 128usize } else { 64usize };
            let elements_per_container = container_bits / element_bits;
            let element_mask = (1u128 << element_bits) - 1;
            let mut output = 0u128;
            for container_start in (0..active_bits).step_by(container_bits) {
                for element in 0..elements_per_container {
                    let source_shift = container_start + element * element_bits;
                    let destination_shift = container_start
                        + (elements_per_container - 1 - element) * element_bits;
                    let value = (input >> source_shift) & element_mask;
                    output |= value << destination_shift;
                }
            }
            output
        };

        for (_, source, _, _, _) in cases {
            cpu.state.v.write_raw(source, pattern).unwrap();
        }
        for (destination, _, _, _, _) in cases {
            cpu.state.v.write_raw(destination, u128::MAX).unwrap();
        }
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x65;

        assert_eq!(
            cpu.run_slice(&mut memory, 13),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        for (destination, _, container_bits, element_bits, q1) in cases {
            assert_eq!(
                cpu.state.v.read_raw(destination).unwrap(),
                expected(pattern, container_bits, element_bits, q1)
            );
            if !q1 {
                assert_eq!(cpu.state.v.read_raw(destination).unwrap() >> 64, 0);
            }
        }
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x65);
    }

    #[test]
    fn advsimd_rev16_rev32_rev64_support_destination_aliasing() {
        let image = fixture(&[
            0x4E20_1B18, // REV16 V24.16B, V24.16B
            0x6E60_0B39, // REV32 V25.8H, V25.8H
            0x4EA0_0B5A, // REV64 V26.4S, V26.4S
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        let pattern_a = 0x0123_4567_89AB_CDEF_F0F0_0F0F_AAAA_5555u128;
        let pattern_b = 0xFEDC_BA98_7654_3210_1357_9BDF_2468_ACE0u128;
        let pattern_c = 0x0F1E_2D3C_4B5A_6978_8796_A5B4_C3D2_E1F0u128;
        cpu.state.v.write_raw(24, pattern_a).unwrap();
        cpu.state.v.write_raw(25, pattern_b).unwrap();
        cpu.state.v.write_raw(26, pattern_c).unwrap();

        let expected = |input: u128, container_bits: usize, element_bits: usize| {
            let elements_per_container = container_bits / element_bits;
            let mask = (1u128 << element_bits) - 1;
            let mut output = 0u128;
            for container_start in (0..128usize).step_by(container_bits) {
                for element in 0..elements_per_container {
                    let source_shift = container_start + element * element_bits;
                    let destination_shift = container_start
                        + (elements_per_container - 1 - element) * element_bits;
                    output |= ((input >> source_shift) & mask) << destination_shift;
                }
            }
            output
        };

        assert_eq!(
            cpu.run_slice(&mut memory, 4),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(24).unwrap(), expected(pattern_a, 16, 8));
        assert_eq!(cpu.state.v.read_raw(25).unwrap(), expected(pattern_b, 32, 16));
        assert_eq!(cpu.state.v.read_raw(26).unwrap(), expected(pattern_c, 64, 32));
    }

    #[test]
    fn advsimd_rev16_rev32_rev64_reject_reserved_arrangements_transactionally() {
        for bad_instruction in [
            0x4E60_1800, // REV16 size=01 (reserved)
            0x6EA0_0800, // REV32 size=10 (reserved)
            0x4EE0_0800, // REV64 size=11 (reserved)
            0x0EE0_0800, // REV64 Q=0 size=11 (reserved)
        ] {
            let image = fixture(&[bad_instruction]);
            let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
            let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
            let mut memory = loaded.memory;
            cpu.state.v.write_raw(0, 0xFFFF_0000_1234_5678_9ABC_DEF0_FEDC_BA98).unwrap();
            cpu.state.v.write_raw(1, 0x0123_4567_89AB_CDEF_F0F0_0F0F_AAAA_5555).unwrap();
            cpu.state.pstate = 0xA123_4567;
            cpu.state.fpsr = 0x65;
            let original_destination = cpu.state.v.read_raw(0).unwrap();
            let original_pc = cpu.state.pc;

            assert_eq!(
                cpu.run_slice(&mut memory, 1),
                CpuExit::Fault(CpuFault::UnsupportedInstruction(bad_instruction))
            );
            assert_eq!(cpu.state.pc, original_pc);
            assert_eq!(cpu.state.v.read_raw(0).unwrap(), original_destination);
            assert_eq!(cpu.state.pstate, 0xA123_4567);
            assert_eq!(cpu.state.fpsr, 0x65);
        }
    }

    #[test]
    fn executes_advsimd_integer_add_sub_across_lane_widths() {
        let image = fixture(&[
            0x4E22_8420, // ADD V0.16B, V1.16B, V2.16B
            0x6EB4_8672, // SUB V18.4S, V19.4S, V20.4S
            0x0E22_8420, // ADD V0.8B, V1.8B, V2.8B (Q=0 form)
            0x4EEB_8549, // ADD V9.2D, V10.2D, V11.2D
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        // 16-byte ADD wraps each byte independently.
        for lane in 0..16 {
            cpu.state.v.write_lane(1, 8, lane, 0xFE + lane as u128).unwrap();
            cpu.state.v.write_lane(2, 8, lane, 3).unwrap();
        }
        // 4x32-bit SUB wraps on underflow.
        for lane in 0..4 {
            cpu.state.v.write_lane(19, 32, lane, if lane == 0 { 0 } else { 100 + lane as u128 }).unwrap();
            cpu.state.v.write_lane(20, 32, lane, if lane == 0 { 1 } else { 30 }).unwrap();
        }
        // 2x64-bit ADD exercises the full-width carry/wrap behavior.
        cpu.state.v.write_lane(10, 64, 0, u64::MAX as u128).unwrap();
        cpu.state.v.write_lane(10, 64, 1, 0x1234).unwrap();
        cpu.state.v.write_lane(11, 64, 0, 1).unwrap();
        cpu.state.v.write_lane(11, 64, 1, 0x5678).unwrap();

        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(18, u128::MAX).unwrap();
        cpu.state.v.write_raw(9, u128::MAX).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x55;

        // Execute the first two instructions separately to inspect all lanes
        // before the Q=0 ADD overwrites V0.
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        for lane in 0..16 {
            assert_eq!(
                cpu.state.v.read_lane(0, 8, lane).unwrap(),
                ((0xFE + lane as u128) + 3) & 0xff
            );
        }
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x55);

        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_lane(18, 32, 0).unwrap(), u32::MAX as u128);
        for lane in 1..4 {
            assert_eq!(
                cpu.state.v.read_lane(18, 32, lane).unwrap(),
                (70 + lane as u128) & u128::from(u32::MAX)
            );
        }

        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_lane(0, 8, 0).unwrap(), 1);
        assert_eq!(cpu.state.v.read_lane(0, 8, 7).unwrap(), 8);
        assert_eq!(cpu.state.v.read_raw(0).unwrap() >> 64, 0); // Q=0 clears upper half.

        assert_eq!(cpu.run_slice(&mut memory, 2), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.v.read_lane(9, 64, 0).unwrap(), 0);
        assert_eq!(cpu.state.v.read_lane(9, 64, 1).unwrap(), 0x68AC);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x55);
    }

    #[test]
    fn advsimd_integer_add_supports_destination_aliasing_a_source() {
        let image = fixture(&[
            0x4E22_8421, // ADD V1.16B, V1.16B, V2.16B (Vd == Vn)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        for lane in 0..16 {
            cpu.state.v.write_lane(1, 8, lane, 0xF0 + lane as u128).unwrap();
            cpu.state.v.write_lane(2, 8, lane, 0x20 + lane as u128).unwrap();
        }
        assert_eq!(
            cpu.run_slice(&mut memory, 2),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        for lane in 0..16 {
            assert_eq!(
                cpu.state.v.read_lane(1, 8, lane).unwrap(),
                ((0xF0 + lane as u128) + (0x20 + lane as u128)) & 0xff
            );
        }
    }

    #[test]
    fn advsimd_integer_add_sub_rejects_reserved_q_size_without_mutation() {
        let invalid = 0x0EEB_8549; // ADD with Q=0 and size=64-bit lane.
        let image = fixture(&[invalid]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(invalid))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
    }

    #[test]
    fn executes_scalar_fmaxnm_fminnm_single_double_and_nan_number_selection() {
        let image = fixture(&[
            0x1E22_6820, // FMAXNM S0, S1, S2
            0x1E65_7883, // FMINNM D3, D4, D5
            0x1E68_68E6, // FMAXNM D6, D7, D8
            0x1E2B_7949, // FMINNM S9, S10, S11
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(0x7FC0_1234u32)).unwrap(); // quiet NaN
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(5.0))).unwrap();
        cpu.state.v.write_raw(4, u128::from(f64::to_bits(2.5))).unwrap();
        cpu.state.v.write_raw(5, u128::from(0x7FF8_0000_0000_1234u64)).unwrap(); // quiet NaN
        cpu.state.v.write_raw(7, u128::from(0x7FF0_0000_0000_1234u64)).unwrap(); // signaling NaN
        cpu.state.v.write_raw(8, u128::from(f64::to_bits(-9.0))).unwrap();
        cpu.state.v.write_raw(10, u128::from(f32::to_bits(8.0))).unwrap();
        cpu.state.v.write_raw(11, u128::from(0x7F80_1234u32)).unwrap(); // signaling NaN
        cpu.state.fpsr = 0x20;

        assert_eq!(
            cpu.run_slice(&mut memory, 8),
            CpuExit::SupervisorCall { immediate: 0 }
        );
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(5.0)));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(f64::to_bits(2.5)));
        assert_eq!(cpu.state.v.read_raw(6).unwrap(), u128::from(f64::to_bits(-9.0)));
        assert_eq!(cpu.state.v.read_raw(9).unwrap(), u128::from(f32::to_bits(8.0)));
        assert_eq!(cpu.state.fpsr, 0x20 | 1); // Signaling NaNs accumulate FPSR.IOC.
        assert_eq!(cpu.state.pc, loaded.entry_point + 20);
    }

    #[test]
    fn scalar_fmaxnm_fminnm_reject_both_nan_operands_transactionally() {
        let instruction = 0x1E22_6820; // FMAXNM S0, S1, S2
        let image = fixture(&[instruction]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(0x7FC0_0001u32)).unwrap();
        cpu.state.v.write_raw(2, u128::from(0x7F80_0001u32)).unwrap();
        cpu.state.fpsr = 0x20;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(instruction))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.fpsr, 0x20);
    }

    #[test]
    fn executes_scalar_fmov_immediate_single_and_double() {
        let image = fixture(&[
            0x1E2E_1000, // FMOV S0, #1.0
            0x1E7E_1001, // FMOV D1, #-1.0
            0x1E2F_1002, // FMOV S2, #1.5
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::MAX).unwrap();
        cpu.state.v.write_raw(2, u128::MAX).unwrap();
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0xA5;

        assert_eq!(cpu.run_slice(&mut memory, 3), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(f32::to_bits(1.0)));
        assert_eq!(cpu.state.v.read_raw(1).unwrap(), u128::from(f64::to_bits(-1.0)));
        assert_eq!(cpu.state.v.read_raw(2).unwrap(), u128::from(f32::to_bits(1.5)));
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0xA5);
    }

    #[test]
    fn scalar_fmov_immediate_rejects_reserved_element_type_without_mutation() {
        let image = fixture(&[
            0x1EA2_1000, // reserved ftype=10
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.pstate = 0x6123_4567;
        cpu.state.fpsr = 0x21;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1EA2_1000))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
        assert_eq!(cpu.state.pstate, 0x6123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);
    }

    #[test]
    fn executes_scalar_fcsel_single_and_double_for_true_and_false_conditions() {
        let image = fixture(&[
            0x1E22_0C20, // FCSEL S0, S1, S2, EQ
            0x1E65_1C83, // FCSEL D3, D4, D5, NE
            0x1E28_BCE6, // FCSEL S6, S7, S8, LT
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(0x7FC1_2345u32)).unwrap();
        cpu.state.v.write_raw(2, u128::from(0x3F80_0000u32)).unwrap();
        cpu.state.v.write_raw(3, u128::MAX).unwrap();
        cpu.state.v.write_raw(4, u128::from(0x7FF8_1234_5678_9ABCu64)).unwrap();
        cpu.state.v.write_raw(5, u128::from(0x4008_0000_0000_0000u64)).unwrap();
        cpu.state.v.write_raw(6, u128::MAX).unwrap();
        cpu.state.v.write_raw(7, u128::from(0x3F00_0000u32)).unwrap();
        cpu.state.v.write_raw(8, u128::from(0xBF00_0000u32)).unwrap();
        cpu.state.pstate = 0x4123_4567; // Z=1: EQ true, NE false, LT false.
        cpu.state.fpsr = 0xA5;

        assert_eq!(cpu.run_slice(&mut memory, 3), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(0x7FC1_2345u32));
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), u128::from(0x4008_0000_0000_0000u64));
        assert_eq!(cpu.state.v.read_raw(6).unwrap(), u128::from(0xBF00_0000u32));
        assert_eq!(cpu.state.pstate, 0x4123_4567);
        assert_eq!(cpu.state.fpsr, 0xA5);
    }

    #[test]
    fn scalar_fcsel_nv_is_always_true_and_rejects_unsupported_element_types() {
        let image = fixture(&[
            0x1E22_FC20, // FCSEL S0, S1, S2, NV
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        cpu.state.v.write_raw(1, u128::from(0xDEAD_BEEFu32)).unwrap();
        cpu.state.v.write_raw(2, u128::from(0x1234_5678u32)).unwrap();
        cpu.state.pstate = 0;
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::from(0xDEAD_BEEFu32));
        assert_eq!(cpu.state.pstate, 0);

        let invalid = fixture(&[0x1EA2_0C20]); // ftype=10 is reserved
        let loaded = load_static_elf64_aarch64(&invalid, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(0, u128::MAX).unwrap();
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1EA2_0C20))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), u128::MAX);
    }

    #[test]
    fn executes_csel_csinc_csinv_and_csneg_conditionally() {
        let image = fixture(&[
            0xD280_0541, // MOVZ X1, #42
            0xD280_0C62, // MOVZ X2, #99
            0xF100_A83F, // SUBS XZR, X1, #42 -> Z=1
            0x9A82_0023, // CSEL X3, X1, X2, EQ
            0x9A82_1424, // CSINC X4, X1, X2, NE
            0xDA82_1025, // CSINV X5, X1, X2, NE
            0xDA82_1426, // CSNEG X6, X1, X2, NE
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[3], 42);
        assert_eq!(cpu.state.x[4], 100);
        assert_eq!(cpu.state.x[5], !99u64);
        assert_eq!(cpu.state.x[6], 99u64.wrapping_neg());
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
    fn svc_records_architectural_el1_syndrome_and_return_state() {
        let first_immediate = 0x1234u16;
        let second_immediate = 0xabcd_u16;
        let first_svc = 0xD400_0001 | (u32::from(first_immediate) << 5);
        let second_svc = 0xD400_0001 | (u32::from(second_immediate) << 5);
        let image = fixture(&[first_svc, second_svc]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        cpu.state.pstate = 0xA5A5_1357;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::SupervisorCall { immediate: first_immediate }
        );
        assert_eq!(cpu.state.elr_el1, loaded.entry_point + 4);
        assert_eq!(cpu.state.spsr_el1, 0xA5A5_1357);
        assert_eq!(cpu.state.esr_el1, 0x5600_1234);
        assert_eq!(cpu.state.pc, loaded.entry_point + 4);

        // A later SVC must replace all three saved registers, not expose stale
        // syndrome or return-state data from the previous host handoff.
        cpu.state.pstate = 0x5A5A_F00D;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::SupervisorCall { immediate: second_immediate }
        );
        assert_eq!(cpu.state.elr_el1, loaded.entry_point + 8);
        assert_eq!(cpu.state.spsr_el1, 0x5A5A_F00D);
        assert_eq!(cpu.state.esr_el1, 0x5600_abcd);
        assert_eq!(cpu.state.pc, loaded.entry_point + 8);

        // Exception registers are part of the cloneable/restorable guest context.
        let saved = cpu.state.clone();
        cpu.state = A64State::default();
        cpu.restore_state(saved.clone());
        assert_eq!(cpu.state, saved);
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

    #[test]
    fn executes_movn_movk_subs_and_conditional_negative_branch() {
        let image = fixture(&[
            0x9282_4680, // MOVN X0, #0x1234
            0xF2D5_79A0, // MOVK X0, #0xABCD, LSL #32
            0xF100_0401, // SUBS X1, X0, #1
            0x5400_0044, // B.MI +8
            0xD280_0022, // MOVZ X2, #1 (must be skipped)
            0xD280_0042, // MOVZ X2, #2
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[0], 0xffff_abcd_ffff_edcb);
        assert_eq!(cpu.state.x[1], 0xffff_abcd_ffff_edca);
        assert_eq!(cpu.state.x[2], 2);
        assert_ne!(cpu.state.pstate & (1 << 31), 0);
        assert_eq!(cpu.state.pc, 0x1001c);
    }

    #[test]
    fn executes_bl_and_ret_with_link_register_semantics() {
        let image = fixture(&[
            0xD280_0020, // MOVZ X0, #1
            0x9400_0003, // BL +12
            0xD280_0C62, // MOVZ X2, #99
            0xD400_0001, // SVC #0
            0xD280_0540, // callee: MOVZ X0, #42
            0xD65F_03C0, // RET X30
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[0], 42);
        assert_eq!(cpu.state.x[2], 99);
        assert_eq!(cpu.state.x[30], 0x10008);
        assert_eq!(cpu.state.pc, 0x10010);
    }

    #[test]
    fn executes_cbz_and_adr_adrp_address_generation() {
        let image = fixture(&[
            0xD280_0000, // MOVZ X0, #0
            0xB400_0040, // CBZ X0, +8
            0xD280_0021, // MOVZ X1, #1 (must be skipped)
            0xD280_0041, // MOVZ X1, #2
            0x1000_0042, // ADR X2, +8
            0xB000_0003, // ADRP X3, +0x1000
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[1], 2);
        assert_eq!(cpu.state.x[2], 0x10018);
        assert_eq!(cpu.state.x[3], 0x11000);
    }

    #[test]
    fn executes_logical_shifted_register_and_word_load_store() {
        let image = fixture(&[
            0xD286_0000, // MOVZ X0, #0x3000
            0x5282_4681, // MOVZ W1, #0x1234
            0xB900_0401, // STR W1, [X0, #4]
            0xB940_0402, // LDR W2, [X0, #4]
            0xD280_0243, // MOVZ X3, #0x12
            0xD280_1E04, // MOVZ X4, #0xF0
            0xAA04_1065, // ORR X5, X3, X4, LSL #4
            0xEA04_00A6, // ANDS X6, X5, X4
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(0x3000, 4096, Permissions::READ_WRITE, None).unwrap();

        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[2], 0x1234);
        assert_eq!(cpu.state.x[5], 0x0f12);
        assert_eq!(cpu.state.x[6], 0x10);
        let mut stored_word = [0u8; 4];
        memory.read(0x3004, &mut stored_word).unwrap();
        assert_eq!(u32::from_le_bytes(stored_word), 0x1234);
        assert_eq!(cpu.state.pstate & 0xf000_0000, 0);
    }

    #[test]
    fn logical_invert_is_applied_after_the_register_shift() {
        let image = fixture(&[
            0xD280_1FE1, // MOVZ X1, #0xFF
            0xD280_0022, // MOVZ X2, #1
            0x8A22_0423, // BIC X3, X1, X2, LSL #1
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[3], 0xfd);
    }

    #[test]
    fn executes_adds_shifted_register_and_sets_nzcv() {
        let image = fixture(&[
            0xD280_0201, // MOVZ X1, #0x10
            0xD280_0402, // MOVZ X2, #0x20
            0xAB02_0420, // ADDS X0, X1, X2, LSL #1
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;

        assert_eq!(cpu.run_slice(&mut memory, 8), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[0], 0x50);
        assert_eq!(cpu.state.pstate & 0xf000_0000, 0);
    }

    #[test]
    fn add_immediate_uses_sp_when_register_31_is_encoded() {
        let image = fixture(&[
            0x9100_43FF, // ADD SP, SP, #16
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, 0x20000);
        let mut memory = loaded.memory;

        assert_eq!(cpu.run_slice(&mut memory, 4), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.sp, 0x20010);
    }

    #[test]
    fn register_branch_rejects_misaligned_targets() {
        let image = fixture(&[
            0xD61F_0020, // BR X1
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[1] = 0x10002;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::MisalignedProgramCounter)
        );
        assert_eq!(cpu.state.pc, 0x10000);
    }

    fn encode_register_offset(size_log2: u32, opc: u32, rm: u32, option: u32, scaled: bool, rn: u32, rt: u32) -> u32 {
        (size_log2 << 30) | 0x3820_0800 | (opc << 22) | (rm << 16)
            | (option << 13) | (u32::from(scaled) << 12) | (rn << 5) | rt
    }

    #[test]
    fn executes_register_offset_load_store_with_extensions_and_scaling() {
        let image = fixture(&[
            0xD286_0000, // MOVZ X0, #0x3000
            0xD280_0061, // MOVZ X1, #3
            0xD282_4682, // MOVZ X2, #0x1234
            encode_register_offset(3, 0, 1, 3, true, 0, 2), // STR X2, [X0, X1, LSL #3]
            encode_register_offset(3, 1, 1, 3, true, 0, 3), // LDR X3, [X0, X1, LSL #3]
            0xD400_0001,
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(0x3000, 4096, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[3], 0x1234);
        assert_eq!(memory.read_u64(0x3018).unwrap(), 0x1234);
    }

    #[test]
    fn register_offset_sign_extends_word_index_and_rejects_reserved_option() {
        let image = fixture(&[
            0xD286_0000, // MOVZ X0, #0x3000
            0x5280_0021, // MOVZ W1, #1
            0xD282_4682, // MOVZ X2, #0x1234
            encode_register_offset(3, 0, 1, 6, false, 0, 2), // STR X2, [X0, W1, SXTW]
            encode_register_offset(3, 1, 1, 6, false, 0, 3), // LDR X3, [X0, W1, SXTW]
            0xD400_0001,
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        memory.map(0x3000, 4096, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(cpu.run_slice(&mut memory, 16), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[3], 0x1234);

        let invalid = fixture(&[
            encode_register_offset(3, 1, 1, 4, false, 0, 3),
        ]);
        let loaded = load_static_elf64_aarch64(&invalid, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.x[0] = 0x3000;
        cpu.state.x[1] = 8;
        memory.map(0x3000, 4096, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(encode_register_offset(3, 1, 1, 4, false, 0, 3)))
        );
    }

    #[test]
    fn executes_fcmp_and_fcmpe_nan_semantics_and_cumulative_ioc() {
        let image = fixture(&[
            0x1E22_2020, // FCMP S1, S2: qNaN unordered without IOC.
            0x1E22_2030, // FCMPE S1, S2: qNaN unordered and sets IOC.
            0x1E60_2078, // FCMPE D3, #0.0: qNaN unordered and sets IOC.
            0x1E22_2020, // FCMP S1, S2: sNaN sets IOC.
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(0x7FC0_1234u32)).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.v.write_raw(3, u128::from(0x7FF8_0000_0000_1234u64)).unwrap();
        cpu.state.pstate = 0x0123_4567;
        cpu.state.fpsr = 0x20;

        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x3123_4567); // Unordered NZCV=0011.
        assert_eq!(cpu.state.fpsr, 0x20); // Quiet FCMP does not signal qNaN.

        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x3123_4567);
        assert_eq!(cpu.state.fpsr, 0x21); // FCMPE signals any NaN.

        cpu.state.fpsr = 0x20; // Exercise the compare-with-zero FCMPE independently.
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x3123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);

        cpu.state.v.write_raw(1, u128::from(0x7F80_1234u32)).unwrap();
        cpu.state.fpsr = 0x20;
        assert_eq!(cpu.run_slice(&mut memory, 1), CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.pstate, 0x3123_4567);
        assert_eq!(cpu.state.fpsr, 0x21);
    }

    #[test]
    fn fcmpe_zero_decoder_requires_zero_rm_and_rejects_fp16() {
        let invalid_rm = fixture(&[0x1E61_2078]);
        let loaded = load_static_elf64_aarch64(&invalid_rm, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E61_2078))
        );

        let half_compare = fixture(&[0x1EE0_2038]);
        let loaded = load_static_elf64_aarch64(&half_compare, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1EE0_2038))
        );
    }

    #[test]
    fn fcmpe_rejects_nondefault_fpcr_without_mutating_cpu_state() {
        let image = fixture(&[0x1E22_2030]); // FCMPE S1, S2
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        let mut memory = loaded.memory;
        cpu.state.v.write_raw(1, u128::from(0x7FC0_1234u32)).unwrap();
        cpu.state.v.write_raw(2, u128::from(f32::to_bits(1.0))).unwrap();
        cpu.state.fpcr = 1 << 22;
        cpu.state.pstate = 0xA123_4567;
        cpu.state.fpsr = 0x20;

        assert_eq!(
            cpu.run_slice(&mut memory, 1),
            CpuExit::Fault(CpuFault::UnsupportedInstruction(0x1E22_2030))
        );
        assert_eq!(cpu.state.pc, loaded.entry_point);
        assert_eq!(cpu.state.pstate, 0xA123_4567);
        assert_eq!(cpu.state.fpsr, 0x20);
    }

    #[test]
    fn executes_madd_msub_and_mul_aliases_for_w_and_x_registers() {
        let image = fixture(&[
            0x9B02_0C20, // MADD X0, X1, X2, X3
            0x9B02_8C24, // MSUB X4, X1, X2, X3
            0x1B02_0C25, // MADD W5, W1, W2, W3
            0x9B02_7C26, // MUL X6, X1, X2 (MADD with XZR)
            0xD400_0001, // SVC #0
        ]);
        let loaded = load_static_elf64_aarch64(&image, 4 * 1024 * 1024).unwrap();
        let mut memory = loaded.memory;
        let mut cpu = A64Cpu::new(loaded.entry_point, loaded.stack_pointer);
        cpu.state.pstate = 0xA000_0000;
        cpu.state.x[1] = 3;
        cpu.state.x[2] = 7;
        cpu.state.x[3] = 5;
        assert_eq!(cpu.run_slice(&mut memory, 5), CpuExit::SupervisorCall { immediate: 0 });
        assert_eq!(cpu.state.x[0], 26);
        assert_eq!(cpu.state.x[4], u64::MAX - 15);
        assert_eq!(cpu.state.x[5], 26);
        assert_eq!(cpu.state.x[6], 21);
        assert_eq!(cpu.state.pstate & 0xF000_0000, 0xA000_0000);
    }


}
