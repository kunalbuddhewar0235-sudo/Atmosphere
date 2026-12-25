//! Extended pure-Rust AArch64 (ARMv8-A A64) instruction decoders/executors.
//!
//! Covers high-frequency integer, bitfield, division/high-multiply, extended
//! arithmetic, conditional compare, barrier/cache/counter, signed load,
//! SIMD/FP load/store (`B`/`H`/`S`/`D`/`Q`), `LDNP`/`STNP`, and full
//! acquire/release + exclusive (`B`/`H`/`W`/`X`/`P`) encodings required by
//! real `crt0`, `newlib`, `libc++`, and `libnx` binaries.
//!
//! Encodings follow the public ARMv8-A Architecture Reference Manual (no
//! C++/Dynarmic dependency; pure Rust for Nothing Phone 3a / A059).

use std::sync::OnceLock;
use std::time::Instant;

use crate::a64_cpu::{condition_passed, sign_extend, width_mask, A64Cpu, CpuFault};
use crate::guest_memory::GuestMemory;

/// Tegra X1 / Nintendo Switch architectural timer frequency (19.2 MHz).
pub const SWITCH_CNTFRQ_HZ: u64 = 19_200_000;
/// `CTR_EL0` reporting 64-byte I/D cache lines (IDC=0, DIC=0).
pub const DEFAULT_CTR_EL0: u64 = 0x8444_C004;
/// `DCZID_EL0` reporting `DC ZVA` enabled (`DZP=0`) with BS=4 (64 bytes).
pub const DEFAULT_DCZID_EL0: u64 = 0x4;

fn monotonic_ticks_19_2mhz() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let elapsed = START.get_or_init(Instant::now).elapsed();
    let nanos = elapsed.as_nanos();
    ((nanos.saturating_mul(SWITCH_CNTFRQ_HZ as u128)) / 1_000_000_000u128) as u64
}

fn ror_width(value: u64, amount: u32, width: u32) -> u64 {
    let shift = amount % width;
    let mask = if width == 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    let v = value & mask;
    if shift == 0 {
        v
    } else {
        ((v >> shift) | (v << (width - shift))) & mask
    }
}

/// ARMv8-A `DecodeBitMasks(immN, imms, immr, immediate)` returning `(wmask, tmask)`.
pub fn decode_bit_masks(
    imm_n: u32,
    imms: u32,
    immr: u32,
    immediate: bool,
    is_64: bool,
) -> Option<(u64, u64)> {
    if !is_64 && imm_n != 0 {
        return None;
    }
    let combined = ((imm_n & 1) << 6) | ((!imms) & 0x3F);
    let len = 31i32 - combined.leading_zeros() as i32;
    if len < 1 {
        return None;
    }
    let levels = (1u32 << len) - 1;
    let s = imms & levels;
    let r = immr & levels;
    if immediate && s == levels {
        return None;
    }
    let diff = s.wrapping_sub(r) & levels;
    let esize = 1u32 << len;
    let welem = if s + 1 == 64 {
        u64::MAX
    } else {
        (1u64 << (s + 1)) - 1
    };
    let telem = if diff + 1 == 64 {
        u64::MAX
    } else {
        (1u64 << (diff + 1)) - 1
    };
    let w_rot = ror_width(welem, r, esize);
    let mut wmask = 0u64;
    let mut tmask = 0u64;
    let mut off = 0u32;
    while off < 64 {
        wmask |= w_rot << off;
        tmask |= telem << off;
        off += esize;
    }
    let m = width_mask(is_64);
    Some((wmask & m, tmask & m))
}

fn extend_reg_val(value: u64, option: u32, shift: u32, is_64: bool) -> u64 {
    let extended = match option {
        0 => u64::from(value as u8),
        1 => u64::from(value as u16),
        2 => u64::from(value as u32),
        3 => value,
        4 => (value as u8 as i8 as i64) as u64,
        5 => (value as u16 as i16 as i64) as u64,
        6 => (value as u32 as i32 as i64) as u64,
        _ => value,
    };
    extended.wrapping_shl(shift) & width_mask(is_64)
}

fn add_signed_checked(base: u64, offset: i64) -> Result<u64, CpuFault> {
    if offset >= 0 {
        base.checked_add(offset as u64)
    } else {
        base.checked_sub(offset.unsigned_abs())
    }
    .ok_or(CpuFault::AddressOverflow)
}

fn simd_ls_byte_len(size_log2: u32, opc: u32) -> Option<usize> {
    // ARMv8-A SIMD/FP load/store encoding: opc[1] with size=0 means 128-bit Q.
    match (size_log2, (opc >> 1) & 1) {
        (0, 0) => Some(1),  // B
        (1, 0) => Some(2),  // H
        (2, 0) => Some(4),  // S
        (3, 0) => Some(8),  // D
        (0, 1) => Some(16), // Q
        _ => None,
    }
}

fn load_simd_bytes(
    cpu: &mut A64Cpu,
    memory: &GuestMemory,
    address: u64,
    byte_len: usize,
    vt: usize,
) -> Result<(), CpuFault> {
    let mut buf = [0u8; 16];
    memory
        .read(address, &mut buf[..byte_len])
        .map_err(CpuFault::Memory)?;
    cpu.state
        .v
        .write_raw(vt, u128::from_le_bytes(buf))
        .map_err(|_| CpuFault::AddressOverflow)
}

fn store_simd_bytes(
    cpu: &A64Cpu,
    memory: &mut GuestMemory,
    address: u64,
    byte_len: usize,
    vt: usize,
) -> Result<(), CpuFault> {
    let raw = cpu
        .state
        .v
        .read_raw(vt)
        .map_err(|_| CpuFault::AddressOverflow)?;
    let buf = raw.to_le_bytes();
    memory
        .write(address, &buf[..byte_len])
        .map_err(CpuFault::Memory)
}

/// Attempt to decode and execute an instruction in the Step 7a A64 extension
/// set. Returns `Ok(true)` if handled (advancing `pc` to `next_pc`), `Ok(false)`
/// if the encoding does not belong to this module (caller falls through to
/// `UnsupportedInstruction`), or `Err(fault)` on a real execution fault.
pub(crate) fn try_execute_ext(
    cpu: &mut A64Cpu,
    memory: &mut GuestMemory,
    instruction: u32,
    next_pc: u64,
) -> Result<bool, CpuFault> {
    // 1. Barriers (DSB/DMB/ISB), hints (YIELD/WFE/WFI/SEV/SEVL), DC ZVA, counters.
    if (instruction & 0xFFFF_F01F) == 0xD503_301F {
        let op2 = (instruction >> 5) & 7;
        if matches!(op2, 4 | 5 | 6) {
            cpu.state.pc = next_pc;
            return Ok(true);
        }
    }
    if matches!(
        instruction,
        0xD503_203F | 0xD503_205F | 0xD503_207F | 0xD503_209F | 0xD503_20BF
    ) {
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    // PRFM unsigned-immediate / literal prefetch hints are architectural no-ops.
    if (instruction & 0xFFC0_0000) == 0xF980_0000 || (instruction & 0xFF00_0000) == 0xD800_0000 {
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    match instruction & 0xFFFF_FFE0 {
        0xD50B_7420 => {
            // DC ZVA, Xt — zero 64-byte aligned cache line.
            let base = cpu.state.read_general(instruction & 0x1F, true, false) & !63u64;
            let zeros = [0u8; 64];
            memory.write(base, &zeros).map_err(CpuFault::Memory)?;
            cpu.state.pc = next_pc;
            return Ok(true);
        }
        0xD53B_0020 => {
            // MRS Xt, CTR_EL0
            cpu.state.write_x(instruction & 0x1F, DEFAULT_CTR_EL0, true);
            cpu.state.pc = next_pc;
            return Ok(true);
        }
        0xD53B_00E0 => {
            // MRS Xt, DCZID_EL0
            cpu.state.write_x(instruction & 0x1F, DEFAULT_DCZID_EL0, true);
            cpu.state.pc = next_pc;
            return Ok(true);
        }
        0xD53B_E000 => {
            // MRS Xt, CNTFRQ_EL0
            cpu.state.write_x(instruction & 0x1F, SWITCH_CNTFRQ_HZ, true);
            cpu.state.pc = next_pc;
            return Ok(true);
        }
        0xD53B_E040 => {
            // MRS Xt, CNTVCT_EL0
            cpu.state
                .write_x(instruction & 0x1F, monotonic_ticks_19_2mhz(), true);
            cpu.state.pc = next_pc;
            return Ok(true);
        }
        _ => {}
    }

    // 2. Logical (immediate): AND / ORR / EOR / ANDS.
    if (instruction & 0x1F80_0000) == 0x1200_0000 {
        let is_64 = (instruction >> 31) != 0;
        let opc = (instruction >> 29) & 3;
        let imm_n = (instruction >> 22) & 1;
        let immr = (instruction >> 16) & 0x3F;
        let imms = (instruction >> 10) & 0x3F;
        let rn = (instruction >> 5) & 0x1F;
        let rd = instruction & 0x1F;
        let Some((wmask, _)) = decode_bit_masks(imm_n, imms, immr, true, is_64) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        let src = cpu.state.read_general(rn, is_64, false);
        let res = match opc {
            0 | 3 => src & wmask,
            1 => src | wmask,
            _ => src ^ wmask,
        };
        if opc == 3 {
            cpu.state.set_nzcv(res, false, false, is_64);
        }
        cpu.state.write_general(rd, res, is_64, opc != 3);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 3. Bitfield: SBFM / BFM / UBFM.
    if (instruction & 0x1F80_0000) == 0x1300_0000 {
        let is_64 = (instruction >> 31) != 0;
        let opc = (instruction >> 29) & 3;
        let imm_n = (instruction >> 22) & 1;
        if opc == 3 || imm_n != u32::from(is_64) {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let immr = (instruction >> 16) & 0x3F;
        let imms = (instruction >> 10) & 0x3F;
        let rn = (instruction >> 5) & 0x1F;
        let rd = instruction & 0x1F;
        let Some((wmask, tmask)) = decode_bit_masks(imm_n, imms, immr, false, is_64) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        let width = if is_64 { 64 } else { 32 };
        let mask = width_mask(is_64);
        let src = cpu.state.read_general(rn, is_64, false);
        let dst = if opc == 1 {
            cpu.state.read_general(rd, is_64, false)
        } else {
            0
        };
        let bot = (dst & !wmask) | (ror_width(src, immr, width) & wmask);
        let top = if opc == 0 {
            if ((src >> imms) & 1) != 0 {
                mask
            } else {
                0
            }
        } else {
            dst
        };
        let result = ((top & !tmask) | (bot & tmask)) & mask;
        cpu.state.write_general(rd, result, is_64, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 4. Extract: EXTR (including ROR immediate alias).
    if (instruction & 0x1FA0_0000) == 0x1380_0000 {
        let is_64 = (instruction >> 31) != 0;
        let op21 = (instruction >> 29) & 3;
        let imm_n = (instruction >> 22) & 1;
        let o0 = (instruction >> 21) & 1;
        let imms = (instruction >> 10) & 0x3F;
        if op21 != 0 || o0 != 0 || imm_n != u32::from(is_64) || (!is_64 && imms >= 32) {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let rm = (instruction >> 16) & 0x1F;
        let rn = (instruction >> 5) & 0x1F;
        let rd = instruction & 0x1F;
        let width = if is_64 { 64u32 } else { 32u32 };
        let hi = u128::from(cpu.state.read_general(rn, is_64, false));
        let lo = u128::from(cpu.state.read_general(rm, is_64, false));
        let concat = (hi << width) | lo;
        let res = (concat >> imms) as u64 & width_mask(is_64);
        cpu.state.write_general(rd, res, is_64, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 5. ADD/SUB (extended register).
    if (instruction & 0x1FE0_0000) == 0x0B20_0000 {
        let is_64 = (instruction >> 31) != 0;
        let subtract = (instruction >> 30) & 1 != 0;
        let set_flags = (instruction >> 29) & 1 != 0;
        let shift = (instruction >> 10) & 7;
        if shift > 4 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let option = (instruction >> 13) & 7;
        let rm = (instruction >> 16) & 0x1F;
        let rn = (instruction >> 5) & 0x1F;
        let rd = instruction & 0x1F;
        let left = cpu.state.read_general(rn, is_64, true);
        let rm_val = cpu.state.read_general(rm, option == 3 || option == 7, false);
        let right = extend_reg_val(rm_val, option, shift, is_64);
        let res = cpu.state.arithmetic(left, right, is_64, subtract, set_flags);
        cpu.state.write_general(rd, res, is_64, !set_flags);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 6. ADC / ADCS / SBC / SBCS.
    if (instruction & 0x1FE0_FC00) == 0x1A00_0000 {
        let is_64 = (instruction >> 31) != 0;
        let subtract = (instruction >> 30) & 1 != 0;
        let set_flags = (instruction >> 29) & 1 != 0;
        let mask = width_mask(is_64);
        let sign_bit = if is_64 { 1u64 << 63 } else { 1u64 << 31 };
        let left = cpu.state.read_general((instruction >> 5) & 0x1F, is_64, false);
        let raw_right = cpu.state.read_general((instruction >> 16) & 0x1F, is_64, false);
        let right = if subtract { (!raw_right) & mask } else { raw_right };
        let c_in = u128::from((cpu.state.pstate >> 29) & 1);
        let wide = u128::from(left) + u128::from(right) + c_in;
        let res = (wide as u64) & mask;
        if set_flags {
            let carry = wide > u128::from(mask);
            let overflow = (!(left ^ right) & (left ^ res) & sign_bit) != 0;
            cpu.state.set_nzcv(res, carry, overflow, is_64);
        }
        cpu.state.write_general(instruction & 0x1F, res, is_64, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 7. CCMN / CCMP (register & immediate).
    if (instruction & 0x3FE0_0410) == 0x3A40_0000 {
        let is_64 = (instruction >> 31) != 0;
        let subtract = (instruction >> 30) & 1 != 0;
        let is_imm = (instruction >> 11) & 1 != 0;
        let cond = (instruction >> 12) & 0xF;
        let nzcv = instruction & 0xF;
        if condition_passed(cond, cpu.state.pstate) {
            let left = cpu.state.read_general((instruction >> 5) & 0x1F, is_64, false);
            let right = if is_imm {
                u64::from((instruction >> 16) & 0x1F)
            } else {
                cpu.state.read_general((instruction >> 16) & 0x1F, is_64, false)
            };
            let _ = cpu.state.arithmetic(left, right, is_64, subtract, true);
        } else {
            cpu.state.pstate = (cpu.state.pstate & 0x0FFF_FFFF) | (nzcv << 28);
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 8. Data-processing (2-source): UDIV / SDIV / LSLV / LSRV / ASRV / RORV.
    if (instruction & 0x7FE0_0000) == 0x1AC0_0000 {
        let is_64 = (instruction >> 31) != 0;
        let opc = (instruction >> 10) & 0x3F;
        let rn = (instruction >> 5) & 0x1F;
        let rm = (instruction >> 16) & 0x1F;
        let rd = instruction & 0x1F;
        let a = cpu.state.read_general(rn, is_64, false);
        let b = cpu.state.read_general(rm, is_64, false);
        let shift_mask = if is_64 { 63 } else { 31 };
        let res = match opc {
            2 => {
                if b == 0 {
                    0
                } else {
                    a / b
                }
            }
            3 => {
                if is_64 {
                    let sa = a as i64;
                    let sb = b as i64;
                    if sb == 0 {
                        0
                    } else {
                        sa.wrapping_div(sb) as u64
                    }
                } else {
                    let sa = a as u32 as i32;
                    let sb = b as u32 as i32;
                    if sb == 0 {
                        0
                    } else {
                        (sa.wrapping_div(sb) as u32) as u64
                    }
                }
            }
            8 => a.wrapping_shl((b as u32) & shift_mask) & width_mask(is_64),
            9 => a >> ((b as u32) & shift_mask),
            10 => {
                let sh = (b as u32) & shift_mask;
                if is_64 {
                    ((a as i64) >> sh) as u64
                } else {
                    (((a as u32 as i32) >> sh) as u32) as u64
                }
            }
            11 => {
                let sh = (b as u32) & shift_mask;
                if is_64 {
                    a.rotate_right(sh)
                } else {
                    u64::from((a as u32).rotate_right(sh))
                }
            }
            _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
        };
        cpu.state.write_general(rd, res, is_64, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 9. Data-processing (1-source): RBIT / REV16 / REV32 / REV / CLZ / CLS.
    if (instruction & 0x7FFF_0000) == 0x5AC0_0000 {
        let is_64 = (instruction >> 31) != 0;
        let opc = (instruction >> 10) & 0x3F;
        let src = cpu.state.read_general((instruction >> 5) & 0x1F, is_64, false);
        let rd = instruction & 0x1F;
        let res = match opc {
            0 => {
                if is_64 {
                    src.reverse_bits()
                } else {
                    u64::from((src as u32).reverse_bits())
                }
            }
            1 => {
                let mut b = src.to_le_bytes();
                for pair in b.chunks_exact_mut(2) {
                    pair.swap(0, 1);
                }
                u64::from_le_bytes(b) & width_mask(is_64)
            }
            2 => {
                if is_64 {
                    // REV32 on 64-bit
                    let lo = (src as u32).swap_bytes();
                    let hi = ((src >> 32) as u32).swap_bytes();
                    u64::from(lo) | (u64::from(hi) << 32)
                } else {
                    u64::from((src as u32).swap_bytes())
                }
            }
            3 if is_64 => src.swap_bytes(),
            4 => {
                if is_64 {
                    u64::from(src.leading_zeros())
                } else {
                    u64::from((src as u32).leading_zeros())
                }
            }
            5 => {
                if is_64 {
                    let s = src as i64;
                    let norm = if s < 0 { !src } else { src };
                    u64::from(norm.leading_zeros().saturating_sub(1))
                } else {
                    let v = src as u32;
                    let s = v as i32;
                    let norm = if s < 0 { !v } else { v };
                    u64::from(norm.leading_zeros().saturating_sub(1))
                }
            }
            _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
        };
        cpu.state.write_general(rd, res, is_64, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 10. 64-bit multiply long & multiply high (SMADDL/SMSUBL/UMADDL/UMSUBL/SMULH/UMULH).
    if (instruction & 0xFFE0_0000) == 0x9B20_0000
        || (instruction & 0xFFE0_0000) == 0x9BA0_0000
    {
        let unsigned = (instruction & 0x0080_0000) != 0;
        let sub = (instruction & 0x0000_8000) != 0;
        let ra = cpu.state.read_general((instruction >> 10) & 0x1F, true, false);
        let rn = cpu.state.read_general((instruction >> 5) & 0x1F, false, false);
        let rm = cpu.state.read_general((instruction >> 16) & 0x1F, false, false);
        let prod = if unsigned {
            rn.wrapping_mul(rm)
        } else {
            ((rn as u32 as i32 as i64).wrapping_mul(rm as u32 as i32 as i64)) as u64
        };
        let res = if sub {
            ra.wrapping_sub(prod)
        } else {
            ra.wrapping_add(prod)
        };
        cpu.state.write_general(instruction & 0x1F, res, true, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0xFFE0_FC00) == 0x9B40_7C00 {
        let a = cpu.state.read_general((instruction >> 5) & 0x1F, true, false) as i64 as i128;
        let b = cpu.state.read_general((instruction >> 16) & 0x1F, true, false) as i64 as i128;
        let hi = (a.wrapping_mul(b) >> 64) as u64;
        cpu.state.write_general(instruction & 0x1F, hi, true, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0xFFE0_FC00) == 0x9BC0_7C00 {
        let a = u128::from(cpu.state.read_general((instruction >> 5) & 0x1F, true, false));
        let b = u128::from(cpu.state.read_general((instruction >> 16) & 0x1F, true, false));
        let hi = (a.wrapping_mul(b) >> 64) as u64;
        cpu.state.write_general(instruction & 0x1F, hi, true, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 11. Unsigned-immediate signed integer loads (LDRSB/LDRSH/LDRSW, opc=2/3, V=0).
    if (instruction & 0x3F00_0000) == 0x3900_0000 {
        let opc = (instruction >> 22) & 3;
        if opc >= 2 {
            let size_log2 = (instruction >> 30) & 3;
            let size = 1usize << size_log2;
            if (opc == 2 && size == 8) || (opc == 3 && size >= 4) {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let base = cpu.state.read_general((instruction >> 5) & 0x1F, true, true);
            let off = u64::from((instruction >> 10) & 0xFFF) * (size as u64);
            let addr = base.checked_add(off).ok_or(CpuFault::AddressOverflow)?;
            let mut bytes = [0u8; 8];
            memory
                .read(addr, &mut bytes[..size])
                .map_err(CpuFault::Memory)?;
            let val = sign_extend(u64::from_le_bytes(bytes), (size * 8) as u32) as u64;
            cpu.state
                .write_general(instruction & 0x1F, val, opc == 2, false);
            cpu.state.pc = next_pc;
            return Ok(true);
        }
    }

    // 12. Integer LDNP / STNP (non-temporal pair, mode=0).
    if (instruction & 0x3F80_0000) == 0x2800_0000 {
        let opc = (instruction >> 30) & 3;
        if opc == 3 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let is_load = (instruction & (1 << 22)) != 0;
        if opc == 1 && !is_load {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let size = if opc == 2 { 8usize } else { 4usize };
        let offset = sign_extend(u64::from((instruction >> 15) & 0x7F), 7)
            .checked_mul(size as i64)
            .ok_or(CpuFault::AddressOverflow)?;
        let base = cpu.state.read_general((instruction >> 5) & 0x1F, true, true);
        let addr = add_signed_checked(base, offset)?;
        let rt1 = instruction & 0x1F;
        let rt2 = (instruction >> 10) & 0x1F;
        let total = size * 2;
        if is_load {
            let mut buf = [0u8; 16];
            memory
                .read(addr, &mut buf[..total])
                .map_err(CpuFault::Memory)?;
            let mut b1 = [0u8; 8];
            let mut b2 = [0u8; 8];
            b1[..size].copy_from_slice(&buf[..size]);
            b2[..size].copy_from_slice(&buf[size..total]);
            let mut v1 = u64::from_le_bytes(b1);
            let mut v2 = u64::from_le_bytes(b2);
            if opc == 1 {
                v1 = (v1 as u32 as i32 as i64) as u64;
                v2 = (v2 as u32 as i32 as i64) as u64;
            }
            cpu.state.write_general(rt1, v1, opc != 0, false);
            cpu.state.write_general(rt2, v2, opc != 0, false);
        } else {
            let v1 = cpu.state.read_general(rt1, opc == 2, false);
            let v2 = cpu.state.read_general(rt2, opc == 2, false);
            let mut buf = [0u8; 16];
            buf[..size].copy_from_slice(&v1.to_le_bytes()[..size]);
            buf[size..total].copy_from_slice(&v2.to_le_bytes()[..size]);
            memory
                .write(addr, &buf[..total])
                .map_err(CpuFault::Memory)?;
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 13. SIMD/FP loads & stores (B/H/S/D/Q): unsigned-imm, LDUR/STUR/pre/post,
    // register-offset, literal, and LDP/STP/LDNP/STNP.
    if (instruction & 0x3F00_0000) == 0x3D00_0000 {
        let size_log2 = (instruction >> 30) & 3;
        let opc = (instruction >> 22) & 3;
        let Some(byte_len) = simd_ls_byte_len(size_log2, opc) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        let is_load = (opc & 1) != 0;
        let base = cpu.state.read_general((instruction >> 5) & 0x1F, true, true);
        let off = u64::from((instruction >> 10) & 0xFFF) * (byte_len as u64);
        let addr = base.checked_add(off).ok_or(CpuFault::AddressOverflow)?;
        let vt = (instruction & 0x1F) as usize;
        if is_load {
            load_simd_bytes(cpu, memory, addr, byte_len, vt)?;
        } else {
            store_simd_bytes(cpu, memory, addr, byte_len, vt)?;
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0x3F20_0C00) == 0x3C20_0800 {
        let size_log2 = (instruction >> 30) & 3;
        let opc = (instruction >> 22) & 3;
        let Some(byte_len) = simd_ls_byte_len(size_log2, opc) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        let option = (instruction >> 13) & 7;
        let idx_val = cpu
            .state
            .read_general((instruction >> 16) & 0x1F, true, false);
        let extended = match option {
            2 => u64::from(idx_val as u32),
            3 => idx_val,
            6 => (idx_val as u32 as i32 as i64) as u64,
            7 => idx_val,
            _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
        };
        let scale_shift = if byte_len == 16 { 4 } else { size_log2 };
        let scaled = if (instruction & (1 << 12)) != 0 {
            extended.wrapping_shl(scale_shift)
        } else {
            extended
        };
        let offset = if option == 6 || option == 7 {
            scaled as i64
        } else {
            i64::try_from(scaled).map_err(|_| CpuFault::AddressOverflow)?
        };
        let base = cpu.state.read_general((instruction >> 5) & 0x1F, true, true);
        let addr = add_signed_checked(base, offset)?;
        let vt = (instruction & 0x1F) as usize;
        if (opc & 1) != 0 {
            load_simd_bytes(cpu, memory, addr, byte_len, vt)?;
        } else {
            store_simd_bytes(cpu, memory, addr, byte_len, vt)?;
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0x3F20_0000) == 0x3C00_0000 {
        let size_log2 = (instruction >> 30) & 3;
        let opc = (instruction >> 22) & 3;
        let mode = (instruction >> 10) & 3;
        if mode == 2 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let Some(byte_len) = simd_ls_byte_len(size_log2, opc) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        let base_reg = (instruction >> 5) & 0x1F;
        let base = cpu.state.read_general(base_reg, true, true);
        let offset = sign_extend(u64::from((instruction >> 12) & 0x1FF), 9);
        let updated = add_signed_checked(base, offset)?;
        let addr = if mode == 1 { base } else { updated };
        let vt = (instruction & 0x1F) as usize;
        if (opc & 1) != 0 {
            load_simd_bytes(cpu, memory, addr, byte_len, vt)?;
        } else {
            store_simd_bytes(cpu, memory, addr, byte_len, vt)?;
        }
        if mode == 1 || mode == 3 {
            cpu.state.write_general(base_reg, updated, true, true);
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0x3F00_0000) == 0x1C00_0000 {
        let opc = (instruction >> 30) & 3;
        let byte_len = match opc {
            0 => 4,
            1 => 8,
            2 => 16,
            _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
        };
        let imm = sign_extend(u64::from((instruction >> 5) & 0x7FFFF), 19) * 4;
        let addr = add_signed_checked(cpu.state.pc, imm)?;
        load_simd_bytes(cpu, memory, addr, byte_len, (instruction & 0x1F) as usize)?;
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0x3E00_0000) == 0x2C00_0000 {
        let opc = (instruction >> 30) & 3;
        let byte_len = match opc {
            0 => 4usize,
            1 => 8usize,
            2 => 16usize,
            _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
        };
        let mode = (instruction >> 23) & 3;
        let is_load = (instruction & (1 << 22)) != 0;
        let base_reg = (instruction >> 5) & 0x1F;
        let rt1 = (instruction & 0x1F) as usize;
        let rt2 = ((instruction >> 10) & 0x1F) as usize;
        let offset = sign_extend(u64::from((instruction >> 15) & 0x7F), 7)
            .checked_mul(byte_len as i64)
            .ok_or(CpuFault::AddressOverflow)?;
        let base = cpu.state.read_general(base_reg, true, true);
        let updated = add_signed_checked(base, offset)?;
        let addr = if mode == 1 { base } else { updated };
        let addr2 = addr
            .checked_add(byte_len as u64)
            .ok_or(CpuFault::AddressOverflow)?;
        if is_load {
            load_simd_bytes(cpu, memory, addr, byte_len, rt1)?;
            load_simd_bytes(cpu, memory, addr2, byte_len, rt2)?;
        } else {
            store_simd_bytes(cpu, memory, addr, byte_len, rt1)?;
            store_simd_bytes(cpu, memory, addr2, byte_len, rt2)?;
        }
        if mode == 1 || mode == 3 {
            cpu.state.write_general(base_reg, updated, true, true);
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 14. Full Load/Store Acquire/Release & Exclusive (B/H/W/X and LDXP/STXP).
    if (instruction & 0x3F00_0000) == 0x0800_0000 {
        let size_log2 = (instruction >> 30) & 3;
        let elem_size = 1usize << size_log2;
        let o2 = (instruction >> 23) & 1;
        let is_load = (instruction >> 22) & 1 != 0;
        let o1 = (instruction >> 21) & 1;
        let o0 = (instruction >> 15) & 1;
        let rs = (instruction >> 16) & 0x1F;
        let rt2 = (instruction >> 10) & 0x1F;
        let rn = (instruction >> 5) & 0x1F;
        let rt = instruction & 0x1F;
        let addr = cpu.state.read_general(rn, true, true);

        if o2 == 1 && o1 == 0 && o0 == 1 {
            // LDAR/LDARB/LDARH / STLR/STLRB/STLRH.
            if is_load {
                let mut buf = [0u8; 8];
                memory
                    .read(addr, &mut buf[..elem_size])
                    .map_err(CpuFault::Memory)?;
                cpu.state
                    .write_general(rt, u64::from_le_bytes(buf), elem_size == 8, false);
            } else {
                let val = cpu.state.read_general(rt, elem_size == 8, false);
                memory
                    .write(addr, &val.to_le_bytes()[..elem_size])
                    .map_err(CpuFault::Memory)?;
            }
            cpu.state.pc = next_pc;
            return Ok(true);
        }
        if o2 == 0 && o1 == 0 {
            // LDXR*/LDAXR* and STXR*/STLXR* (1/2/4/8 bytes).
            if is_load {
                let mut buf = [0u8; 8];
                let version = memory
                    .load_exclusive_bytes(addr, &mut buf[..elem_size])
                    .map_err(CpuFault::Memory)?;
                cpu.state
                    .write_general(rt, u64::from_le_bytes(buf), elem_size == 8, false);
                cpu.set_exclusive_reservation(addr, version);
            } else {
                let val = cpu.state.read_general(rt, elem_size == 8, false);
                let ok = match cpu.take_exclusive_reservation() {
                    Some((res_addr, res_ver)) if res_addr == addr => memory
                        .store_exclusive_bytes(addr, res_ver, &val.to_le_bytes()[..elem_size])
                        .map_err(CpuFault::Memory)?,
                    _ => false,
                };
                cpu.state.write_general(rs, if ok { 0 } else { 1 }, false, false);
            }
            cpu.state.pc = next_pc;
            return Ok(true);
        }
        if o2 == 0 && o1 == 1 && (size_log2 == 2 || size_log2 == 3) {
            // LDXP/LDAXP and STXP/STLXP (pair of 32-bit or 64-bit registers).
            let pair_size = elem_size * 2;
            if is_load {
                let mut buf = [0u8; 16];
                let version = memory
                    .load_exclusive_bytes(addr, &mut buf[..pair_size])
                    .map_err(CpuFault::Memory)?;
                let mut b1 = [0u8; 8];
                let mut b2 = [0u8; 8];
                b1[..elem_size].copy_from_slice(&buf[..elem_size]);
                b2[..elem_size].copy_from_slice(&buf[elem_size..pair_size]);
                cpu.state
                    .write_general(rt, u64::from_le_bytes(b1), elem_size == 8, false);
                cpu.state
                    .write_general(rt2, u64::from_le_bytes(b2), elem_size == 8, false);
                cpu.set_exclusive_reservation(addr, version);
            } else {
                let v1 = cpu.state.read_general(rt, elem_size == 8, false);
                let v2 = cpu.state.read_general(rt2, elem_size == 8, false);
                let mut buf = [0u8; 16];
                buf[..elem_size].copy_from_slice(&v1.to_le_bytes()[..elem_size]);
                buf[elem_size..pair_size].copy_from_slice(&v2.to_le_bytes()[..elem_size]);
                let ok = match cpu.take_exclusive_reservation() {
                    Some((res_addr, res_ver)) if res_addr == addr => memory
                        .store_exclusive_bytes(addr, res_ver, &buf[..pair_size])
                        .map_err(CpuFault::Memory)?,
                    _ => false,
                };
                cpu.state.write_general(rs, if ok { 0 } else { 1 }, false, false);
            }
            cpu.state.pc = next_pc;
            return Ok(true);
        }
    }

    Ok(false)
}

pub const fn abi_self_check() -> bool {
    SWITCH_CNTFRQ_HZ == 19_200_000 && DEFAULT_DCZID_EL0 == 0x4
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{Permissions, PAGE_SIZE};

    #[test]
    fn executes_bitmask_bitfield_extr_div_mulh_and_1src() {
        assert_eq!(decode_bit_masks(1, 7, 0, true, true), Some((0xFF, 0xFF)));
        assert_eq!(decode_bit_masks(0, 0, 0, true, false), Some((1, 1)));
        assert_eq!(
            decode_bit_masks(0, 0x3C, 0, true, false),
            Some((0x5555_5555, 0x5555_5555))
        );
        let mut mem = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let words: [u32; 9] = [
            0x9240_1C22, // AND X2, X1, #0xFF (0x1234 & 0xFF = 0x34)
            0xD37C_EC43, // UBFM X3, X2, #60, #59 (0x34 << 4 = 0x340)
            0x9340_7CA4, // SBFM X4, X5, #0, #31 (SXTW X4, W5)
            0x9AC7_0866, // UDIV X6, X3, X7 (0x340 / 0x10 = 0x34)
            0x5AC0_0048, // RBIT W8, W2
            0xDAC0_0C49, // REV X9, X2
            0x9BC1_7C2A, // UMULH X10, X1, X1 (hi64)
            0x93C2_044B, // EXTR X11, X2, X2, #1 (ROR X11, X2, #1)
            0xD503_3BBF, // DMB ISH
        ];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        mem.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code))
            .unwrap();
        let mut cpu = A64Cpu::new(0x10_000, 0x20_000);
        cpu.state.x[1] = 0x0001_0000_0000_1234;
        cpu.state.x[5] = 0x0000_0000_FFFF_FFFE; // -2 in W5
        cpu.state.x[7] = 0x10;
        let exit = cpu.run_slice(&mut mem, words.len() as u64);
        assert_eq!(exit, crate::a64_cpu::CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.x[2], 0x34);
        assert_eq!(cpu.state.x[3], 0x340);
        assert_eq!(cpu.state.x[4], (-2i64) as u64);
        assert_eq!(cpu.state.x[6], 0x34);
        assert_eq!(cpu.state.x[8], u64::from(0x34u32.reverse_bits()));
        assert_eq!(cpu.state.x[9], 0x34u64.swap_bytes());
        assert_eq!(
            cpu.state.x[10],
            ((u128::from(cpu.state.x[1]) * u128::from(cpu.state.x[1])) >> 64) as u64
        );
        assert_eq!(cpu.state.x[11], 0x34u64.rotate_right(1));
    }

    #[test]
    fn executes_atomics_signed_loads_dczva_counters_and_simd_q_pairs() {
        let mut mem = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let words: [u32; 10] = [
            0xD50B_7420, // DC ZVA, X0 (zeros 64 bytes at 0x20_000)
            0xD53B_E001, // MRS X1, CNTFRQ_EL0
            0xD53B_E042, // MRS X2, CNTVCT_EL0
            0xAD00_0400, // STP Q0, Q1, [X0]
            0xAD40_0C02, // LDP Q2, Q3, [X0]
            0x885F_FC03, // LDAXR W3, [X0]
            0x8804_FC05, // STLXR W4, W5, [X0]
            0x88DF_FC06, // LDAR W6, [X0]
            0x3980_0007, // LDRSB X7, [X0, #0]
            0xD503_3F9F, // DSB SY
        ];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let initial = [0xFFu8; 64];
        mem.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code))
            .unwrap();
        mem.map(0x20_000, PAGE_SIZE, Permissions::READ_WRITE, Some(&initial))
            .unwrap();
        let mut cpu = A64Cpu::new(0x10_000, 0x20_800);
        cpu.state.x[0] = 0x20_000;
        cpu.state.x[5] = 0x0000_00FE; // low byte = -2 signed
        cpu.state
            .v
            .write_raw(0, 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00)
            .unwrap();
        cpu.state
            .v
            .write_raw(1, 0x0102_0304_0506_0708_090A_0B0C_0D0E_0F10)
            .unwrap();
        let exit = cpu.run_slice(&mut mem, words.len() as u64);
        assert_eq!(exit, crate::a64_cpu::CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.x[1], SWITCH_CNTFRQ_HZ);
        assert_eq!(cpu.state.v.read_raw(2).unwrap(), cpu.state.v.read_raw(0).unwrap());
        assert_eq!(cpu.state.v.read_raw(3).unwrap(), cpu.state.v.read_raw(1).unwrap());
        assert_eq!(cpu.state.x[4], 0); // STLXR succeeded
        assert_eq!(cpu.state.x[6], 0xFE);
        assert_eq!(cpu.state.x[7], (-2i64) as u64);
    }
}
