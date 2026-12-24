//! Pure-Rust ARM64 native JIT emitter and W^X executable slab for hot basic blocks.
//!
//! Zero C++/Dynarmic dependency and zero external crates. Targets Snapdragon 7s
//! Gen 3 (Nothing Phone 3a / A059, Android 17 / API 37, arm64-v8a) with strict
//! W^X memory protection (`mmap(RW)` -> emit -> `mprotect(RX)` -> `dc cvau` /
//! `ic ivau` / `dsb ish` / `isb`). If the OS refuses executable mapping, the slab
//! cleanly returns `None` and execution remains on `A64BlockCache` fast-op
//! dispatch.
//!
//! Step 7e extends the JIT with:
//! - Guest `SP` mapping in a dedicated callee-saved register slot (never touches host `SP`)
//! - Memory `LDR`/`STR` (B/H/W/X unsigned-imm) and `LDP`/`STP` (W/X signed/pre/post)
//!   via `JitContext` C-ABI trampolines with transactional fault exit & SMC detection
//! - Indirect branches (`BR`/`BLR`/`RET`) with 4-byte PC alignment checking
//! - Extended ALU (`MADD`/`MSUB`/`MUL`, `CSEL`/`CSINC`/`CSINV`/`CSNEG`, `SBFM`/`BFM`/`UBFM`)
//!
//! On non-AArch64 hosts, `compile_block_to_arm64` emits exact ARM64 machine code
//! executed and verified end-to-end using `A64Cpu` as a self-hosting oracle.

use crate::a64_cpu::sign_extend;
use crate::guest_memory::GuestMemory;

/// Maximum native ARM64 words emitted per compiled block.
pub const MAX_JIT_WORDS: usize = 512;
/// Maximum W^X slab capacity (1 MiB, keeps memory minimal on Nothing Phone 3a).
pub const JIT_SLAB_BYTES: usize = 1024 * 1024;
/// Maximum distinct guest registers (`X0..=X30` and `SP`) mapped into `X22..=X28`.
pub const MAX_MAPPED_REGS: usize = 7;

const HOST_CTX: u32 = 19; // X19 = &mut JitContext
const HOST_BUDGET: u32 = 20; // X20 = remaining instruction budget
const HOST_EXEC: u32 = 21; // X21 = executed instructions counter
const HOST_TMP0: u32 = 9; // X9  = scratch
const HOST_TMP1: u32 = 10; // X10 = scratch
const HOST_TMP2: u32 = 11; // X11 = scratch
const HOST_REG_SLOTS: [u32; MAX_MAPPED_REGS] = [22, 23, 24, 25, 26, 27, 28];

const SP_KEY: u32 = 31;
const FRAME_BYTES: i32 = 128;
const SCRATCH_BUF_OFF: u32 = 96; // 16-byte aligned buffer for memory helpers
const SAVED_NZCV_OFF: u32 = 112; // saves guest NZCV across BLR helper calls

pub const CTX_OFF_SP: u32 = 31 * 8; // 0x0F8
pub const CTX_OFF_PC: u32 = 32 * 8; // 0x100
pub const CTX_OFF_PSTATE: u32 = 33 * 8; // 0x108
pub const CTX_OFF_EXECUTED: u32 = 34 * 8; // 0x110
pub const CTX_OFF_EXIT_REASON: u32 = 35 * 8; // 0x118
pub const CTX_OFF_MEM_PTR: u32 = 36 * 8; // 0x120
pub const CTX_OFF_MEM_READ_FN: u32 = 37 * 8; // 0x128
pub const CTX_OFF_MEM_WRITE_FN: u32 = 38 * 8; // 0x130

pub const JIT_EXIT_OK: u64 = 0;
pub const JIT_EXIT_MEMORY_FAULT: u64 = 1;
pub const JIT_EXIT_MISALIGNED_PC: u64 = 2;
pub const JIT_EXIT_SMC_WRITE: u64 = 3;

/// Fixed C-ABI register & trampoline context exchanged between Rust and JIT code.
#[repr(C)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JitContext {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: u64,
    pub executed: u64,
    pub exit_reason: u64,
    pub mem_ptr: u64,
    pub mem_read_fn: u64,
    pub mem_write_fn: u64,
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

/// Checked C-ABI read trampoline invoked by JIT-compiled `LDR`/`LDP`.
/// Returns `0` on success, `1` on `MemoryError` (caller exits cleanly to interpreter).
pub extern "C" fn jit_mem_read(
    mem_ptr: *mut core::ffi::c_void,
    addr: u64,
    dst_ptr: *mut u8,
    size: u64,
) -> u32 {
    if mem_ptr.is_null()
        || dst_ptr.is_null()
        || !matches!(size, 1 | 2 | 4 | 8 | 16)
    {
        return 1;
    }
    let memory = unsafe { &*(mem_ptr as *const GuestMemory) };
    let dst = unsafe { core::slice::from_raw_parts_mut(dst_ptr, size as usize) };
    u32::from(memory.read(addr, dst).is_err())
}

/// Checked C-ABI write trampoline invoked by JIT-compiled `STR`/`STP`.
/// Returns `0` on success, `1` on `MemoryError`, or `2` if the write overlapped
/// the currently executing block `[block_start, block_end)` (SMC exit).
pub extern "C" fn jit_mem_write(
    mem_ptr: *mut core::ffi::c_void,
    addr: u64,
    src_ptr: *const u8,
    size: u64,
    block_start: u64,
    block_end: u64,
) -> u32 {
    if mem_ptr.is_null()
        || src_ptr.is_null()
        || !matches!(size, 1 | 2 | 4 | 8 | 16)
    {
        return 1;
    }
    let memory = unsafe { &mut *(mem_ptr as *mut GuestMemory) };
    let src = unsafe { core::slice::from_raw_parts(src_ptr, size as usize) };
    if memory.write(addr, src).is_err() {
        return 1;
    }
    let end = addr.saturating_add(size);
    if addr < block_end && end > block_start { 2 } else { 0 }
}

/// Maps up to 7 distinct guest registers (`0..=30` and `31=SP`) into `X22..=X28`.
#[derive(Default)]
struct RegMap {
    guest_to_host: [Option<u32>; 32],
    mapped_guests: Vec<u32>,
}

impl RegMap {
    fn alloc_key(&mut self, key: u32) -> Option<u32> {
        if key > 31 {
            return None;
        }
        if let Some(host) = self.guest_to_host[key as usize] {
            return Some(host);
        }
        let slot_idx = self.mapped_guests.len();
        if slot_idx >= MAX_MAPPED_REGS {
            return None;
        }
        let host = HOST_REG_SLOTS[slot_idx];
        self.guest_to_host[key as usize] = Some(host);
        self.mapped_guests.push(key);
        Some(host)
    }

    fn map_gpr_xzr(&mut self, guest: u32) -> Option<u32> {
        if guest == 31 {
            Some(31)
        } else {
            self.alloc_key(guest)
        }
    }

    fn map_gpr_or_sp(&mut self, guest: u32) -> Option<u32> {
        self.alloc_key(if guest == 31 { SP_KEY } else { guest })
    }
}

#[derive(Clone, Copy, Debug)]
enum BranchTail {
    None,
    Uncond { target: u64 },
    Cond { cond: u32, target: u64 },
    Cbz { rt: u32, target: u64, nonzero: bool, is_64: bool },
    Indirect { rn_host: u32, pc: u64, next_pc: u64, link: bool, idx: u32 },
}

#[derive(Clone, Copy, Debug)]
struct PendingExit {
    branch_idx: usize,
    cond: Option<u32>,     // None = B, Some(c) = B.cond (ignored if cbnz_reg is Some)
    cbnz_reg: Option<u32>, // Some(r) = CBNZ r, target (preserves NZCV)
    exit_pc: u64,
    extra_exec: u32,
    reason: u64,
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
fn enc_ldr_w_imm(rt: u32, rn: u32, byte_off: u32) -> u32 {
    0xB940_0000 | ((byte_off / 4) << 10) | (rn << 5) | rt
}

#[inline]
fn enc_str_w_imm(rt: u32, rn: u32, byte_off: u32) -> u32 {
    0xB900_0000 | ((byte_off / 4) << 10) | (rn << 5) | rt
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

#[inline]
fn enc_blr(rn: u32) -> u32 {
    0xD63F_0000 | (rn << 5)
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
        let off = if guest == SP_KEY { CTX_OFF_SP } else { guest * 8 };
        words.push(enc_str_x_imm(HOST_REG_SLOTS[idx], HOST_CTX, off));
    }
    emit_store_pstate(words);
    words.push(enc_str_x_imm(HOST_EXEC, HOST_CTX, CTX_OFF_EXECUTED));
    words.push(enc_mov_reg(0, HOST_EXEC));
    words.push(enc_ldp_off(27, 28, 80));
    words.push(enc_ldp_off(25, 26, 64));
    words.push(enc_ldp_off(23, 24, 48));
    words.push(enc_ldp_off(21, 22, 32));
    words.push(enc_ldp_off(19, 20, 16));
    words.push(enc_ldp_post(29, 30, FRAME_BYTES));
    words.push(0xD65F_03C0); // RET
}

fn emit_save_nzcv_stack(words: &mut Vec<u32>) {
    words.push(0xD53B_4200 | HOST_TMP0); // MRS X9, NZCV
    words.push(enc_str_x_imm(HOST_TMP0, 31, SAVED_NZCV_OFF));
}

fn emit_restore_nzcv_stack(words: &mut Vec<u32>) {
    words.push(enc_ldr_x_imm(HOST_TMP0, 31, SAVED_NZCV_OFF));
    words.push(0xD51B_4200 | HOST_TMP0); // MSR NZCV, X9
}

fn emit_addr_with_signed_off(words: &mut Vec<u32>, dst: u32, rn_host: u32, offset: i64) {
    if offset == 0 {
        words.push(enc_mov_reg(dst, rn_host));
    } else if offset > 0 && offset <= 0xFFF {
        words.push(enc_add_imm(dst, rn_host, offset as u32));
    } else if offset < 0 && (-offset) <= 0xFFF {
        words.push(enc_sub_imm(dst, rn_host, (-offset) as u32));
    } else {
        emit_mov_u64(words, HOST_TMP2, offset as u64);
        words.push(0x8B00_0000 | (HOST_TMP2 << 16) | (rn_host << 5) | dst); // ADD dst, rn, X11
    }
}

/// Attempt to compile a hot guest ARM64 basic block into native ARM64 machine code.
///
/// Supported straight-line guest ops:
/// - `NOP`, `MOVZ`/`MOVN`/`MOVK`, `ADR`/`ADRP`
/// - `ADD`/`SUB`/`ADDS`/`SUBS` imm (including guest `SP`!) and shifted reg
/// - `AND`/`ORR`/`EOR`/`ANDS` shifted reg (incl. inverted operand)
/// - `MADD`/`MSUB`/`MUL`, `CSEL`/`CSINC`/`CSINV`/`CSNEG`, `SBFM`/`BFM`/`UBFM`
/// - `LDR`/`STR` (B/H/W/X unsigned-imm) and `LDP`/`STP` (W/X signed/pre/post)
///   via `JitContext` trampolines (transactional fault & SMC exits)
/// - `B`/`BL`/`B.cond`/`CBZ`/`CBNZ` (incl. budget-bounded self-loops) and `BR`/`BLR`/`RET`
pub fn compile_block_to_arm64(start_pc: u64, raw_words: &[u32]) -> Option<CompiledArm64Block> {
    if raw_words.is_empty() || raw_words.len() > 64 {
        return None;
    }

    let block_end = start_pc.checked_add((raw_words.len() as u64) * 4)?;
    let mut regmap = RegMap::default();
    let mut body: Vec<u32> = Vec::with_capacity(raw_words.len() * 2 + 8);
    let mut tail = BranchTail::None;
    let mut fallthrough_pc = start_pc;
    let mut pending_exits: Vec<PendingExit> = Vec::new();
    let mut body_has_mem = false;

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
            if (raw & 0x8000_0000) != 0 {
                let lr = regmap.alloc_key(30)?;
                emit_mov_u64(&mut body, lr, next_pc);
            }
            tail = BranchTail::Uncond { target };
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
            let rt_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            tail = BranchTail::Cbz {
                rt: rt_host,
                target,
                nonzero: (raw & (1 << 24)) != 0,
                is_64: (raw >> 31) != 0,
            };
            fallthrough_pc = next_pc;
            break;
        }
        // BR / BLR / RET
        let reg_br = raw & 0xFFFF_FC1F;
        if reg_br == 0xD61F_0000 || reg_br == 0xD63F_0000 || reg_br == 0xD65F_0000 {
            if !is_last {
                return None;
            }
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let link = reg_br == 0xD63F_0000;
            if link {
                let _ = regmap.alloc_key(30)?;
            }
            tail = BranchTail::Indirect { rn_host, pc, next_pc, link, idx: idx as u32 };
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
                let rd_host = regmap.alloc_key(rd)?;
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
            let rd_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            body.push((raw & !0x1F) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // ADD / SUB immediate (guest SP supported via dedicated SP_KEY slot).
        if raw & 0x1F00_0000 == 0x1100_0000 {
            let set_flags = (raw & (1 << 29)) != 0;
            let rn_host = regmap.map_gpr_or_sp((raw >> 5) & 0x1F)?;
            let rd_host = if set_flags {
                regmap.map_gpr_xzr(raw & 0x1F)?
            } else {
                regmap.map_gpr_or_sp(raw & 0x1F)?
            };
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
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let rm_host = regmap.map_gpr_xzr((raw >> 16) & 0x1F)?;
            let rd_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            body.push((raw & !0x001F_03FF) | (rm_host << 16) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // AND / ORR / EOR / ANDS shifted register.
        if raw & 0x1F00_0000 == 0x0A00_0000 {
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let rm_host = regmap.map_gpr_xzr((raw >> 16) & 0x1F)?;
            let rd_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            body.push((raw & !0x001F_03FF) | (rm_host << 16) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // MADD / MSUB / MUL.
        if raw & 0x7FE0_0000 == 0x1B00_0000 {
            let rm_host = regmap.map_gpr_xzr((raw >> 16) & 0x1F)?;
            let ra_host = regmap.map_gpr_xzr((raw >> 10) & 0x1F)?;
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let rd_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            body.push(
                (raw & !0x001F_7FFF)
                    | (rm_host << 16)
                    | (ra_host << 10)
                    | (rn_host << 5)
                    | rd_host,
            );
            fallthrough_pc = next_pc;
            continue;
        }
        // CSEL / CSINC / CSINV / CSNEG.
        if raw & 0x1FE0_0000 == 0x1A80_0000 && (raw & (1 << 11)) == 0 {
            let rm_host = regmap.map_gpr_xzr((raw >> 16) & 0x1F)?;
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let rd_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            body.push((raw & !0x001F_03FF) | (rm_host << 16) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // SBFM / BFM / UBFM (covers LSL/LSR/ASR/UXT*/SXT* aliases).
        if raw & 0x1F80_0000 == 0x1300_0000 {
            let is_64 = (raw >> 31) != 0;
            let n = (raw >> 22) & 1;
            let immr = (raw >> 16) & 0x3F;
            let imms = (raw >> 10) & 0x3F;
            if (is_64 && n != 1) || (!is_64 && (n != 0 || immr >= 32 || imms >= 32)) {
                return None;
            }
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let rd_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            body.push((raw & !0x03FF) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // Unsigned-immediate LDR / STR (B/H/W/X zero-extended).
        if raw & 0x3B00_0000 == 0x3900_0000 && (raw & (1 << 26)) == 0 {
            let opc = (raw >> 22) & 3;
            if opc == 0 || opc == 1 {
                body_has_mem = true;
                let is_load = opc == 1;
                let size_log2 = (raw >> 30) & 3;
                let size = 1u64 << size_log2;
                let offset = i64::from((raw >> 10) & 0xFFF) * (size as i64);
                let rn_host = regmap.map_gpr_or_sp((raw >> 5) & 0x1F)?;
                let rt_host = regmap.map_gpr_xzr(raw & 0x1F)?;
                emit_save_nzcv_stack(&mut body);
                if is_load {
                    body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
                    emit_addr_with_signed_off(&mut body, 1, rn_host, offset);
                    body.push(enc_str_x_imm(31, 31, SCRATCH_BUF_OFF)); // zero-init buffer
                    body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
                    emit_mov_u64(&mut body, 3, size);
                    body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_READ_FN));
                    body.push(enc_blr(HOST_TMP0));
                    let fail_idx = body.len();
                    body.push(0); // placeholder B.NE memory_fault
                    pending_exits.push(PendingExit {
                        branch_idx: fail_idx,
                        cond: Some(1), // NE
                        cbnz_reg: None,
                        exit_pc: pc,
                        extra_exec: idx as u32,
                        reason: JIT_EXIT_MEMORY_FAULT,
                    });
                    if rt_host != 31 {
                        body.push(enc_ldr_x_imm(rt_host, 31, SCRATCH_BUF_OFF));
                    }
                    emit_restore_nzcv_stack(&mut body);
                } else {
                    body.push(enc_str_x_imm(rt_host, 31, SCRATCH_BUF_OFF));
                    body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
                    emit_addr_with_signed_off(&mut body, 1, rn_host, offset);
                    body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
                    emit_mov_u64(&mut body, 3, size);
                    emit_mov_u64(&mut body, 4, start_pc);
                    emit_mov_u64(&mut body, 5, block_end);
                    body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_WRITE_FN));
                    body.push(enc_blr(HOST_TMP0));
                    // ret == 1 => memory fault (transactional at pc); ret == 2 => SMC exit (commit next_pc)
                    body.push(enc_cmp_imm(0, 1));
                    let fault_idx = body.len();
                    body.push(0);
                    pending_exits.push(PendingExit {
                        branch_idx: fault_idx,
                        cond: Some(0), // EQ 1
                        cbnz_reg: None,
                        exit_pc: pc,
                        extra_exec: idx as u32,
                        reason: JIT_EXIT_MEMORY_FAULT,
                    });
                    body.push(enc_cmp_imm(0, 2));
                    let smc_idx = body.len();
                    body.push(0);
                    pending_exits.push(PendingExit {
                        branch_idx: smc_idx,
                        cond: Some(0), // EQ 2
                        cbnz_reg: None,
                        exit_pc: next_pc,
                        extra_exec: (idx as u32) + 1,
                        reason: JIT_EXIT_SMC_WRITE,
                    });
                    emit_restore_nzcv_stack(&mut body);
                }
                fallthrough_pc = next_pc;
                continue;
            }
        }
        // LDP / STP W/X (opc=0 W, opc=2 X; mode=1 post, 2 signed-off, 3 pre).
        if raw & 0x3A00_0000 == 0x2800_0000 && (raw & (1 << 26)) == 0 {
            let opc = (raw >> 30) & 3;
            let mode = (raw >> 23) & 3;
            let is_load = (raw & (1 << 22)) != 0;
            if (opc == 0 || opc == 2) && mode != 0 {
                let rn = (raw >> 5) & 0x1F;
                let rt1 = raw & 0x1F;
                let rt2 = (raw >> 10) & 0x1F;
                let writeback = mode == 1 || mode == 3;
                if writeback && (rn == rt1 || rn == rt2) {
                    return None;
                }
                if is_load && rt1 == rt2 {
                    return None;
                }
                body_has_mem = true;
                let is_64 = opc == 2;
                let size = if is_64 { 8u32 } else { 4u32 };
                let offset = sign_extend(u64::from((raw >> 15) & 0x7F), 7)
                    .checked_mul(i64::from(size))?;
                let rn_host = regmap.map_gpr_or_sp(rn)?;
                let rt1_host = regmap.map_gpr_xzr(rt1)?;
                let rt2_host = regmap.map_gpr_xzr(rt2)?;
                let addr_off = if mode == 1 { 0 } else { offset };
                emit_save_nzcv_stack(&mut body);
                if is_load {
                    body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
                    emit_addr_with_signed_off(&mut body, 1, rn_host, addr_off);
                    body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
                    emit_mov_u64(&mut body, 3, u64::from(size * 2));
                    body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_READ_FN));
                    body.push(enc_blr(HOST_TMP0));
                    let fail_idx = body.len();
                    body.push(0);
                    pending_exits.push(PendingExit {
                        branch_idx: fail_idx,
                        cond: Some(1), // NE
                        cbnz_reg: None,
                        exit_pc: pc,
                        extra_exec: idx as u32,
                        reason: JIT_EXIT_MEMORY_FAULT,
                    });
                    if is_64 {
                        if rt1_host != 31 {
                            body.push(enc_ldr_x_imm(rt1_host, 31, SCRATCH_BUF_OFF));
                        }
                        if rt2_host != 31 {
                            body.push(enc_ldr_x_imm(rt2_host, 31, SCRATCH_BUF_OFF + 8));
                        }
                    } else {
                        if rt1_host != 31 {
                            body.push(enc_ldr_w_imm(rt1_host, 31, SCRATCH_BUF_OFF));
                        }
                        if rt2_host != 31 {
                            body.push(enc_ldr_w_imm(rt2_host, 31, SCRATCH_BUF_OFF + 4));
                        }
                    }
                    if writeback {
                        emit_addr_with_signed_off(&mut body, rn_host, rn_host, offset);
                    }
                    emit_restore_nzcv_stack(&mut body);
                } else {
                    if is_64 {
                        body.push(enc_str_x_imm(rt1_host, 31, SCRATCH_BUF_OFF));
                        body.push(enc_str_x_imm(rt2_host, 31, SCRATCH_BUF_OFF + 8));
                    } else {
                        body.push(enc_str_w_imm(rt1_host, 31, SCRATCH_BUF_OFF));
                        body.push(enc_str_w_imm(rt2_host, 31, SCRATCH_BUF_OFF + 4));
                    }
                    body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
                    emit_addr_with_signed_off(&mut body, 1, rn_host, addr_off);
                    body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
                    emit_mov_u64(&mut body, 3, u64::from(size * 2));
                    emit_mov_u64(&mut body, 4, start_pc);
                    emit_mov_u64(&mut body, 5, block_end);
                    body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_WRITE_FN));
                    body.push(enc_blr(HOST_TMP0));
                    body.push(enc_cmp_imm(0, 1));
                    let fault_idx = body.len();
                    body.push(0);
                    pending_exits.push(PendingExit {
                        branch_idx: fault_idx,
                        cond: Some(0), // EQ 1
                        cbnz_reg: None,
                        exit_pc: pc,
                        extra_exec: idx as u32,
                        reason: JIT_EXIT_MEMORY_FAULT,
                    });
                    if writeback {
                        emit_addr_with_signed_off(&mut body, rn_host, rn_host, offset);
                    }
                    body.push(enc_cmp_imm(0, 2));
                    let smc_idx = body.len();
                    body.push(0);
                    pending_exits.push(PendingExit {
                        branch_idx: smc_idx,
                        cond: Some(0), // EQ 2
                        cbnz_reg: None,
                        exit_pc: next_pc,
                        extra_exec: (idx as u32) + 1,
                        reason: JIT_EXIT_SMC_WRITE,
                    });
                    emit_restore_nzcv_stack(&mut body);
                }
                fallthrough_pc = next_pc;
                continue;
            }
        }
        return None;
    }

    let guest_len = raw_words.len() as u32;
    let self_loop = matches!(
        tail,
        BranchTail::Uncond { target }
            | BranchTail::Cond { target, .. }
            | BranchTail::Cbz { target, .. }
            if target == start_pc
    );
    let clears_reservation_on_exit = !matches!(tail, BranchTail::None);

    let mut words: Vec<u32> = Vec::with_capacity(body.len() + 64 + pending_exits.len() * 24);
    words.push(enc_stp_pre(29, 30, -FRAME_BYTES));
    words.push(enc_stp_off(19, 20, 16));
    words.push(enc_stp_off(21, 22, 32));
    words.push(enc_stp_off(23, 24, 48));
    words.push(enc_stp_off(25, 26, 64));
    words.push(enc_stp_off(27, 28, 80));
    words.push(enc_mov_reg(HOST_CTX, 0));
    words.push(enc_mov_reg(HOST_BUDGET, 1));
    words.push(enc_mov_reg(HOST_EXEC, 31));
    words.push(enc_str_x_imm(31, HOST_CTX, CTX_OFF_EXIT_REASON)); // default OK
    words.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PSTATE));
    words.push(0xD51B_4200 | HOST_TMP0); // MSR NZCV, X9
    for (idx, guest) in regmap.mapped_guests.iter().copied().enumerate() {
        let off = if guest == SP_KEY { CTX_OFF_SP } else { guest * 8 };
        words.push(enc_ldr_x_imm(HOST_REG_SLOTS[idx], HOST_CTX, off));
    }

    let loop_hdr_idx = words.len();
    let reads_nzcv = matches!(tail, BranchTail::Cond { .. }) || body_has_mem;
    if reads_nzcv {
        words.push(0xD53B_4200 | HOST_TMP0); // MRS X9, NZCV
    }
    words.push(enc_cmp_imm(HOST_BUDGET, guest_len));
    let budget_branch_idx = words.len();
    words.push(0); // placeholder B.LT budget_exit
    if reads_nzcv {
        words.push(0xD51B_4200 | HOST_TMP0); // MSR NZCV, X9
    }

    let body_base = words.len();
    words.extend_from_slice(&body);
    for ex in &mut pending_exits {
        ex.branch_idx += body_base;
    }

    match tail {
        BranchTail::None => {
            words.push(enc_sub_imm(HOST_BUDGET, HOST_BUDGET, guest_len));
            words.push(enc_add_imm(HOST_EXEC, HOST_EXEC, guest_len));
            emit_mov_u64(&mut words, HOST_TMP0, fallthrough_pc);
            words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
            emit_epilogue(&mut words, &regmap);
        }
        BranchTail::Uncond { target } => {
            words.push(enc_sub_imm(HOST_BUDGET, HOST_BUDGET, guest_len));
            words.push(enc_add_imm(HOST_EXEC, HOST_EXEC, guest_len));
            if self_loop {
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
            words.push(enc_sub_imm(HOST_BUDGET, HOST_BUDGET, guest_len));
            words.push(enc_add_imm(HOST_EXEC, HOST_EXEC, guest_len));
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
                let skip_idx = words.len();
                words.push(0);
                let taken_label = words.len();
                patch_b_cond(&mut words, taken_idx, taken_label, cond);
                emit_mov_u64(&mut words, HOST_TMP0, target);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                let epi = words.len();
                patch_b(&mut words, skip_idx, epi);
                emit_epilogue(&mut words, &regmap);
            }
        }
        BranchTail::Cbz { rt, target, nonzero, is_64 } => {
            words.push(enc_sub_imm(HOST_BUDGET, HOST_BUDGET, guest_len));
            words.push(enc_add_imm(HOST_EXEC, HOST_EXEC, guest_len));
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
                let skip_idx = words.len();
                words.push(0);
                let taken_label = words.len();
                patch_cbz(&mut words, taken_idx, taken_label, rt, nonzero, is_64);
                emit_mov_u64(&mut words, HOST_TMP0, target);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                let epi = words.len();
                patch_b(&mut words, skip_idx, epi);
                emit_epilogue(&mut words, &regmap);
            }
        }
        BranchTail::Indirect { rn_host, pc, next_pc, link, idx } => {
            // Check 4-byte alignment before mutating LR or advancing pc.
            words.push(enc_movz_x(HOST_TMP2, 3, 0));
            words.push(0x8A00_0000 | (HOST_TMP2 << 16) | (rn_host << 5) | HOST_TMP1); // AND X10, rn, #3
            let misalign_idx = words.len();
            words.push(0);
            pending_exits.push(PendingExit {
                branch_idx: misalign_idx,
                cond: None,
                cbnz_reg: Some(HOST_TMP1),
                exit_pc: pc,
                extra_exec: idx,
                reason: JIT_EXIT_MISALIGNED_PC,
            });
            words.push(enc_str_x_imm(rn_host, HOST_CTX, CTX_OFF_PC));
            if link {
                let lr_host = regmap.alloc_key(30)?;
                emit_mov_u64(&mut words, lr_host, next_pc);
            }
            words.push(enc_sub_imm(HOST_BUDGET, HOST_BUDGET, guest_len));
            words.push(enc_add_imm(HOST_EXEC, HOST_EXEC, guest_len));
            emit_epilogue(&mut words, &regmap);
        }
    }

    // Budget-exhausted exit label.
    let budget_exit_label = words.len();
    patch_b_cond(&mut words, budget_branch_idx, budget_exit_label, 11); // LT
    if reads_nzcv {
        words.push(0xD51B_4200 | HOST_TMP0);
    }
    emit_mov_u64(&mut words, HOST_TMP0, start_pc);
    words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
    emit_epilogue(&mut words, &regmap);

    // Emit dedicated fault / SMC / misaligned-PC exit stubs (restore NZCV saved on stack for mem exits).
    for ex in pending_exits {
        let label = words.len();
        if let Some(r) = ex.cbnz_reg {
            patch_cbz(&mut words, ex.branch_idx, label, r, true, true);
        } else {
            match ex.cond {
                Some(c) => patch_b_cond(&mut words, ex.branch_idx, label, c),
                None => patch_b(&mut words, ex.branch_idx, label),
            }
        }
        if ex.reason != JIT_EXIT_MISALIGNED_PC {
            emit_restore_nzcv_stack(&mut words);
        }
        if ex.extra_exec > 0 {
            words.push(enc_add_imm(HOST_EXEC, HOST_EXEC, ex.extra_exec));
        }
        emit_mov_u64(&mut words, HOST_TMP0, ex.exit_pc);
        words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
        emit_mov_u64(&mut words, HOST_TMP0, ex.reason);
        words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_EXIT_REASON));
        emit_epilogue(&mut words, &regmap);
    }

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
            if mprotect(self.ptr, self.capacity, Self::PROT_READ | Self::PROT_WRITE) != 0 {
                return None;
            }
            let dst = (self.ptr as *mut u8).add(aligned_off);
            let dst_words = dst as *mut u32;
            for (i, &w) in words.iter().enumerate() {
                dst_words.add(i).write(w);
            }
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
    core::mem::size_of::<JitContext>() == 39 * 8
        && CTX_OFF_SP == 0x0F8
        && CTX_OFF_PC == 0x100
        && CTX_OFF_PSTATE == 0x108
        && CTX_OFF_EXECUTED == 0x110
        && CTX_OFF_EXIT_REASON == 0x118
        && CTX_OFF_MEM_PTR == 0x120
        && CTX_OFF_MEM_READ_FN == 0x128
        && CTX_OFF_MEM_WRITE_FN == 0x130
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a64_cpu::{A64Cpu, CpuExit};
    use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

    fn read_u64(m: &GuestMemory, addr: u64) -> u64 {
        let mut b = [0u8; 8];
        m.read(addr, &mut b).unwrap();
        u64::from_le_bytes(b)
    }

    fn setup_oracle(words: &[u32], ctx_sp: u64, budget: u64) -> (GuestMemory, A64Cpu, u64) {
        let mut mem = GuestMemory::new((PAGE_SIZE * 6) as u64).unwrap();
        let jit_base = 0x20_000u64;
        let ctx_addr = 0x30_000u64;
        let stack_top = 0x40_800u64;
        let stub_base = 0x50_000u64;
        let jit_bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        mem.map(jit_base, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&jit_bytes))
            .unwrap();
        mem.map(ctx_addr, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        mem.map(0x40_000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        mem.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&0xD440_0000u32.to_le_bytes()))
            .unwrap();
        // Stub at 0x50000: read_fn -> loads 64-bit value from [X1] and stores to [X2], returns 0.
        // Stub at 0x50020: write_fn -> loads 64-bit value from [X2] and stores to [X1], returns 0.
        let mut stub_words = [0xD503_201Fu32; 16];
        stub_words[0] = 0xF940_0029; // LDR X9, [X1]
        stub_words[1] = 0xF900_0049; // STR X9, [X2]
        stub_words[2] = 0xAA1F_03E0; // MOV X0, XZR
        stub_words[3] = 0xD65F_03C0; // RET
        stub_words[8] = 0xF940_0049; // LDR X9, [X2]
        stub_words[9] = 0xF900_0029; // STR X9, [X1]
        stub_words[10] = 0xAA1F_03E0; // MOV X0, XZR
        stub_words[11] = 0xD65F_03C0; // RET
        let stub_bytes: Vec<u8> = stub_words.iter().flat_map(|w| w.to_le_bytes()).collect();
        mem.map(stub_base, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&stub_bytes))
            .unwrap();

        mem.write(ctx_addr + u64::from(CTX_OFF_SP), &ctx_sp.to_le_bytes())
            .unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_PC), &0x10_000u64.to_le_bytes())
            .unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_MEM_READ_FN), &stub_base.to_le_bytes())
            .unwrap();
        mem.write(
            ctx_addr + u64::from(CTX_OFF_MEM_WRITE_FN),
            &(stub_base + 0x20).to_le_bytes(),
        )
        .unwrap();

        let mut cpu = A64Cpu::new(jit_base, stack_top);
        cpu.state.x[0] = ctx_addr;
        cpu.state.x[1] = budget;
        cpu.state.x[30] = 0x10_000;
        (mem, cpu, ctx_addr)
    }

    #[test]
    fn self_hosting_oracle_executes_compiled_self_loop_block() {
        let guest_words: [u32; 3] = [0x9100_0C00, 0xF100_0421, 0x54FF_FFC1];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).expect("must compile");
        assert!(compiled.self_loop);
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 1000);
        mem.write(ctx_addr + 8, &100u64.to_le_bytes()).unwrap();
        assert_eq!(cpu.run_slice(&mut mem, 20_000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 300);
        assert_eq!(read_u64(&mem, ctx_addr), 300);
        assert_eq!(read_u64(&mem, ctx_addr + 8), 0);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PC)), 0x10_00C);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_EXECUTED)), 300);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PSTATE)), 0x6000_0000);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_EXIT_REASON)), JIT_EXIT_OK);
    }

    #[test]
    fn self_hosting_oracle_stops_cleanly_on_budget_boundary() {
        let guest_words: [u32; 3] = [0x9100_0C00, 0xF100_0421, 0x54FF_FFC1];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).unwrap();
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 10);
        mem.write(ctx_addr + 8, &100u64.to_le_bytes()).unwrap();
        assert_eq!(cpu.run_slice(&mut mem, 2000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 9);
        assert_eq!(read_u64(&mem, ctx_addr), 9);
        assert_eq!(read_u64(&mem, ctx_addr + 8), 97);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PC)), 0x10_000);
    }

    #[test]
    fn self_hosting_oracle_executes_sp_madd_csel_bfm_str_ldr_and_ret() {
        // Guest block:
        //   0x10000: SUB  SP, SP, #16        (0xD100_43FF)
        //   0x10004: MUL  X0, X1, X2         (0x9B02_7C20)  -> 6 * 7 = 42
        //   0x10008: STR  X0, [SP, #0]       (0xF900_03E0)
        //   0x1000C: LDR  X3, [SP, #0]       (0xF940_03E3)  -> 42
        //   0x10010: CSEL X3, X3, X1, EQ     (0x9A81_0063)  -> EQ=1 -> 42
        //   0x10014: LSL  X3, X3, #1         (0xD37F_F863)  -> UBFM X3, X3, #63, #62 = 84
        //   0x10018: ADD  SP, SP, #16        (0x9100_43FF)
        //   0x1001C: RET  X4                 (0xD65F_0080)  -> jump to 0x12_340
        let guest_words: [u32; 8] = [
            0xD100_43FF,
            0x9B02_7C20,
            0xF900_03E0,
            0xF940_03E3,
            0x9A81_0063,
            0xD37F_F863,
            0x9100_43FF,
            0xD65F_0080,
        ];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).expect("must compile");
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 100);
        mem.write(ctx_addr + 8, &6u64.to_le_bytes()).unwrap(); // X1
        mem.write(ctx_addr + 16, &7u64.to_le_bytes()).unwrap(); // X2
        mem.write(ctx_addr + 32, &0x12_340u64.to_le_bytes()).unwrap(); // X4 (RET target)
        mem.write(ctx_addr + u64::from(CTX_OFF_PSTATE), &0x4000_0000u64.to_le_bytes())
            .unwrap(); // Z=1 (EQ)

        assert_eq!(cpu.run_slice(&mut mem, 2000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 8);
        assert_eq!(read_u64(&mem, ctx_addr), 42); // X0
        assert_eq!(read_u64(&mem, ctx_addr + 24), 84); // X3
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_SP)), 0x40_400); // SP restored
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PC)), 0x12_340);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_EXIT_REASON)), JIT_EXIT_OK);
    }

    #[test]
    fn self_hosting_oracle_rejects_misaligned_ret() {
        let guest_words: [u32; 2] = [0x9100_0400, 0xD65F_0080]; // ADD X0,X0,#1; RET X4
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).unwrap();
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 10);
        mem.write(ctx_addr + 32, &0x12_342u64.to_le_bytes()).unwrap(); // misaligned!
        assert_eq!(cpu.run_slice(&mut mem, 2000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 1); // ADD completed, RET faulted
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PC)), 0x10_004);
        assert_eq!(
            read_u64(&mem, ctx_addr + u64::from(CTX_OFF_EXIT_REASON)),
            JIT_EXIT_MISALIGNED_PC
        );
    }
}
