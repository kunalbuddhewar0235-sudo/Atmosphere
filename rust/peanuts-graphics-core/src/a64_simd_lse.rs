//! Pure-Rust AArch64 AdvSIMD vector/FP extensions and ARMv8.1 LSE atomics.
//!
//! Covers high-frequency ARMv8-A / ARMv8.1-A encodings used by compiled Switch
//! `newlib`, `libc++`, `libnx`, audio, physics, and graphics routines:
//! - AdvSIMD copy (`DUP` GPR/elem, `INS` GPR/elem, `UMOV`, `SMOV`)
//! - AdvSIMD modified immediate (`MOVI`, `MVNI`, `ORR`/`BIC` imm, `FMOV` vec/scalar imm)
//! - AdvSIMD permute/extract (`EXT`, `ZIP1`/`ZIP2`, `UZP1`/`UZP2`, `TRN1`/`TRN2`)
//! - AdvSIMD integer 3-same (`MUL`, `MLA`, `MLS`, `CMEQ`, `CMGT`, `CMGE`, `CMHI`,
//!   `CMHS`, `CMTST`, `SMAX`, `SMIN`, `UMAX`, `UMIN`, `SSHL`, `USHL`)
//! - AdvSIMD immediate shifts (`SHL`, `SSHR`, `USHR`)
//! - AdvSIMD compare-zero (`CMEQ`, `CMGT`, `CMGE`, `CMLT`, `CMLE` `#0`)
//! - AdvSIMD across-lanes (`ADDV`, `SMAXV`, `SMINV`, `UMAXV`, `UMINV`)
//! - AdvSIMD vector FP (`FADD`, `FSUB`, `FMUL`, `FDIV`, `FMAX`, `FMIN`, `FMAXNM`,
//!   `FMINNM`, `FMLA`, `FMLS`, `FABS`, `FNEG`) reusing `a64_fp` integer-exact helpers
//! - AdvSIMD `LD1`/`ST1` multi-structure (1–4 regs, unindexed & post-index)
//! - ARMv8.1 LSE atomics (`CAS`, `SWP`, `LDADD`, `LDCLR`, `LDEOR`, `LDSET`,
//!   `LDSMAX`, `LDSMIN`, `LDUMAX`, `LDUMIN` for B/H/W/X)
//!
//! Encodings follow the public ARMv8-A Architecture Reference Manual (no
//! C++/Dynarmic dependency; pure Rust for Nothing Phone 3a / A059).

use crate::a64_cpu::{sign_extend, A64Cpu, CpuFault};
use crate::a64_fp;
use crate::guest_memory::GuestMemory;

fn decode_imm5_elem(imm5: u32) -> Option<(u32, usize)> {
    if imm5 == 0 {
        return None;
    }
    let tz = imm5.trailing_zeros();
    if tz > 3 {
        return None;
    }
    let element_bits = 8u32 << tz;
    let index = (imm5 >> (tz + 1)) as usize;
    Some((element_bits, index))
}

fn lane_mask_u128(element_bits: u32) -> u128 {
    match element_bits {
        8 => 0xFF,
        16 => 0xFFFF,
        32 => 0xFFFF_FFFF,
        64 => u64::MAX as u128,
        _ => 0,
    }
}

fn lane_signed(val: u128, element_bits: u32) -> i64 {
    match element_bits {
        8 => val as u8 as i8 as i64,
        16 => val as u16 as i16 as i64,
        32 => val as u32 as i32 as i64,
        _ => val as u64 as i64,
    }
}

/// ARMv8-A `AdvSIMDExpandImm(op, cmode, imm8)` returning the replicated 64-bit value.
fn expand_advsimd_imm(op: u32, cmode: u32, imm8: u64) -> Option<u64> {
    let val = match cmode >> 1 {
        0 => imm8 | (imm8 << 32),                   // 32-bit LSL #0
        1 => (imm8 << 8) | (imm8 << 40),            // 32-bit LSL #8
        2 => (imm8 << 16) | (imm8 << 48),           // 32-bit LSL #16
        3 => (imm8 << 24) | (imm8 << 56),           // 32-bit LSL #24
        4 => imm8 * 0x0001_0001_0001_0001,          // 16-bit LSL #0
        5 => (imm8 << 8) * 0x0001_0001_0001_0001,   // 16-bit LSL #8
        6 => {
            // 32-bit MSL #8 / #16
            let w = if (cmode & 1) == 0 {
                (imm8 << 8) | 0xFF
            } else {
                (imm8 << 16) | 0xFFFF
            };
            w | (w << 32)
        }
        7 => match (cmode & 1, op) {
            (0, 0) => imm8 * 0x0101_0101_0101_0101, // MOVI 8-bit replicated
            (0, 1) => {
                // MOVI 64-bit scalar (each bit expanded to a byte)
                let mut r = 0u64;
                for b in 0..8u64 {
                    if (imm8 & (1 << b)) != 0 {
                        r |= 0xFFu64 << (b * 8);
                    }
                }
                r
            }
            (1, 0) => {
                // FMOV vector single-precision
                let f = a64_fp::scalar_fmov_immediate(imm8 as u8, 32)? & 0xFFFF_FFFF;
                f | (f << 32)
            }
            _ => return None,
        },
        _ => return None,
    };
    Some(val)
}

/// Attempt to decode and execute a Step 7b AdvSIMD or ARMv8.1 LSE atomic
/// instruction. Returns `Ok(true)` if handled, `Ok(false)` otherwise.
pub(crate) fn try_execute_simd_lse(
    cpu: &mut A64Cpu,
    memory: &mut GuestMemory,
    instruction: u32,
    next_pc: u64,
) -> Result<bool, CpuFault> {
    // Note: Scalar FMOV Sd/Dd, #imm8 is already handled by `a64_cpu.rs`.

    // 1. AdvSIMD Copy: DUP (general/elem), INS (general/elem), UMOV, SMOV.
    if (instruction & 0xBFE0_FC00) == 0x0E00_0C00 {
        // DUP Vd.T, Rn
        let q = (instruction >> 30) & 1;
        let imm5 = (instruction >> 16) & 0x1F;
        let Some((elem_bits, _)) = decode_imm5_elem(imm5) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        if q == 0 && elem_bits == 64 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let val = cpu
            .state
            .read_general((instruction >> 5) & 0x1F, elem_bits == 64, false);
        let mask = lane_mask_u128(elem_bits);
        let elem = u128::from(val) & mask;
        let data_bits = if q == 0 { 64 } else { 128 };
        let mut out = 0u128;
        let mut off = 0u32;
        while off < data_bits {
            out |= elem << off;
            off += elem_bits;
        }
        cpu.state
            .v
            .write_raw((instruction & 0x1F) as usize, out)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0xBFE0_FC00) == 0x0E00_0400 {
        // DUP Vd.T, Vn.Ts[idx]
        let q = (instruction >> 30) & 1;
        let imm5 = (instruction >> 16) & 0x1F;
        let Some((elem_bits, idx)) = decode_imm5_elem(imm5) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        if q == 0 && elem_bits == 64 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let elem = cpu
            .state
            .v
            .read_lane(((instruction >> 5) & 0x1F) as usize, elem_bits, idx)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        let data_bits = if q == 0 { 64 } else { 128 };
        let mut out = 0u128;
        let mut off = 0u32;
        while off < data_bits {
            out |= elem << off;
            off += elem_bits;
        }
        cpu.state
            .v
            .write_raw((instruction & 0x1F) as usize, out)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0xFFE0_FC00) == 0x4E00_1C00 {
        // INS Vd.Ts[dst_idx], Rn
        let imm5 = (instruction >> 16) & 0x1F;
        let Some((elem_bits, idx)) = decode_imm5_elem(imm5) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        let val = cpu
            .state
            .read_general((instruction >> 5) & 0x1F, elem_bits == 64, false);
        cpu.state
            .v
            .write_lane((instruction & 0x1F) as usize, elem_bits, idx, u128::from(val))
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0xFFE0_8400) == 0x6E00_0400 {
        // INS Vd.Ts[dst_idx], Vn.Ts[src_idx]
        let imm5 = (instruction >> 16) & 0x1F;
        let Some((elem_bits, dst_idx)) = decode_imm5_elem(imm5) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        let tz = imm5.trailing_zeros();
        let src_idx = (((instruction >> 11) & 0xF) >> tz) as usize;
        let elem = cpu
            .state
            .v
            .read_lane(((instruction >> 5) & 0x1F) as usize, elem_bits, src_idx)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        cpu.state
            .v
            .write_lane((instruction & 0x1F) as usize, elem_bits, dst_idx, elem)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        cpu.state.pc = next_pc;
        return Ok(true);
    }
    if (instruction & 0xBFE0_FC00) == 0x0E00_3C00
        || (instruction & 0xBFE0_FC00) == 0x0E00_2C00
    {
        // UMOV / SMOV
        let q = (instruction >> 30) & 1;
        let signed = (instruction & 0x0000_1000) == 0;
        let imm5 = (instruction >> 16) & 0x1F;
        let Some((elem_bits, idx)) = decode_imm5_elem(imm5) else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        let elem = cpu
            .state
            .v
            .read_lane(((instruction >> 5) & 0x1F) as usize, elem_bits, idx)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        let val = if signed {
            sign_extend(elem as u64, elem_bits) as u64
        } else {
            elem as u64
        };
        cpu.state
            .write_general(instruction & 0x1F, val, q == 1, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 2. AdvSIMD Modified Immediate: MOVI / MVNI / ORR imm / BIC imm / FMOV vec.
    // ARMv8-A: 0 Q op 0111100000 a b c cmode 0 1 d e f g h Rd (o2=bit 11=0, bit 10=1).
    if (instruction & 0x9FF8_0C00) == 0x0F00_0400 {
        let q = (instruction >> 30) & 1;
        let op = (instruction >> 29) & 1;
        let abc = ((instruction >> 16) & 7) as u64;
        let defgh = ((instruction >> 5) & 0x1F) as u64;
        let imm8 = (abc << 5) | defgh;
        let cmode = (instruction >> 12) & 0xF;
        let rd = (instruction & 0x1F) as usize;
        // FMOV Vd.2D, #imm8 uses op=1, cmode=0xF, Q=1.
        let half = if op == 1 && cmode == 0xF {
            if q == 0 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            a64_fp::scalar_fmov_immediate(imm8 as u8, 64)
                .ok_or(CpuFault::UnsupportedInstruction(instruction))?
        } else {
            // For cmode < 0xC: even cmode is MOVI/MVNI, odd cmode is ORR (op=0) / BIC (op=1).
            let is_orr = cmode < 0xC && (cmode & 1) == 1;
            let base_imm = expand_advsimd_imm(op, cmode, imm8)
                .ok_or(CpuFault::UnsupportedInstruction(instruction))?;
            let old = cpu
                .state
                .v
                .read_raw(rd)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            let mut out = if q == 0 {
                u128::from(base_imm)
            } else {
                u128::from(base_imm) | (u128::from(base_imm) << 64)
            };
            // MVNI covers cmode 0x0..=0xB (even) and MSL 0xC/0xD; BIC covers 0x0..=0xB (odd).
            if op == 1 && cmode < 0xE {
                out = !out;
                if is_orr {
                    out &= old; // BIC immediate
                }
            } else if is_orr {
                out |= old; // ORR immediate
            }
            if q == 0 {
                out &= u128::from(u64::MAX);
            }
            cpu.state
                .v
                .write_raw(rd, out)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            cpu.state.pc = next_pc;
            return Ok(true);
        };
        let out = u128::from(half) | (u128::from(half) << 64);
        cpu.state
            .v
            .write_raw(rd, out)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 4. AdvSIMD EXT.
    if (instruction & 0xBFE0_8400) == 0x2E00_0000 {
        let q = (instruction >> 30) & 1;
        let imm4 = ((instruction >> 11) & 0xF) as usize;
        let byte_count = if q == 0 { 8 } else { 16 };
        if q == 0 && imm4 >= 8 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let vn = cpu
            .state
            .v
            .read_raw(((instruction >> 5) & 0x1F) as usize)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?
            .to_le_bytes();
        let vm = cpu
            .state
            .v
            .read_raw(((instruction >> 16) & 0x1F) as usize)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?
            .to_le_bytes();
        let mut concat = [0u8; 32];
        concat[..byte_count].copy_from_slice(&vn[..byte_count]);
        concat[byte_count..byte_count * 2].copy_from_slice(&vm[..byte_count]);
        let mut out = [0u8; 16];
        out[..byte_count].copy_from_slice(&concat[imm4..imm4 + byte_count]);
        cpu.state
            .v
            .write_raw((instruction & 0x1F) as usize, u128::from_le_bytes(out))
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 5. AdvSIMD Permute: ZIP1/ZIP2/UZP1/UZP2/TRN1/TRN2.
    if (instruction & 0xBF20_8C00) == 0x0E00_0800 {
        let opcode = (instruction >> 12) & 7;
        if matches!(opcode, 1 | 2 | 3 | 5 | 6 | 7) {
            let q = (instruction >> 30) & 1;
            let size = (instruction >> 22) & 3;
            if q == 0 && size == 3 {
                return Err(CpuFault::UnsupportedInstruction(instruction));
            }
            let elem_bits = 8u32 << size;
            let lanes = ((if q == 0 { 64 } else { 128 }) / elem_bits) as usize;
            let vn = ((instruction >> 5) & 0x1F) as usize;
            let vm = ((instruction >> 16) & 0x1F) as usize;
            let vd = (instruction & 0x1F) as usize;
            let mut a = [0u128; 16];
            let mut b = [0u128; 16];
            for l in 0..lanes {
                a[l] = cpu
                    .state
                    .v
                    .read_lane(vn, elem_bits, l)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
                b[l] = cpu
                    .state
                    .v
                    .read_lane(vm, elem_bits, l)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            }
            let mut out_lanes = [0u128; 16];
            match opcode {
                1 | 5 => {
                    // UZP1 (even) / UZP2 (odd)
                    let part = if opcode == 5 { 1 } else { 0 };
                    for l in 0..(lanes / 2) {
                        out_lanes[l] = a[l * 2 + part];
                        out_lanes[lanes / 2 + l] = b[l * 2 + part];
                    }
                }
                2 | 6 => {
                    // TRN1 / TRN2
                    let part = if opcode == 6 { 1 } else { 0 };
                    for l in (0..lanes).step_by(2) {
                        out_lanes[l] = a[l + part];
                        out_lanes[l + 1] = b[l + part];
                    }
                }
                _ => {
                    // ZIP1 / ZIP2
                    let base = if opcode == 7 { lanes / 2 } else { 0 };
                    for l in 0..(lanes / 2) {
                        out_lanes[l * 2] = a[base + l];
                        out_lanes[l * 2 + 1] = b[base + l];
                    }
                }
            }
            cpu.state
                .v
                .write_raw(vd, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            for l in 0..lanes {
                cpu.state
                    .v
                    .write_lane(vd, elem_bits, l, out_lanes[l])
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            }
            cpu.state.pc = next_pc;
            return Ok(true);
        }
    }

    // 6. AdvSIMD Immediate Shifts: SHL / SSHR / USHR (immh != 0).
    let imm_shift_base = instruction & 0xBF80_FC00;
    if matches!(imm_shift_base, 0x0F00_5400 | 0x0F00_0400 | 0x2F00_0400) {
        let immh = (instruction >> 19) & 0xF;
        if immh != 0 {
            let q = (instruction >> 30) & 1;
            let immhb = (instruction >> 16) & 0x7F;
            let (elem_bits, sh_l, sh_r) = if immh >= 8 {
                if q == 0 {
                    return Err(CpuFault::UnsupportedInstruction(instruction));
                }
                (64u32, immhb - 64, 128 - immhb)
            } else if immh >= 4 {
                (32, immhb - 32, 64 - immhb)
            } else if immh >= 2 {
                (16, immhb - 16, 32 - immhb)
            } else {
                (8, immhb - 8, 16 - immhb)
            };
            let lanes = ((if q == 0 { 64 } else { 128 }) / elem_bits) as usize;
            let vn = ((instruction >> 5) & 0x1F) as usize;
            let vd = (instruction & 0x1F) as usize;
            let mut src = [0u128; 16];
            for l in 0..lanes {
                src[l] = cpu
                    .state
                    .v
                    .read_lane(vn, elem_bits, l)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            }
            cpu.state
                .v
                .write_raw(vd, 0)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            for l in 0..lanes {
                let res = match imm_shift_base {
                    0x0F00_5400 => src[l] << sh_l, // SHL
                    0x0F00_0400 => {
                        // SSHR
                        let s = lane_signed(src[l], elem_bits);
                        if sh_r >= elem_bits {
                            if s < 0 {
                                lane_mask_u128(elem_bits)
                            } else {
                                0
                            }
                        } else {
                            (s >> sh_r) as u64 as u128
                        }
                    }
                    _ => {
                        // USHR
                        if sh_r >= elem_bits {
                            0
                        } else {
                            src[l] >> sh_r
                        }
                    }
                };
                cpu.state
                    .v
                    .write_lane(vd, elem_bits, l, res)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            }
            cpu.state.pc = next_pc;
            return Ok(true);
        }
    }

    // 6. AdvSIMD Integer Three-Same (MUL/MLA/MLS/CM*/SMAX/SMIN/UMAX/UMIN/SSHL/USHL).
    let int_3same = instruction & 0xBF20_FC00;
    if matches!(
        int_3same,
        0x0E20_9C00
            | 0x0E20_9400
            | 0x2E20_9400
            | 0x2E20_8C00
            | 0x0E20_3400
            | 0x2E20_3400
            | 0x0E20_3C00
            | 0x2E20_3C00
            | 0x0E20_8C00
            | 0x0E20_6400
            | 0x0E20_6C00
            | 0x2E20_6400
            | 0x2E20_6C00
            | 0x0E20_4400
            | 0x2E20_4400
    ) {
        let q = (instruction >> 30) & 1;
        let size = (instruction >> 22) & 3;
        let allows_64 = matches!(
            int_3same,
            0x2E20_8C00
                | 0x0E20_3400
                | 0x2E20_3400
                | 0x0E20_3C00
                | 0x2E20_3C00
                | 0x0E20_8C00
                | 0x0E20_4400
                | 0x2E20_4400
        );
        if size == 3 && (q == 0 || !allows_64) {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let elem_bits = 8u32 << size;
        let lanes = ((if q == 0 { 64 } else { 128 }) / elem_bits) as usize;
        let mask = lane_mask_u128(elem_bits);
        let vn = ((instruction >> 5) & 0x1F) as usize;
        let vm = ((instruction >> 16) & 0x1F) as usize;
        let vd = (instruction & 0x1F) as usize;
        let mut a = [0u128; 16];
        let mut b = [0u128; 16];
        let mut d = [0u128; 16];
        for l in 0..lanes {
            a[l] = cpu
                .state
                .v
                .read_lane(vn, elem_bits, l)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            b[l] = cpu
                .state
                .v
                .read_lane(vm, elem_bits, l)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            d[l] = cpu
                .state
                .v
                .read_lane(vd, elem_bits, l)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        }
        cpu.state
            .v
            .write_raw(vd, 0)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        for l in 0..lanes {
            let sa = lane_signed(a[l], elem_bits);
            let sb = lane_signed(b[l], elem_bits);
            let res = match int_3same {
                0x0E20_9C00 => a[l].wrapping_mul(b[l]),
                0x0E20_9400 => d[l].wrapping_add(a[l].wrapping_mul(b[l])),
                0x2E20_9400 => d[l].wrapping_sub(a[l].wrapping_mul(b[l])),
                0x2E20_8C00 => {
                    if a[l] == b[l] { mask } else { 0 }
                }
                0x0E20_3400 => {
                    if sa > sb { mask } else { 0 }
                }
                0x2E20_3400 => {
                    if a[l] > b[l] { mask } else { 0 }
                }
                0x0E20_3C00 => {
                    if sa >= sb { mask } else { 0 }
                }
                0x2E20_3C00 => {
                    if a[l] >= b[l] { mask } else { 0 }
                }
                0x0E20_8C00 => {
                    if (a[l] & b[l]) != 0 { mask } else { 0 }
                }
                0x0E20_6400 => (sa.max(sb) as u64) as u128,
                0x0E20_6C00 => (sa.min(sb) as u64) as u128,
                0x2E20_6400 => a[l].max(b[l]),
                0x2E20_6C00 => a[l].min(b[l]),
                0x0E20_4400 => {
                    let sh = (b[l] as u8) as i8 as i32;
                    if sh >= 0 {
                        let u = sh as u32;
                        if u >= elem_bits { 0 } else { a[l] << u }
                    } else {
                        let u = (-sh) as u32;
                        if u >= elem_bits {
                            if sa < 0 { mask } else { 0 }
                        } else {
                            (sa >> u) as u64 as u128
                        }
                    }
                }
                _ => {
                    let sh = (b[l] as u8) as i8 as i32;
                    if sh >= 0 {
                        let u = sh as u32;
                        if u >= elem_bits { 0 } else { a[l] << u }
                    } else {
                        let u = (-sh) as u32;
                        if u >= elem_bits { 0 } else { a[l] >> u }
                    }
                }
            };
            cpu.state
                .v
                .write_lane(vd, elem_bits, l, res)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 7. AdvSIMD Compare Zero (CMEQ/CMGT/CMGE/CMLT/CMLE #0).
    let cmp_zero = instruction & 0xBF3F_FC00;
    if matches!(
        cmp_zero,
        0x0E20_8800 | 0x0E20_9800 | 0x0E20_A800 | 0x2E20_8800 | 0x2E20_9800
    ) {
        let q = (instruction >> 30) & 1;
        let size = (instruction >> 22) & 3;
        if q == 0 && size == 3 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let elem_bits = 8u32 << size;
        let lanes = ((if q == 0 { 64 } else { 128 }) / elem_bits) as usize;
        let mask = lane_mask_u128(elem_bits);
        let vn = ((instruction >> 5) & 0x1F) as usize;
        let vd = (instruction & 0x1F) as usize;
        let mut a = [0u128; 16];
        for l in 0..lanes {
            a[l] = cpu
                .state
                .v
                .read_lane(vn, elem_bits, l)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        }
        cpu.state
            .v
            .write_raw(vd, 0)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        for l in 0..lanes {
            let s = lane_signed(a[l], elem_bits);
            let hit = match cmp_zero {
                0x0E20_8800 => s > 0,
                0x0E20_9800 => s == 0,
                0x0E20_A800 => s < 0,
                0x2E20_8800 => s >= 0,
                _ => s <= 0,
            };
            if hit {
                cpu.state
                    .v
                    .write_lane(vd, elem_bits, l, mask)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            }
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 8. AdvSIMD Across-Lanes: ADDV / SMAXV / SMINV / UMAXV / UMINV (8B/16B/4H/8H/4S).
    if matches!(
        cmp_zero,
        0x0E31_B800 | 0x0E30_A800 | 0x0E31_A800 | 0x2E30_A800 | 0x2E31_A800
    ) {
        let q = (instruction >> 30) & 1;
        let size = (instruction >> 22) & 3;
        if size == 3 || (q == 0 && size == 2) {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let elem_bits = 8u32 << size;
        let lanes = ((if q == 0 { 64 } else { 128 }) / elem_bits) as usize;
        let mask = lane_mask_u128(elem_bits);
        let vn = ((instruction >> 5) & 0x1F) as usize;
        let vd = (instruction & 0x1F) as usize;
        let mut acc = cpu
            .state
            .v
            .read_lane(vn, elem_bits, 0)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        for l in 1..lanes {
            let v = cpu
                .state
                .v
                .read_lane(vn, elem_bits, l)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            acc = match cmp_zero {
                0x0E31_B800 => acc.wrapping_add(v) & mask,
                0x0E30_A800 => {
                    (lane_signed(acc, elem_bits).max(lane_signed(v, elem_bits)) as u64 as u128)
                        & mask
                }
                0x0E31_A800 => {
                    (lane_signed(acc, elem_bits).min(lane_signed(v, elem_bits)) as u64 as u128)
                        & mask
                }
                0x2E30_A800 => acc.max(v),
                _ => acc.min(v),
            };
        }
        cpu.state
            .v
            .write_raw(vd, acc & mask)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 9. AdvSIMD Vector FP Three-Same (FADD/FSUB/FMUL/FDIV/FMAX/FMIN/FMAXNM/FMINNM/FMLA/FMLS).
    let key = instruction & 0xBFA0_FC00;
    if matches!(
        key,
        0x0E20_D400
            | 0x0EA0_D400
            | 0x2E20_DC00
            | 0x2E20_FC00
            | 0x0E20_F400
            | 0x0EA0_F400
            | 0x0E20_C400
            | 0x0EA0_C400
            | 0x0E20_CC00
            | 0x0EA0_CC00
    ) {
        let q = (instruction >> 30) & 1;
        let is_64 = (instruction >> 22) & 1 != 0;
        if q == 0 && is_64 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let elem_bits = if is_64 { 64u32 } else { 32u32 };
        let lanes = ((if q == 0 { 64 } else { 128 }) / elem_bits) as usize;
        let vn = ((instruction >> 5) & 0x1F) as usize;
        let vm = ((instruction >> 16) & 0x1F) as usize;
        let vd = (instruction & 0x1F) as usize;
        let mut lhs = [0u64; 4];
        let mut rhs = [0u64; 4];
        let mut acc = [0u64; 4];
        for l in 0..lanes {
            lhs[l] = cpu
                .state
                .v
                .read_lane(vn, elem_bits, l)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            rhs[l] = cpu
                .state
                .v
                .read_lane(vm, elem_bits, l)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
            acc[l] = cpu
                .state
                .v
                .read_lane(vd, elem_bits, l)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))? as u64;
        }
        let mut results = [0u64; 4];
        let mut fpsr_add = 0u32;
        let fpcr = cpu.state.fpcr;
        for l in 0..lanes {
            let (r, f) = match key {
                0x0E20_D400 => a64_fp::scalar_add(lhs[l], rhs[l], elem_bits, fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                0x0EA0_D400 => a64_fp::scalar_sub(lhs[l], rhs[l], elem_bits, fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                0x2E20_DC00 => a64_fp::scalar_mul(lhs[l], rhs[l], elem_bits, fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                0x2E20_FC00 => a64_fp::scalar_div(lhs[l], rhs[l], elem_bits, fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                0x0E20_F400 => (
                    a64_fp::scalar_min_max(lhs[l], rhs[l], elem_bits, fpcr, true)
                        .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                    0,
                ),
                0x0EA0_F400 => (
                    a64_fp::scalar_min_max(lhs[l], rhs[l], elem_bits, fpcr, false)
                        .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                    0,
                ),
                0x0E20_C400 => a64_fp::scalar_min_max_number(lhs[l], rhs[l], elem_bits, fpcr, true)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                0x0EA0_C400 => {
                    a64_fp::scalar_min_max_number(lhs[l], rhs[l], elem_bits, fpcr, false)
                        .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?
                }
                0x0E20_CC00 => a64_fp::scalar_fma(lhs[l], rhs[l], acc[l], elem_bits, fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
                _ => a64_fp::scalar_fmsub(lhs[l], rhs[l], acc[l], elem_bits, fpcr)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?,
            };
            results[l] = r;
            fpsr_add |= f;
        }
        cpu.state
            .v
            .write_raw(vd, 0)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        for l in 0..lanes {
            cpu.state
                .v
                .write_lane(vd, elem_bits, l, u128::from(results[l]))
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        }
        cpu.state.fpsr |= fpsr_add;
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 10. AdvSIMD Vector FABS / FNEG.
    let fp_unary = instruction & 0xBFBF_FC00;
    if fp_unary == 0x0EA0_F800 || fp_unary == 0x2EA0_F800 {
        let q = (instruction >> 30) & 1;
        let is_64 = (instruction >> 22) & 1 != 0;
        if q == 0 && is_64 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let elem_bits = if is_64 { 64u32 } else { 32u32 };
        let lanes = ((if q == 0 { 64 } else { 128 }) / elem_bits) as usize;
        let sign_bit = 1u128 << (elem_bits - 1);
        let vn = ((instruction >> 5) & 0x1F) as usize;
        let vd = (instruction & 0x1F) as usize;
        let mut src = [0u128; 4];
        for l in 0..lanes {
            src[l] = cpu
                .state
                .v
                .read_lane(vn, elem_bits, l)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        }
        cpu.state
            .v
            .write_raw(vd, 0)
            .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        for l in 0..lanes {
            let v = if fp_unary == 0x2EA0_F800 {
                src[l] ^ sign_bit
            } else {
                src[l] & !sign_bit
            };
            cpu.state
                .v
                .write_lane(vd, elem_bits, l, v)
                .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 11. AdvSIMD LD1 / ST1 multiple structures (1–4 regs, unindexed & post-index).
    if (instruction & 0xBF20_0000) == 0x0C00_0000 {
        let q = (instruction >> 30) & 1;
        let post_index = (instruction & 0x0080_0000) != 0;
        if !post_index && (instruction & 0x001F_0000) != 0 {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        }
        let is_load = (instruction & 0x0040_0000) != 0;
        let opcode = (instruction >> 12) & 0xF;
        let reg_count = match opcode {
            7 => 1usize,
            10 => 2usize,
            6 => 3usize,
            2 => 4usize,
            _ => return Err(CpuFault::UnsupportedInstruction(instruction)),
        };
        let bytes_per_reg = if q == 0 { 8usize } else { 16usize };
        let total_bytes = reg_count * bytes_per_reg;
        let rn = (instruction >> 5) & 0x1F;
        let vt = (instruction & 0x1F) as usize;
        let addr = cpu.state.read_general(rn, true, true);
        if is_load {
            let mut buf = [0u8; 64];
            memory
                .read(addr, &mut buf[..total_bytes])
                .map_err(CpuFault::Memory)?;
            for i in 0..reg_count {
                let mut reg_bytes = [0u8; 16];
                reg_bytes[..bytes_per_reg]
                    .copy_from_slice(&buf[i * bytes_per_reg..(i + 1) * bytes_per_reg]);
                cpu.state
                    .v
                    .write_raw((vt + i) & 31, u128::from_le_bytes(reg_bytes))
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?;
            }
        } else {
            let mut buf = [0u8; 64];
            for i in 0..reg_count {
                let reg_bytes = cpu
                    .state
                    .v
                    .read_raw((vt + i) & 31)
                    .map_err(|_| CpuFault::UnsupportedInstruction(instruction))?
                    .to_le_bytes();
                buf[i * bytes_per_reg..(i + 1) * bytes_per_reg]
                    .copy_from_slice(&reg_bytes[..bytes_per_reg]);
            }
            memory
                .write(addr, &buf[..total_bytes])
                .map_err(CpuFault::Memory)?;
        }
        if post_index {
            let rm = (instruction >> 16) & 0x1F;
            let inc = if rm == 31 {
                total_bytes as u64
            } else {
                cpu.state.read_general(rm, true, false)
            };
            let updated = addr.checked_add(inc).ok_or(CpuFault::AddressOverflow)?;
            cpu.state.write_general(rn, updated, true, true);
        }
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 13. ARMv8.1 LSE CAS (B/H/W/X): o2=1, o1=1, Rt2=31, L=A, o0=R.
    if (instruction & 0x3FA0_7C00) == 0x08A0_7C00 {
        let size_log2 = (instruction >> 30) & 3;
        let elem_size = 1usize << size_log2;
        let is_64 = elem_size == 8;
        let rs = (instruction >> 16) & 0x1F;
        let rn = (instruction >> 5) & 0x1F;
        let rt = instruction & 0x1F;
        let addr = cpu.state.read_general(rn, true, true);
        let expected = cpu.state.read_general(rs, is_64, false);
        let desired = cpu.state.read_general(rt, is_64, false);
        let mut buf = [0u8; 8];
        memory
            .read(addr, &mut buf[..elem_size])
            .map_err(CpuFault::Memory)?;
        let current = u64::from_le_bytes(buf);
        let mask = if is_64 {
            u64::MAX
        } else {
            (1u64 << (elem_size * 8)) - 1
        };
        if (current & mask) == (expected & mask) {
            memory
                .write(addr, &desired.to_le_bytes()[..elem_size])
                .map_err(CpuFault::Memory)?;
        }
        cpu.state.write_general(rs, current, is_64, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    // 14. ARMv8.1 LSE SWP / LDADD / LDCLR / LDEOR / LDSET / LDSMAX / LDSMIN / LDUMAX / LDUMIN.
    if (instruction & 0x3B20_0C00) == 0x3820_0000 {
        let size_log2 = (instruction >> 30) & 3;
        let elem_size = 1usize << size_log2;
        let is_64 = elem_size == 8;
        let bits = (elem_size * 8) as u32;
        let o3 = (instruction >> 15) & 1;
        let opc = (instruction >> 12) & 7;
        let rs = (instruction >> 16) & 0x1F;
        let rn = (instruction >> 5) & 0x1F;
        let rt = instruction & 0x1F;
        let addr = cpu.state.read_general(rn, true, true);
        let operand = cpu.state.read_general(rs, is_64, false);
        let mut buf = [0u8; 8];
        memory
            .read(addr, &mut buf[..elem_size])
            .map_err(CpuFault::Memory)?;
        let old = u64::from_le_bytes(buf);
        let new_val = if o3 == 1 && opc == 0 {
            operand // SWP
        } else if o3 == 0 {
            let so = sign_extend(old, bits);
            let sv = sign_extend(operand, bits);
            match opc {
                0 => old.wrapping_add(operand),        // LDADD
                1 => old & !operand,                   // LDCLR
                2 => old ^ operand,                    // LDEOR
                3 => old | operand,                    // LDSET
                4 => so.max(sv) as u64,                // LDSMAX
                5 => so.min(sv) as u64,                // LDSMIN
                6 => old.max(operand),                 // LDUMAX
                _ => old.min(operand),                 // LDUMIN
            }
        } else {
            return Err(CpuFault::UnsupportedInstruction(instruction));
        };
        memory
            .write(addr, &new_val.to_le_bytes()[..elem_size])
            .map_err(CpuFault::Memory)?;
        cpu.state.write_general(rt, old, is_64, false);
        cpu.state.pc = next_pc;
        return Ok(true);
    }

    Ok(false)
}

pub const fn abi_self_check() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{Permissions, PAGE_SIZE};

    #[test]
    fn executes_advsimd_copy_movi_permute_cmp_shift_fp_and_ld1_st1() {
        let mut mem = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let words: [u32; 12] = [
            0x4F00_0400, // MOVI V0.4S, #0
            0x4E04_0C21, // DUP V1.4S, W1
            0x4E0C_1C41, // INS V1.S[1], W2
            0x0E04_3C23, // UMOV W3, V1.S[0]
            0x4E81_3804, // ZIP1 V4.4S, V0.4S, V1.4S
            0x4F21_5429, // SHL V9.4S, V1.4S, #1
            0x4EA0_9805, // CMEQ V5.4S, V0.4S, #0
            0x4EB1_B826, // ADDV S6, V1.4S
            0x4E2A_D547, // FADD V7.4S, V10.4S, V10.4S (1.0f + 1.0f = 2.0f)
            0x4C00_7807, // ST1 {V7.4S}, [X0]
            0x4C40_7808, // LD1 {V8.4S}, [X0]
            0xD503_201F, // NOP
        ];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        mem.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code))
            .unwrap();
        mem.map(0x20_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        let mut cpu = A64Cpu::new(0x10_000, 0x20_800);
        cpu.state.x[0] = 0x20_000;
        cpu.state.x[1] = 10;
        cpu.state.x[2] = 20;
        let one_f = u128::from(0x3F80_0000u32);
        cpu.state
            .v
            .write_raw(10, one_f | (one_f << 32) | (one_f << 64) | (one_f << 96))
            .unwrap();
        let exit = cpu.run_slice(&mut mem, words.len() as u64);
        assert_eq!(exit, crate::a64_cpu::CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_raw(0).unwrap(), 0);
        assert_eq!(cpu.state.x[3], 10);
        assert_eq!(cpu.state.v.read_lane(1, 32, 1).unwrap(), 20);
        assert_eq!(cpu.state.v.read_lane(4, 32, 0).unwrap(), 0);
        assert_eq!(cpu.state.v.read_lane(4, 32, 1).unwrap(), 10);
        assert_eq!(cpu.state.v.read_lane(9, 32, 0).unwrap(), 20);
        assert_eq!(cpu.state.v.read_lane(5, 32, 0).unwrap(), 0xFFFF_FFFF);
        assert_eq!(cpu.state.v.read_lane(6, 32, 0).unwrap(), 50); // 10+20+10+10
        assert_eq!(cpu.state.v.read_lane(8, 32, 0).unwrap(), 0x4000_0000); // 2.0f
    }

    #[test]
    fn executes_advsimd_modimm_fp_unary_fma_and_postindex_ld1_st1() {
        let mut mem = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let modimm = |q: u32, op: u32, cmode: u32, imm8: u32, rd: u32| {
            (q << 30)
                | (op << 29)
                | 0x0F00_0400
                | (((imm8 >> 5) & 7) << 16)
                | (cmode << 12)
                | ((imm8 & 0x1F) << 5)
                | rd
        };
        let words: [u32; 12] = [
            modimm(1, 0, 2, 0x42, 0),  // MOVI V0.4S, #0x42, LSL #8 -> 0x4200 (must overwrite)
            modimm(1, 0, 1, 0x01, 0),  // ORR  V0.4S, #0x01 -> 0x4201
            modimm(1, 1, 3, 0x02, 0),  // BIC  V0.4S, #0x02, LSL #8 -> 0x4001
            modimm(1, 1, 0xC, 0x12, 1), // MVNI V1.4S, #0x12, MSL #8 -> !0x12FF
            modimm(1, 1, 0xF, 0x70, 2), // FMOV V2.2D, #1.0
            modimm(1, 0, 0xF, 0x70, 3), // FMOV V3.4S, #1.0
            0x4E23_CC64,                // FMLA V4.4S, V3.4S, V3.4S (0 + 1*1 = 1.0f)
            0x4EA3_CC64,                // FMLS V4.4S, V3.4S, V3.4S (1 - 1*1 = 0.0f)
            0x6EA0_F865,                // FNEG V5.4S, V3.4S (-1.0f)
            0x4EA0_F8A6,                // FABS V6.4S, V5.4S (+1.0f)
            0x4C9F_7806,                // ST1  {V6.4S}, [X0], #16
            0x4CDF_7827,                // LD1  {V7.4S}, [X1], #16
        ];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        mem.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code))
            .unwrap();
        mem.map(0x20_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        let mut cpu = A64Cpu::new(0x10_000, 0x20_800);
        cpu.state.x[0] = 0x20_000;
        cpu.state.x[1] = 0x20_000;
        cpu.state.v.write_raw(0, u128::MAX).unwrap(); // verify MOVI overwrites old bits
        let exit = cpu.run_slice(&mut mem, words.len() as u64);
        assert_eq!(exit, crate::a64_cpu::CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.v.read_lane(0, 32, 0).unwrap(), 0x4001);
        assert_eq!(cpu.state.v.read_lane(1, 32, 0).unwrap(), !0x12FFu128 & 0xFFFF_FFFF);
        assert_eq!(cpu.state.v.read_lane(2, 64, 0).unwrap(), 0x3FF0_0000_0000_0000);
        assert_eq!(cpu.state.v.read_lane(2, 64, 1).unwrap(), 0x3FF0_0000_0000_0000);
        assert_eq!(cpu.state.v.read_lane(3, 32, 0).unwrap(), 0x3F80_0000);
        assert_eq!(cpu.state.v.read_lane(4, 32, 0).unwrap(), 0x0000_0000);
        assert_eq!(cpu.state.v.read_lane(5, 32, 0).unwrap(), 0xBF80_0000);
        assert_eq!(cpu.state.v.read_lane(6, 32, 0).unwrap(), 0x3F80_0000);
        assert_eq!(cpu.state.v.read_lane(7, 32, 3).unwrap(), 0x3F80_0000);
        assert_eq!(cpu.state.x[0], 0x20_010);
        assert_eq!(cpu.state.x[1], 0x20_010);
    }

    #[test]
    fn executes_armv81_lse_cas_swp_and_ldop_variants() {
        let mut mem = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let ldop = |opc: u32, rs: u32, rn: u32, rt: u32| {
            0xB820_0000 | (rs << 16) | (opc << 12) | (rn << 5) | rt
        };
        let words: [u32; 11] = [
            ldop(0, 1, 0, 2), // LDADD  W1, W2, [X0]   (100 -> 123)
            ldop(1, 3, 0, 4), // LDCLR  W3, W4, [X0]   (123 & !0x03 = 120)
            ldop(2, 5, 0, 6), // LDEOR  W5, W6, [X0]   (120 ^ 0x0F = 119)
            ldop(3, 7, 0, 8), // LDSET  W7, W8, [X0]   (119 | 0x80 = 247)
            ldop(4, 9, 0, 10), // LDSMAX W9, W10, [X0] (max_s(247, -5) = 247)
            ldop(5, 9, 0, 11), // LDSMIN W9, W11, [X0] (min_s(247, -5) = -5)
            ldop(6, 12, 0, 13), // LDUMAX W12, W13, [X0] (max_u(-5, 10) = -5)
            ldop(7, 12, 0, 14), // LDUMIN W12, W14, [X0] (min_u(-5, 10) = 10)
            0xB82F_8010,        // SWP    W15, W16, [X0] (10 -> 55)
            0x88F1_FC12,        // CASAL  W17, W18, [X0] (mismatch: 55 != 44)
            0x88F1_FC12,        // CASAL  W17, W18, [X0] (match: 55 == 55 -> 99)
        ];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        mem.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code))
            .unwrap();
        mem.map(0x20_000, PAGE_SIZE, Permissions::READ_WRITE, Some(&100u32.to_le_bytes()))
            .unwrap();
        let mut cpu = A64Cpu::new(0x10_000, 0x20_800);
        cpu.state.x[0] = 0x20_000;
        cpu.state.x[1] = 23;
        cpu.state.x[3] = 0x03;
        cpu.state.x[5] = 0x0F;
        cpu.state.x[7] = 0x80;
        cpu.state.x[9] = (-5i32 as u32) as u64;
        cpu.state.x[12] = 10;
        cpu.state.x[15] = 55;
        cpu.state.x[17] = 44; // first CASAL mismatches, gets overwritten with 55
        cpu.state.x[18] = 99;
        let exit = cpu.run_slice(&mut mem, words.len() as u64);
        assert_eq!(exit, crate::a64_cpu::CpuExit::SliceBudgetExhausted);
        assert_eq!(cpu.state.x[2], 100);
        assert_eq!(cpu.state.x[4], 123);
        assert_eq!(cpu.state.x[6], 120);
        assert_eq!(cpu.state.x[8], 119);
        assert_eq!(cpu.state.x[10], 247);
        assert_eq!(cpu.state.x[11], 247);
        assert_eq!(cpu.state.x[13], (-5i32 as u32) as u64);
        assert_eq!(cpu.state.x[14], (-5i32 as u32) as u64);
        assert_eq!(cpu.state.x[16], 10);
        assert_eq!(cpu.state.x[17], 55);
        let mut out = [0u8; 4];
        mem.read(0x20_000, &mut out).unwrap();
        assert_eq!(u32::from_le_bytes(out), 99);
    }

    #[test]
    fn rejects_invalid_advsimd_64bit_and_2s_across_lanes_encodings() {
        let bad_words: [u32; 2] = [
            0x4EE0_9C00, // MUL V0.2D, V0.2D, V0.2D (unallocated for size=3)
            0x0EB1_B800, // ADDV S0, V0.2S (unallocated for Q=0, size=2)
        ];
        for word in bad_words {
            let code = word.to_le_bytes();
            let mut m = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
            m.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code))
                .unwrap();
            let mut cpu = A64Cpu::new(0x10_000, 0x10_800);
            assert_eq!(
                cpu.run_slice(&mut m, 1),
                crate::a64_cpu::CpuExit::Fault(CpuFault::UnsupportedInstruction(word))
            );
        }
    }
}
