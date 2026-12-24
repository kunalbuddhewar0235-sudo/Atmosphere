//! Pure-Rust ARM64 native JIT emitter and W^X executable slab for hot basic blocks.
//!
//! Zero C++/Dynarmic dependency and zero external crates. Targets Snapdragon 7s
//! Gen 3 (Nothing Phone 3a / A059, Android 17 / API 37, arm64-v8a) with strict
//! W^X memory protection (`mmap(RW)` -> emit -> `mprotect(RX)` -> `dc cvau` /
//! `ic ivau` / `dsb ish` / `isb`). If the OS refuses executable mapping, the slab
//! cleanly returns `None` and execution remains on `A64BlockCache` fast-op
//! dispatch.
//!
//! On non-AArch64 hosts (e.g., x86_64 CI/dev machines), `compile_block_to_arm64`
//! still produces exact native ARM64 machine code that unit tests execute and
//! verify using `A64Cpu` as a self-hosting ARM64 execution oracle.

use crate::a64_cpu::sign_extend;

/// Maximum native ARM64 words emitted per compiled block.
pub const MAX_JIT_WORDS: usize = 256;
/// Maximum W^X slab capacity (1 MiB, keeps memory minimal on Nothing Phone 3a).
pub const JIT_SLAB_BYTES: usize = 1024 * 1024;
/// Maximum distinct guest GPRs mapped into callee-saved host registers `X22..=X28`.
pub const MAX_MAPPED_REGS: usize = 7;

const HOST_CTX: u32 = 19; // X19 = &mut JitContext
const HOST_BUDGET: u32 = 20; // X20 = remaining instruction budget
const HOST_EXEC: u32 = 21; // X21 = executed instructions counter
const HOST_TMP0: u32 = 9; // X9  = scratch
const HOST_TMP1: u32 = 10; // X10 = scratch
const HOST_TMP2: u32 = 11; // X11 = scratch
const HOST_REG_SLOTS: [u32; MAX_MAPPED_REGS] = [22, 23, 24, 25, 26, 27, 28];

pub const CTX_OFF_SP: u32 = 31 * 8; // 0x0F8
pub const CTX_OFF_PC: u32 = 32 * 8; // 0x100
pub const CTX_OFF_PSTATE: u32 = 33 * 8; // 0x108
pub const CTX_OFF_EXECUTED: u32 = 34 * 8; // 0x110

/// Fixed C-ABI register context exchanged between Rust and JIT-compiled ARM64 code.
#[repr(C)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JitContext {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: u64,
    pub executed: u64,
}

/// Metadata + emitted ARM64 machine code for one hot guest basic block.
#[derive(Clone, Debug)]
pub struct CompiledArm64Block {
    pub start_pc: u64,
    pub guest_inst_count: u32,
    pub self_loop: bool,
    pub clears_reservation_on_exit: bool,
    pub words: Vec<u32>,
}

/// Register-mapping helper assigning up to 7 guest GPRs (`0..=30`) to `X22..=X28`.
#[derive(Default)]
struct RegMap {
    guest_to_host: [Option<u32>; 31],
    mapped_guests: Vec<u32>,
}

impl RegMap {
    fn map_gpr(&mut self, guest: u32, allow_xzr: bool) -> Option<u32> {
        if guest == 31 {
            return if allow_xzr { Some(31) } else { None };
        }
        if guest > 30 {
            return None;
        }
        if let Some(host) = self.guest_to_host[guest as usize] {
            return Some(host);
        }
        let slot_idx = self.mapped_guests.len();
        if slot_idx >= MAX_MAPPED_REGS {
            return None;
        }
        let host = HOST_REG_SLOTS[slot_idx];
        self.guest_to_host[guest as usize] = Some(host);
        self.mapped_guests.push(guest);
        Some(host)
    }
}

#[derive(Clone, Copy, Debug)]
enum BranchTail {
    None,
    Uncond { target: u64, link: bool },
    Cond { cond: u32, target: u64 },
    Cbz { rt: u32, target: u64, nonzero: bool, is_64: bool },
}

#[inline]
fn enc_stp_pre(t1: u32, t2: u32, imm_bytes: i32) -> u32 {
    let imm7 = ((imm_bytes / 8) as u32) & 0x7F;
    0xA980_0000 | (imm7 << 15) | (t2 << 10) | (31 << 5) | t1
}

#[inline]
fn enc_ldp_post(t1: u32, t2: u32, imm_bytes: i32) -> u32 {
    let imm7 = ((imm_bytes / 8) as u32) & 0x7F;
    0xA8C0_0000 | (imm7 << 15) | (t2 << 10) | (31 << 5) | t1
}

#[inline]
fn enc_stp_off(t1: u32, t2: u32, off_bytes: i32) -> u32 {
    let imm7 = ((off_bytes / 8) as u32) & 0x7F;
    0xA900_0000 | (imm7 << 15) | (t2 << 10) | (31 << 5) | t1
}

#[inline]
fn enc_ldp_off(t1: u32, t2: u32, off_bytes: i32) -> u32 {
    let imm7 = ((off_bytes / 8) as u32) & 0x7F;
    0xA940_0000 | (imm7 << 15) | (t2 << 10) | (31 << 5) | t1
}

#[inline]
fn enc_ldr_x_imm(rt: u32, rn: u32, byte_off: u32) -> u32 {
    0xF940_0000 | ((byte_off / 8) << 10) | (rn << 5) | rt
}

#[inline]
fn enc_str_x_imm(rt: u32, rn: u32, byte_off: u32) -> u32 {
    0xF900_0000 | ((byte_off / 8) << 10) | (rn << 5) | rt
}

#[inline]
fn enc_mov_reg(rd: u32, rm: u32) -> u32 {
    0xAA00_03E0 | (rm << 16) | rd
}

#[inline]
fn enc_add_imm(rd: u32, rn: u32, imm12: u32) -> u32 {
    0x9100_0000 | ((imm12 & 0xFFF) << 10) | (rn << 5) | rd
}

#[inline]
fn enc_sub_imm(rd: u32, rn: u32, imm12: u32) -> u32 {
    0xD100_0000 | ((imm12 & 0xFFF) << 10) | (rn << 5) | rd
}

#[inline]
fn enc_cmp_imm(rn: u32, imm12: u32) -> u32 {
    0xF100_001F | ((imm12 & 0xFFF) << 10) | (rn << 5)
}

#[inline]
fn enc_movz_x(rd: u32, imm16: u16, hw: u32) -> u32 {
    0xD280_0000 | (hw << 21) | (u32::from(imm16) << 5) | rd
}

#[inline]
fn enc_movk_x(rd: u32, imm16: u16, hw: u32) -> u32 {
    0xF280_0000 | (hw << 21) | (u32::from(imm16) << 5) | rd
}

fn emit_mov_u64(words: &mut Vec<u32>, rd: u32, val: u64) {
    words.push(enc_movz_x(rd, (val & 0xFFFF) as u16, 0));
    let h1 = ((val >> 16) & 0xFFFF) as u16;
    let h2 = ((val >> 32) & 0xFFFF) as u16;
    let h3 = ((val >> 48) & 0xFFFF) as u16;
    if h1 != 0 {
        words.push(enc_movk_x(rd, h1, 1));
    }
    if h2 != 0 {
        words.push(enc_movk_x(rd, h2, 2));
    }
    if h3 != 0 {
        words.push(enc_movk_x(rd, h3, 3));
    }
}

#[inline]
fn enc_b_cond(cond: u32, byte_off: i32) -> u32 {
    let imm19 = ((byte_off / 4) as u32) & 0x7_FFFF;
    0x5400_0000 | (imm19 << 5) | (cond & 0xF)
}

#[inline]
fn enc_b(byte_off: i32) -> u32 {
    let imm26 = ((byte_off / 4) as u32) & 0x03FF_FFFF;
    0x1400_0000 | imm26
}

#[inline]
fn enc_cbz(rt: u32, byte_off: i32, nonzero: bool, is_64: bool) -> u32 {
    let imm19 = ((byte_off / 4) as u32) & 0x7_FFFF;
    (u32::from(is_64) << 31)
        | 0x3400_0000
        | (u32::from(nonzero) << 24)
        | (imm19 << 5)
        | rt
}

fn patch_b_cond(words: &mut [u32], idx: usize, target_idx: usize, cond: u32) {
    let byte_off = ((target_idx as i32) - (idx as i32)) * 4;
    words[idx] = enc_b_cond(cond, byte_off);
}

fn patch_b(words: &mut [u32], idx: usize, target_idx: usize) {
    let byte_off = ((target_idx as i32) - (idx as i32)) * 4;
    words[idx] = enc_b(byte_off);
}

fn patch_cbz(words: &mut [u32], idx: usize, target_idx: usize, rt: u32, nonzero: bool, is_64: bool) {
    let byte_off = ((target_idx as i32) - (idx as i32)) * 4;
    words[idx] = enc_cbz(rt, byte_off, nonzero, is_64);
}

fn emit_store_pstate(words: &mut Vec<u32>) {
    words.push(0xD53B_4200 | HOST_TMP0); // MRS X9, NZCV
    words.push(enc_ldr_x_imm(HOST_TMP1, HOST_CTX, CTX_OFF_PSTATE));
    words.push(enc_movz_x(HOST_TMP2, 0xFFFF, 0));
    words.push(enc_movk_x(HOST_TMP2, 0x0FFF, 1));
    words.push(0x8A00_0000 | (HOST_TMP2 << 16) | (HOST_TMP1 << 5) | HOST_TMP1); // AND X10, X10, X11
    words.push(0xAA00_0000 | (HOST_TMP1 << 16) | (HOST_TMP0 << 5) | HOST_TMP0); // ORR X9, X9, X10
    words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PSTATE));
}

fn emit_epilogue(words: &mut Vec<u32>, regmap: &RegMap) {
    for (idx, guest) in regmap.mapped_guests.iter().copied().enumerate() {
        words.push(enc_str_x_imm(HOST_REG_SLOTS[idx], HOST_CTX, guest * 8));
    }
    emit_store_pstate(words);
    words.push(enc_str_x_imm(HOST_EXEC, HOST_CTX, CTX_OFF_EXECUTED));
    words.push(enc_mov_reg(0, HOST_EXEC));
    words.push(enc_ldp_off(27, 28, 80));
    words.push(enc_ldp_off(25, 26, 64));
    words.push(enc_ldp_off(23, 24, 48));
    words.push(enc_ldp_off(21, 22, 32));
    words.push(enc_ldp_off(19, 20, 16));
    words.push(enc_ldp_post(29, 30, 96));
    words.push(0xD65F_03C0); // RET
}

/// Attempt to compile a hot guest ARM64 basic block into native ARM64 machine code.
///
/// Supported straight-line guest ops (with optional `B`/`B.cond`/`CBZ`/`CBNZ` tail,
/// including self-loops back to `start_pc` bounded strictly by `remaining_budget`):
/// - `NOP`
/// - `MOVZ` / `MOVN` / `MOVK` (`W`/`X`)
/// - `ADD` / `SUB` / `ADDS` / `SUBS` immediate (`W`/`X`, non-SP)
/// - `ADD` / `SUB` / `ADDS` / `SUBS` shifted register (`W`/`X`, non-reserved shift)
/// - `AND` / `ORR` / `EOR` / `ANDS` shifted register (`W`/`X`, incl. inverted)
/// - `ADR` / `ADRP` (materialized as constant `MOVZ`/`MOVK`)
/// - `B` / `BL` / `B.cond` / `CBZ` / `CBNZ` terminator
///
/// Returns `None` cleanly if the block uses memory, FP/SIMD, LSE, system regs,
/// `SP`, or more than 7 distinct GPRs (leaving execution in `A64BlockCache`).
pub fn compile_block_to_arm64(start_pc: u64, raw_words: &[u32]) -> Option<CompiledArm64Block> {
    if raw_words.is_empty() || raw_words.len() > 64 {
        return None;
    }

    let mut regmap = RegMap::default();
    let mut body: Vec<u32> = Vec::with_capacity(raw_words.len() + 4);
    let mut tail = BranchTail::None;
    let mut fallthrough_pc = start_pc;

    for (idx, &raw) in raw_words.iter().enumerate() {
        let pc = start_pc.checked_add((idx as u64) * 4)?;
        let next_pc = pc.checked_add(4)?;
        let is_last = idx + 1 == raw_words.len();

        if raw == 0xD503_201F {
            body.push(0xD503_201F);
            fallthrough_pc = next_pc;
            continue;
        }
        // B / BL
        if raw & 0x7C00_0000 == 0x1400_0000 {
            if !is_last {
                return None;
            }
            let imm = sign_extend(u64::from(raw & 0x03FF_FFFF), 26) * 4;
            let target = if imm >= 0 {
                pc.checked_add(imm as u64)?
            } else {
                pc.checked_sub(imm.unsigned_abs())?
            };
            let link = (raw & 0x8000_0000) != 0;
            if link {
                let lr = regmap.map_gpr(30, false)?;
                emit_mov_u64(&mut body, lr, next_pc);
            }
            tail = BranchTail::Uncond { target, link };
            fallthrough_pc = target;
            break;
        }
        // B.cond
        if raw & 0xFF00_0010 == 0x5400_0000 {
            if !is_last {
                return None;
            }
            let imm = sign_extend(u64::from((raw >> 5) & 0x7_FFFF), 19) * 4;
            let target = if imm >= 0 {
                pc.checked_add(imm as u64)?
            } else {
                pc.checked_sub(imm.unsigned_abs())?
            };
            tail = BranchTail::Cond { cond: raw & 0xF, target };
            fallthrough_pc = next_pc;
            break;
        }
        // CBZ / CBNZ
        if raw & 0x7E00_0000 == 0x3400_0000 {
            if !is_last {
                return None;
            }
            let imm = sign_extend(u64::from((raw >> 5) & 0x7_FFFF), 19) * 4;
            let target = if imm >= 0 {
                pc.checked_add(imm as u64)?
            } else {
                pc.checked_sub(imm.unsigned_abs())?
            };
            let rt_host = regmap.map_gpr(raw & 0x1F, true)?;
            tail = BranchTail::Cbz {
                rt: rt_host,
                target,
                nonzero: (raw & (1 << 24)) != 0,
                is_64: (raw >> 31) != 0,
            };
            fallthrough_pc = next_pc;
            break;
        }
        // ADR / ADRP
        if raw & 0x1F00_0000 == 0x1000_0000 {
            let imm = (((raw >> 5) & 0x7_FFFF) << 2) | ((raw >> 29) & 3);
            let disp = sign_extend(u64::from(imm), 21);
            let page_rel = (raw & 0x8000_0000) != 0;
            let base = if page_rel { pc & !0xFFF } else { pc };
            let scaled = if page_rel { disp.checked_mul(4096)? } else { disp };
            let target = if scaled >= 0 {
                base.checked_add(scaled as u64)?
            } else {
                base.checked_sub(scaled.unsigned_abs())?
            };
            let rd = raw & 0x1F;
            if rd != 31 {
                let rd_host = regmap.map_gpr(rd, false)?;
                emit_mov_u64(&mut body, rd_host, target);
            }
            fallthrough_pc = next_pc;
            continue;
        }
        // MOVN / MOVZ / MOVK
        let mw = raw & 0x7F80_0000;
        if mw == 0x1280_0000 || mw == 0x5280_0000 || mw == 0x7280_0000 {
            let is_64 = (raw >> 31) != 0;
            let hw = (raw >> 21) & 3;
            if !is_64 && hw > 1 {
                return None;
            }
            let rd_host = regmap.map_gpr(raw & 0x1F, true)?;
            body.push((raw & !0x1F) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // ADD / SUB immediate (reject SP usage so guest SP never collides with host SP).
        if raw & 0x1F00_0000 == 0x1100_0000 {
            let set_flags = (raw & (1 << 29)) != 0;
            let rn = (raw >> 5) & 0x1F;
            let rd = raw & 0x1F;
            if rn == 31 || (!set_flags && rd == 31) {
                return None;
            }
            let rn_host = regmap.map_gpr(rn, false)?;
            let rd_host = regmap.map_gpr(rd, set_flags)?;
            body.push((raw & !0x03FF) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // ADD / SUB shifted register.
        if raw & 0x1F20_0000 == 0x0B00_0000 {
            let shift_type = (raw >> 22) & 3;
            if (raw & (1 << 21)) != 0 || shift_type == 3 {
                return None;
            }
            let rn_host = regmap.map_gpr((raw >> 5) & 0x1F, true)?;
            let rm_host = regmap.map_gpr((raw >> 16) & 0x1F, true)?;
            let rd_host = regmap.map_gpr(raw & 0x1F, true)?;
            body.push((raw & !0x001F_03FF) | (rm_host << 16) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // AND / ORR / EOR / ANDS shifted register (incl. inverted operand).
        if raw & 0x1F00_0000 == 0x0A00_0000 {
            let rn_host = regmap.map_gpr((raw >> 5) & 0x1F, true)?;
            let rm_host = regmap.map_gpr((raw >> 16) & 0x1F, true)?;
            let rd_host = regmap.map_gpr(raw & 0x1F, true)?;
            body.push((raw & !0x001F_03FF) | (rm_host << 16) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        return None;
    }

    let guest_len = raw_words.len() as u32;
    let self_loop = matches!(
        tail,
        BranchTail::Uncond { target, link: false }
            | BranchTail::Cond { target, .. }
            | BranchTail::Cbz { target, .. }
            if target == start_pc
    );
    let clears_reservation_on_exit = !matches!(tail, BranchTail::None);

    let mut words: Vec<u32> = Vec::with_capacity(body.len() + 48);
    // Prologue: save FP/LR + X19..X28 (96 bytes), pin ctx/budget/exec, load NZCV & mapped GPRs.
    words.push(enc_stp_pre(29, 30, -96));
    words.push(enc_stp_off(19, 20, 16));
    words.push(enc_stp_off(21, 22, 32));
    words.push(enc_stp_off(23, 24, 48));
    words.push(enc_stp_off(25, 26, 64));
    words.push(enc_stp_off(27, 28, 80));
    words.push(enc_mov_reg(HOST_CTX, 0));
    words.push(enc_mov_reg(HOST_BUDGET, 1));
    words.push(enc_mov_reg(HOST_EXEC, 31)); // X21 = 0
    words.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PSTATE));
    words.push(0xD51B_4200 | HOST_TMP0); // MSR NZCV, X9
    for (idx, guest) in regmap.mapped_guests.iter().copied().enumerate() {
        words.push(enc_ldr_x_imm(HOST_REG_SLOTS[idx], HOST_CTX, guest * 8));
    }

    // Loop header: check remaining_budget >= guest_len.
    let loop_hdr_idx = words.len();
    words.push(enc_cmp_imm(HOST_BUDGET, guest_len));
    let budget_branch_idx = words.len();
    words.push(0); // placeholder B.LT budget_exit

    // Note: CMP above clobbered NZCV! Reload NZCV on loop header before body when block reads flags.
    let reads_nzcv = matches!(tail, BranchTail::Cond { .. });
    if reads_nzcv {
        // Save guest NZCV only? No, simpler: CMP overwrites NZCV — keep guest NZCV in X9 on entry!
        // Instead of touching X9 every loop, just do `MRS X9, NZCV` BEFORE `CMP` and restore after `B.LT`!
        let cmp_idx = loop_hdr_idx;
        words.insert(cmp_idx, 0xD53B_4200 | HOST_TMP0); // MRS X9, NZCV
        words.push(0xD51B_4200 | HOST_TMP0); // MSR NZCV, X9 (restore before body)
    }
    let adjusted_budget_branch_idx = if reads_nzcv {
        budget_branch_idx + 1
    } else {
        budget_branch_idx
    };

    words.extend_from_slice(&body);
    words.push(enc_sub_imm(HOST_BUDGET, HOST_BUDGET, guest_len));
    words.push(enc_add_imm(HOST_EXEC, HOST_EXEC, guest_len));

    match tail {
        BranchTail::None => {
            emit_mov_u64(&mut words, HOST_TMP0, fallthrough_pc);
            words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
            emit_epilogue(&mut words, &regmap);
        }
        BranchTail::Uncond { target, .. } => {
            if self_loop {
                // Loop back to header while budget remains.
                let back_idx = words.len();
                words.push(0);
                patch_b(&mut words, back_idx, loop_hdr_idx);
            } else {
                emit_mov_u64(&mut words, HOST_TMP0, target);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                emit_epilogue(&mut words, &regmap);
            }
        }
        BranchTail::Cond { cond, target } => {
            if self_loop {
                let back_idx = words.len();
                words.push(0);
                patch_b_cond(&mut words, back_idx, loop_hdr_idx, cond);
                emit_mov_u64(&mut words, HOST_TMP0, fallthrough_pc);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                emit_epilogue(&mut words, &regmap);
            } else {
                let taken_idx = words.len();
                words.push(0);
                emit_mov_u64(&mut words, HOST_TMP0, fallthrough_pc);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                let skip_taken_idx = words.len();
                words.push(0);
                let taken_label = words.len();
                patch_b_cond(&mut words, taken_idx, taken_label, cond);
                emit_mov_u64(&mut words, HOST_TMP0, target);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                let epilogue_label = words.len();
                patch_b(&mut words, skip_taken_idx, epilogue_label);
                emit_epilogue(&mut words, &regmap);
            }
        }
        BranchTail::Cbz { rt, target, nonzero, is_64 } => {
            if self_loop {
                let back_idx = words.len();
                words.push(0);
                patch_cbz(&mut words, back_idx, loop_hdr_idx, rt, nonzero, is_64);
                emit_mov_u64(&mut words, HOST_TMP0, fallthrough_pc);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                emit_epilogue(&mut words, &regmap);
            } else {
                let taken_idx = words.len();
                words.push(0);
                emit_mov_u64(&mut words, HOST_TMP0, fallthrough_pc);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                let skip_taken_idx = words.len();
                words.push(0);
                let taken_label = words.len();
                patch_cbz(&mut words, taken_idx, taken_label, rt, nonzero, is_64);
                emit_mov_u64(&mut words, HOST_TMP0, target);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                let epilogue_label = words.len();
                patch_b(&mut words, skip_taken_idx, epilogue_label);
                emit_epilogue(&mut words, &regmap);
            }
        }
    }

    // Budget-exhausted exit label (only reached when remaining_budget < guest_len).
    let budget_exit_label = words.len();
    patch_b_cond(&mut words, adjusted_budget_branch_idx, budget_exit_label, 11); // LT (signed)
    if reads_nzcv {
        // Restore guest NZCV captured before CMP in X9!
        words.push(0xD51B_4200 | HOST_TMP0);
    }
    emit_mov_u64(&mut words, HOST_TMP0, start_pc);
    words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
    emit_epilogue(&mut words, &regmap);

    if words.len() > MAX_JIT_WORDS {
        return None;
    }

    Some(CompiledArm64Block {
        start_pc,
        guest_inst_count: guest_len,
        self_loop,
        clears_reservation_on_exit,
        words,
    })
}

/// Native ARM64 W^X executable code slab (`mmap(RW)` -> `mprotect(RX)` -> icache sync).
///
/// On non-AArch64 hosts, `JitExecSlab::new()` returns `None` cleanly so all
/// execution stays on `A64BlockCache` without unsafe stubs or fake claims.
#[cfg(all(unix, target_arch = "aarch64"))]
pub struct JitExecSlab {
    ptr: *mut core::ffi::c_void,
    capacity: usize,
    offset: usize,
}

#[cfg(all(unix, target_arch = "aarch64"))]
unsafe impl Send for JitExecSlab {}

#[cfg(all(unix, target_arch = "aarch64"))]
impl JitExecSlab {
    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const PROT_EXEC: i32 = 4;
    const MAP_PRIVATE: i32 = 0x02;
    const MAP_ANONYMOUS: i32 = 0x20;

    pub fn new(capacity: usize) -> Option<Self> {
        extern "C" {
            fn mmap(
                addr: *mut core::ffi::c_void,
                length: usize,
                prot: i32,
                flags: i32,
                fd: i32,
                offset: isize,
            ) -> *mut core::ffi::c_void;
        }
        let size = (capacity.max(4096) + 4095) & !4095;
        let ptr = unsafe {
            mmap(
                core::ptr::null_mut(),
                size,
                Self::PROT_READ | Self::PROT_WRITE,
                Self::MAP_PRIVATE | Self::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == (!0usize as *mut core::ffi::c_void) || ptr.is_null() {
            return None;
        }
        Some(Self { ptr, capacity: size, offset: 0 })
    }

    /// Emit compiled ARM64 words into the slab with strict W^X transitions.
    pub fn install(
        &mut self,
        words: &[u32],
    ) -> Option<extern "C" fn(*mut JitContext, u64) -> u64> {
        extern "C" {
            fn mprotect(addr: *mut core::ffi::c_void, len: usize, prot: i32) -> i32;
        }
        let byte_len = words.len().checked_mul(4)?;
        let aligned_off = (self.offset + 15) & !15;
        if aligned_off.checked_add(byte_len)? > self.capacity {
            return None;
        }
        unsafe {
            // Transition slab RW for emission (never RWX).
            if mprotect(self.ptr, self.capacity, Self::PROT_READ | Self::PROT_WRITE) != 0 {
                return None;
            }
            let dst = (self.ptr as *mut u8).add(aligned_off);
            let dst_words = dst as *mut u32;
            for (i, &w) in words.iter().enumerate() {
                dst_words.add(i).write(w);
            }
            // Transition back to RX strictly before cache sync / execution.
            if mprotect(self.ptr, self.capacity, Self::PROT_READ | Self::PROT_EXEC) != 0 {
                return None;
            }
            clear_icache_aarch64(dst as usize, byte_len);
            self.offset = aligned_off + byte_len;
            Some(core::mem::transmute::<
                *mut u8,
                extern "C" fn(*mut JitContext, u64) -> u64,
            >(dst))
        }
    }

    pub fn reset(&mut self) {
        self.offset = 0;
    }
}

#[cfg(all(unix, target_arch = "aarch64"))]
impl Drop for JitExecSlab {
    fn drop(&mut self) {
        extern "C" {
            fn munmap(addr: *mut core::ffi::c_void, length: usize) -> i32;
        }
        unsafe {
            let _ = munmap(self.ptr, self.capacity);
        }
    }
}

#[cfg(all(unix, target_arch = "aarch64"))]
unsafe fn clear_icache_aarch64(start: usize, len: usize) {
    if len == 0 {
        return;
    }
    let end = start.saturating_add(len);
    let ctr: u64;
    core::arch::asm!("mrs {ctr}, ctr_el0", ctr = out(reg) ctr, options(nomem, nostack, preserves_flags));
    let dline = 4usize << ((ctr >> 16) & 0xF);
    let iline = 4usize << (ctr & 0xF);
    let mut addr = start & !(dline - 1);
    while addr < end {
        core::arch::asm!("dc cvau, {a}", a = in(reg) addr, options(nostack, preserves_flags));
        addr += dline;
    }
    core::arch::asm!("dsb ish", options(nostack, preserves_flags));
    let mut addr = start & !(iline - 1);
    while addr < end {
        core::arch::asm!("ic ivau, {a}", a = in(reg) addr, options(nostack, preserves_flags));
        addr += iline;
    }
    core::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
}

#[cfg(not(all(unix, target_arch = "aarch64")))]
pub struct JitExecSlab;

#[cfg(not(all(unix, target_arch = "aarch64")))]
impl JitExecSlab {
    pub fn new(_capacity: usize) -> Option<Self> {
        None
    }

    pub fn install(
        &mut self,
        _words: &[u32],
    ) -> Option<extern "C" fn(*mut JitContext, u64) -> u64> {
        None
    }

    pub fn reset(&mut self) {}
}

pub const fn abi_self_check() -> bool {
    core::mem::size_of::<JitContext>() == 35 * 8
        && CTX_OFF_SP == 0x0F8
        && CTX_OFF_PC == 0x100
        && CTX_OFF_PSTATE == 0x108
        && CTX_OFF_EXECUTED == 0x110
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a64_cpu::{A64Cpu, CpuExit};
    use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

    #[test]
    fn self_hosting_oracle_executes_compiled_self_loop_block() {
        // Guest hot loop at 0x10000:
        //   ADD  X0, X0, #3   (0x9100_0C00)
        //   SUBS X1, X1, #1   (0xF100_0421)
        //   B.NE -8           (0x54FF_FFC1)
        let guest_words: [u32; 3] = [0x9100_0C00, 0xF100_0421, 0x54FF_FFC1];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).expect("must compile");
        assert!(compiled.self_loop);
        assert_eq!(compiled.guest_inst_count, 3);
        assert!(compiled.clears_reservation_on_exit);

        // Execute the emitted native ARM64 machine code directly inside A64Cpu!
        let mut mem = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let jit_base = 0x20_000u64;
        let ctx_addr = 0x30_000u64;
        let stack_top = 0x40_800u64;
        let jit_bytes: Vec<u8> = compiled.words.iter().flat_map(|w| w.to_le_bytes()).collect();
        mem.map(jit_base, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&jit_bytes))
            .unwrap();
        mem.map(ctx_addr, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        mem.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();

        // Initialize JitContext in guest memory: x[0]=0, x[1]=100, pc=0x10000.
        mem.write(ctx_addr + 8, &100u64.to_le_bytes()).unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_PC), &0x10_000u64.to_le_bytes())
            .unwrap();

        let mut cpu = A64Cpu::new(jit_base, stack_top);
        cpu.state.x[0] = ctx_addr; // arg0: *mut JitContext
        cpu.state.x[1] = 1000; // arg1: remaining instruction budget
        cpu.state.x[30] = 0x10_000; // sentinel return address -> HLT page
        let ret_hlt = 0xD440_0000u32.to_le_bytes();
        mem.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&ret_hlt))
            .unwrap();

        let exit = cpu.run_slice(&mut mem, 20_000);
        assert_eq!(exit, CpuExit::Halted);

        let read_u64 = |m: &GuestMemory, addr: u64| {
            let mut b = [0u8; 8];
            m.read(addr, &mut b).unwrap();
            u64::from_le_bytes(b)
        };
        assert_eq!(cpu.state.x[0], 300); // return value: executed guest ops
        assert_eq!(read_u64(&mem, ctx_addr), 300); // ctx.x[0]
        assert_eq!(read_u64(&mem, ctx_addr + 8), 0); // ctx.x[1]
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PC)), 0x10_00C); // fallthrough
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_EXECUTED)), 300);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PSTATE)), 0x6000_0000); // Z=1, C=1
    }

    #[test]
    fn self_hosting_oracle_stops_cleanly_on_budget_boundary() {
        let guest_words: [u32; 3] = [0x9100_0C00, 0xF100_0421, 0x54FF_FFC1];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).unwrap();
        let mut mem = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let jit_base = 0x20_000u64;
        let ctx_addr = 0x30_000u64;
        let jit_bytes: Vec<u8> = compiled.words.iter().flat_map(|w| w.to_le_bytes()).collect();
        mem.map(jit_base, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&jit_bytes)).unwrap();
        mem.map(ctx_addr, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        mem.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        mem.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&0xD440_0000u32.to_le_bytes()))
            .unwrap();
        mem.write(ctx_addr + 8, &100u64.to_le_bytes()).unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_PC), &0x10_000u64.to_le_bytes()).unwrap();

        let mut cpu = A64Cpu::new(jit_base, 0x40_800);
        cpu.state.x[0] = ctx_addr;
        cpu.state.x[1] = 10; // allows 3 full iterations (9 ops), leaves budget 1 < 3
        cpu.state.x[30] = 0x10_000;
        assert_eq!(cpu.run_slice(&mut mem, 2000), CpuExit::Halted);

        let read_u64 = |m: &GuestMemory, addr: u64| {
            let mut b = [0u8; 8];
            m.read(addr, &mut b).unwrap();
            u64::from_le_bytes(b)
        };
        assert_eq!(cpu.state.x[0], 9);
        assert_eq!(read_u64(&mem, ctx_addr), 9); // 3 * 3
        assert_eq!(read_u64(&mem, ctx_addr + 8), 97);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PC)), 0x10_000);
    }

    #[test]
    fn rejects_blocks_with_sp_or_memory_ops() {
        assert!(compile_block_to_arm64(0x10_000, &[0x9100_43FF]).is_none()); // ADD SP, SP, #16
        assert!(compile_block_to_arm64(0x10_000, &[0xF940_0000]).is_none()); // LDR X0, [X0]
    }
}
