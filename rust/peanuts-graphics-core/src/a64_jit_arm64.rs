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
pub const MAX_JIT_WORDS: usize = 2048;
/// Maximum W^X slab capacity (1 MiB, keeps memory minimal on Nothing Phone 3a).
pub const JIT_SLAB_BYTES: usize = 1024 * 1024;
/// Maximum distinct guest registers (`X0..=X30` and `SP`) mapped into `X22..=X28`.
pub const MAX_MAPPED_REGS: usize = 7;
/// Maximum distinct guest SIMD/FP registers (`V0..=V31`) mapped into `V16..=V23`.
pub const MAX_MAPPED_VREGS: usize = 8;
/// Direct-mapped software-TLB slots (64 * 32B = 2 KiB, fits in L1 cache on Snapdragon 7s Gen 3).
pub const JIT_TLB_ENTRIES: usize = 64;

const HOST_CTX: u32 = 19; // X19 = &mut JitContext
const HOST_BUDGET: u32 = 20; // X20 = remaining instruction budget
const HOST_EXEC: u32 = 21; // X21 = executed instructions counter
const HOST_TMP0: u32 = 9; // X9  = scratch
const HOST_TMP1: u32 = 10; // X10 = scratch
const HOST_TMP2: u32 = 11; // X11 = scratch
// X12 = software-TLB slot scratch (encoded directly in emit_tlb_fastpath)
const HOST_TLB_NZCV: u32 = 13; // X13 = saved NZCV across software-TLB check (fastpath only)
const HOST_REG_SLOTS: [u32; MAX_MAPPED_REGS] = [22, 23, 24, 25, 26, 27, 28];
const HOST_VEC_SLOTS: [u32; MAX_MAPPED_VREGS] = [16, 17, 18, 19, 20, 21, 22, 23];

const SP_KEY: u32 = 31;
const FRAME_BYTES: i32 = 160;
const SCRATCH_BUF_OFF: u32 = 96; // 32-byte, 16-byte-aligned buffer for mem/pair/atomic helpers
const SAVED_NZCV_OFF: u32 = 128; // saves guest NZCV across BLR helper calls
const SAVED_FPCR_OFF: u32 = 136; // saves host FPCR for AAPCS64 compliance
const SAVED_FPSR_OFF: u32 = 144; // saves host FPSR for AAPCS64 compliance

pub const CTX_OFF_SP: u32 = 31 * 8; // 0x0F8
pub const CTX_OFF_PC: u32 = 32 * 8; // 0x100
pub const CTX_OFF_PSTATE: u32 = 33 * 8; // 0x108
pub const CTX_OFF_EXECUTED: u32 = 34 * 8; // 0x110
pub const CTX_OFF_EXIT_REASON: u32 = 35 * 8; // 0x118
pub const CTX_OFF_MEM_PTR: u32 = 36 * 8; // 0x120
pub const CTX_OFF_MEM_READ_FN: u32 = 37 * 8; // 0x128
pub const CTX_OFF_MEM_WRITE_FN: u32 = 38 * 8; // 0x130
pub const CTX_OFF_MEM_ATOMIC_FN: u32 = 39 * 8; // 0x138
pub const CTX_OFF_V: u32 = 40 * 8; // 0x140 (16-byte aligned)
pub const CTX_OFF_FPCR: u32 = CTX_OFF_V + 32 * 16; // 0x340
pub const CTX_OFF_FPSR: u32 = CTX_OFF_FPCR + 4; // 0x344
pub const CTX_OFF_TLB_PTR: u32 = CTX_OFF_FPSR + 4; // 0x348
pub const CTX_OFF_TLB_DIRTY_MASK: u32 = CTX_OFF_TLB_PTR + 8; // 0x350

pub const JIT_EXIT_OK: u64 = 0;
pub const JIT_EXIT_MEMORY_FAULT: u64 = 1;
pub const JIT_EXIT_MISALIGNED_PC: u64 = 2;
pub const JIT_EXIT_SMC_WRITE: u64 = 3;

/// One 32-byte direct-mapped 4 KiB page entry for single-threaded JIT fastmem.
/// Cleared before returning `&mut GuestMemory` to callers so no pointer ever outlives its borrow.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitTlbEntry {
    pub read_page: u64,
    pub read_ptr: u64,
    pub write_page: u64,
    pub write_ptr: u64,
}

impl JitTlbEntry {
    pub const EMPTY: Self = Self {
        read_page: u64::MAX,
        read_ptr: 0,
        write_page: u64::MAX,
        write_ptr: 0,
    };
}

impl Default for JitTlbEntry {
    fn default() -> Self {
        Self::EMPTY
    }
}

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
    pub mem_atomic_fn: u64,
    pub v: [[u64; 2]; 32],
    pub fpcr: u32,
    pub fpsr: u32,
    /// Optional pointer to `[JitTlbEntry; JIT_TLB_ENTRIES]`; `0` disables fastmem.
    pub tlb_ptr: u64,
    /// Bit `i` set when a fastpath write modified `tlb[i].write_page`.
    pub tlb_dirty_mask: u64,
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
/// # Safety
/// The guest-memory pointer must reference a live `GuestMemory`; any raw input or output buffer pointer must be valid for the declared transfer size and must not alias mutable guest-memory state.
pub unsafe extern "C" fn jit_mem_read(
    mem_ptr: *mut core::ffi::c_void,
    addr: u64,
    dst_ptr: *mut u8,
    size: u64,
) -> u32 {
    if mem_ptr.is_null()
        || dst_ptr.is_null()
        || !matches!(size, 1 | 2 | 4 | 8 | 16 | 32)
    {
        return 1;
    }
    let memory = unsafe { &*(mem_ptr as *const GuestMemory) };
    let dst = unsafe { core::slice::from_raw_parts_mut(dst_ptr, size as usize) };
    u32::from(memory.read(addr, dst).is_err())
}

/// Checked C-ABI read trampoline that also populates the caller's software-TLB read slot
/// when the accessed 4 KiB page is uniquely owned, committed, and readable.
/// # Safety
/// The guest-memory pointer must reference a live `GuestMemory`, and every output buffer or TLB entry pointer must be valid for the full access performed by this trampoline.
pub unsafe extern "C" fn jit_mem_read_fill(
    mem_ptr: *mut core::ffi::c_void,
    addr: u64,
    dst_ptr: *mut u8,
    size: u64,
    tlb_ptr: *mut JitTlbEntry,
) -> u32 {
    let status = unsafe { jit_mem_read(mem_ptr, addr, dst_ptr, size) };
    if status == 0 && !tlb_ptr.is_null() {
        let page_base = addr & !0xFFF;
        let memory = unsafe { &mut *(mem_ptr as *mut GuestMemory) };
        if let Some(host_ptr) = memory.jit_page_ptr(page_base, false) {
            let slot = ((page_base >> 12) as usize) & (JIT_TLB_ENTRIES - 1);
            let entry = unsafe { &mut *tlb_ptr.add(slot) };
            entry.read_page = page_base;
            entry.read_ptr = host_ptr as usize as u64;
        }
    }
    status
}

/// Checked C-ABI write trampoline invoked by JIT-compiled `STR`/`STP`.
/// Returns `0` on success, `1` on `MemoryError`, or `2` if the write overlapped
/// the currently executing block `[block_start, block_end)` (SMC exit).
/// # Safety
/// The guest-memory pointer must reference a live `GuestMemory`; any raw input or output buffer pointer must be valid for the declared transfer size and must not alias mutable guest-memory state.
pub unsafe extern "C" fn jit_mem_write(
    mem_ptr: *mut core::ffi::c_void,
    addr: u64,
    src_ptr: *const u8,
    size: u64,
    block_start: u64,
    block_end: u64,
) -> u32 {
    if mem_ptr.is_null()
        || src_ptr.is_null()
        || !matches!(size, 1 | 2 | 4 | 8 | 16 | 32)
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

/// Checked C-ABI write trampoline that also populates the caller's software-TLB read/write
/// slots when the page is writable, non-executable, committed, unshared, and disjoint from
/// the executing block `[block_start, block_end)`.
/// # Safety
/// The guest-memory pointer must reference a live `GuestMemory`, and every output buffer or TLB entry pointer must be valid for the full access performed by this trampoline.
pub unsafe extern "C" fn jit_mem_write_fill(
    mem_ptr: *mut core::ffi::c_void,
    addr: u64,
    src_ptr: *const u8,
    size: u64,
    block_start: u64,
    block_end: u64,
    tlb_ptr: *mut JitTlbEntry,
) -> u32 {
    let status = unsafe { jit_mem_write(mem_ptr, addr, src_ptr, size, block_start, block_end) };
    if status == 0 && !tlb_ptr.is_null() {
        let page_base = addr & !0xFFF;
        let page_end = page_base.saturating_add(4096);
        if !(page_base < block_end && page_end > block_start) {
            let memory = unsafe { &mut *(mem_ptr as *mut GuestMemory) };
            if let Some(host_ptr) = memory.jit_page_ptr(page_base, true) {
                let slot = ((page_base >> 12) as usize) & (JIT_TLB_ENTRIES - 1);
                let entry = unsafe { &mut *tlb_ptr.add(slot) };
                let p = host_ptr as usize as u64;
                entry.read_page = page_base;
                entry.read_ptr = p;
                entry.write_page = page_base;
                entry.write_ptr = p;
            }
        }
    }
    status
}

/// Checked C-ABI trampoline for ARMv8.1 LSE atomics (`CAS`, `SWP`, `LDADD`,
/// `LDCLR`, `LDEOR`, `LDSET`, `LDSMAX`, `LDSMIN`, `LDUMAX`, `LDUMIN`).
/// Returns `0` on success, `1` on `MemoryError`, or `2` on SMC overlap.
/// # Safety
/// The guest-memory pointer must reference a live `GuestMemory`; any raw input or output buffer pointer must be valid for the declared transfer size and must not alias mutable guest-memory state.
pub unsafe extern "C" fn jit_mem_atomic(
    mem_ptr: *mut core::ffi::c_void,
    addr: u64,
    rs_val: u64,
    rt_val: u64,
    raw_inst: u64,
    block_start: u64,
    block_end: u64,
    out_old_ptr: *mut u64,
) -> u32 {
    if mem_ptr.is_null() || out_old_ptr.is_null() {
        return 1;
    }
    let raw = raw_inst as u32;
    let size_log2 = (raw >> 30) & 3;
    let elem_size = 1usize << size_log2;
    let is_64 = elem_size == 8;
    let bits = (elem_size * 8) as u32;
    let mask = if is_64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let memory = unsafe { &mut *(mem_ptr as *mut GuestMemory) };
    let mut buf = [0u8; 8];
    if memory.read(addr, &mut buf[..elem_size]).is_err() {
        return 1;
    }
    let old = u64::from_le_bytes(buf);
    let mut wrote = false;

    if (raw & 0x3FA0_7C00) == 0x08A0_7C00 {
        // CAS
        if (old & mask) == (rs_val & mask) {
            if memory
                .write(addr, &rt_val.to_le_bytes()[..elem_size])
                .is_err()
            {
                return 1;
            }
            wrote = true;
        }
    } else if (raw & 0x3F20_0C00) == 0x3820_0000 {
        // SWP / LD*
        let o3 = (raw >> 15) & 1;
        let opc = (raw >> 12) & 7;
        let new_val = if o3 == 1 && opc == 0 {
            rs_val
        } else if o3 == 0 {
            let so = sign_extend(old, bits);
            let sv = sign_extend(rs_val, bits);
            match opc {
                0 => old.wrapping_add(rs_val),
                1 => old & !rs_val,
                2 => old ^ rs_val,
                3 => old | rs_val,
                4 => so.max(sv) as u64,
                5 => so.min(sv) as u64,
                6 => (old & mask).max(rs_val & mask),
                _ => (old & mask).min(rs_val & mask),
            }
        } else {
            return 1;
        };
        if memory
            .write(addr, &new_val.to_le_bytes()[..elem_size])
            .is_err()
        {
            return 1;
        }
        wrote = true;
    } else {
        return 1;
    }

    unsafe {
        out_old_ptr.write(old & mask);
    }
    let end = addr.saturating_add(elem_size as u64);
    if wrote && addr < block_end && end > block_start {
        2
    } else {
        0
    }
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

/// Maps up to 8 distinct guest SIMD/FP registers (`V0..=V31`) into `V16..=V23`.
#[derive(Default)]
struct VMap {
    guest_to_host: [Option<u32>; 32],
    mapped_guests: Vec<u32>,
}

impl VMap {
    fn alloc_v(&mut self, guest: u32) -> Option<u32> {
        if guest > 31 {
            return None;
        }
        if let Some(host) = self.guest_to_host[guest as usize] {
            return Some(host);
        }
        let slot_idx = self.mapped_guests.len();
        if slot_idx >= MAX_MAPPED_VREGS {
            return None;
        }
        let host = HOST_VEC_SLOTS[slot_idx];
        self.guest_to_host[guest as usize] = Some(host);
        self.mapped_guests.push(guest);
        Some(host)
    }
}

#[derive(Clone, Copy, Debug)]
enum BranchTail {
    None,
    Uncond { target: u64 },
    Cond { cond: u32, target: u64 },
    Cbz { rt: u32, target: u64, nonzero: bool, is_64: bool },
    Tbz { rt: u32, bit: u32, target: u64, nonzero: bool },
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
    store_v: bool,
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

#[inline]
fn enc_tbz(rt: u32, bit: u32, byte_off: i32, nonzero: bool) -> u32 {
    let b5 = (bit >> 5) & 1;
    let b40 = bit & 0x1F;
    let imm14 = ((byte_off / 4) as u32) & 0x3FFF;
    0x3600_0000
        | (b5 << 31)
        | (u32::from(nonzero) << 24)
        | (b40 << 19)
        | (imm14 << 5)
        | rt
}

fn patch_tbz(words: &mut [u32], idx: usize, target_idx: usize, rt: u32, bit: u32, nonzero: bool) {
    let byte_off = ((target_idx as i32) - (idx as i32)) * 4;
    words[idx] = enc_tbz(rt, bit, byte_off, nonzero);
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

#[inline]
fn enc_ldr_q_imm(vt: u32, rn: u32, byte_off: u32) -> u32 {
    0x3DC0_0000 | ((byte_off / 16) << 10) | (rn << 5) | vt
}

#[inline]
fn enc_str_q_imm(vt: u32, rn: u32, byte_off: u32) -> u32 {
    0x3D80_0000 | ((byte_off / 16) << 10) | (rn << 5) | vt
}

#[inline]
fn enc_ldr_simd_imm(vt: u32, rn: u32, byte_off: u32, byte_len: u32) -> u32 {
    match byte_len {
        4 => 0xBD40_0000 | ((byte_off / 4) << 10) | (rn << 5) | vt,
        8 => 0xFD40_0000 | ((byte_off / 8) << 10) | (rn << 5) | vt,
        _ => enc_ldr_q_imm(vt, rn, byte_off),
    }
}

#[inline]
fn enc_str_simd_imm(vt: u32, rn: u32, byte_off: u32, byte_len: u32) -> u32 {
    match byte_len {
        4 => 0xBD00_0000 | ((byte_off / 4) << 10) | (rn << 5) | vt,
        8 => 0xFD00_0000 | ((byte_off / 8) << 10) | (rn << 5) | vt,
        _ => enc_str_q_imm(vt, rn, byte_off),
    }
}

fn emit_load_vregs(words: &mut Vec<u32>, vmap: &VMap) {
    for (idx, guest_v) in vmap.mapped_guests.iter().copied().enumerate() {
        words.push(enc_ldr_q_imm(
            HOST_VEC_SLOTS[idx],
            HOST_CTX,
            CTX_OFF_V + guest_v * 16,
        ));
    }
}

fn emit_store_vregs(words: &mut Vec<u32>, vmap: &VMap) {
    for (idx, guest_v) in vmap.mapped_guests.iter().copied().enumerate() {
        words.push(enc_str_q_imm(
            HOST_VEC_SLOTS[idx],
            HOST_CTX,
            CTX_OFF_V + guest_v * 16,
        ));
    }
}

fn emit_save_host_fp_load_guest(words: &mut Vec<u32>) {
    words.push(0xD53B_4409); // MRS X9, FPCR
    words.push(enc_str_x_imm(HOST_TMP0, 31, SAVED_FPCR_OFF));
    words.push(0xD53B_4429); // MRS X9, FPSR
    words.push(enc_str_x_imm(HOST_TMP0, 31, SAVED_FPSR_OFF));
    words.push(enc_ldr_w_imm(HOST_TMP0, HOST_CTX, CTX_OFF_FPCR));
    words.push(0xD51B_4409); // MSR FPCR, X9
    words.push(enc_ldr_w_imm(HOST_TMP0, HOST_CTX, CTX_OFF_FPSR));
    words.push(0xD51B_4429); // MSR FPSR, X9
}

fn emit_restore_host_fp(words: &mut Vec<u32>) {
    words.push(enc_ldr_x_imm(HOST_TMP0, 31, SAVED_FPCR_OFF));
    words.push(0xD51B_4409); // MSR FPCR, X9
    words.push(enc_ldr_x_imm(HOST_TMP0, 31, SAVED_FPSR_OFF));
    words.push(0xD51B_4429); // MSR FPSR, X9
}

fn emit_save_guest_fp(words: &mut Vec<u32>) {
    words.push(0xD53B_4409); // MRS X9, FPCR
    words.push(enc_str_w_imm(HOST_TMP0, HOST_CTX, CTX_OFF_FPCR));
    words.push(0xD53B_4429); // MRS X9, FPSR
    words.push(enc_str_w_imm(HOST_TMP0, HOST_CTX, CTX_OFF_FPSR));
}

fn emit_pre_call_fp_save(words: &mut Vec<u32>, vmap: &VMap, uses_fp: bool) {
    if uses_fp {
        emit_store_vregs(words, vmap);
        emit_save_guest_fp(words);
        emit_restore_host_fp(words);
    }
}

fn emit_post_call_fp_restore(words: &mut Vec<u32>, vmap: &VMap, uses_fp: bool) {
    if uses_fp {
        words.push(enc_ldr_w_imm(HOST_TMP0, HOST_CTX, CTX_OFF_FPCR));
        words.push(0xD51B_4409); // MSR FPCR, X9
        words.push(enc_ldr_w_imm(HOST_TMP0, HOST_CTX, CTX_OFF_FPSR));
        words.push(0xD51B_4429); // MSR FPSR, X9
        emit_load_vregs(words, vmap);
    }
}

fn emit_epilogue(words: &mut Vec<u32>, regmap: &RegMap, vmap: &VMap, uses_fp: bool, store_v: bool) {
    for (idx, guest) in regmap.mapped_guests.iter().copied().enumerate() {
        let off = if guest == SP_KEY { CTX_OFF_SP } else { guest * 8 };
        words.push(enc_str_x_imm(HOST_REG_SLOTS[idx], HOST_CTX, off));
    }
    if uses_fp {
        if store_v {
            emit_store_vregs(words, vmap);
            emit_save_guest_fp(words);
        }
        emit_restore_host_fp(words);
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

#[inline]
fn enc_gpr_mem_x9(size: u64, is_store: bool, sign_ext: Option<bool>, rt_host: u32) -> u32 {
    let size_log2 = match size {
        1 => 0u32,
        2 => 1u32,
        4 => 2u32,
        _ => 3u32,
    };
    let opc = if is_store {
        0u32
    } else {
        match sign_ext {
            None => 1u32,
            Some(true) => 2u32,
            Some(false) => 3u32,
        }
    };
    (size_log2 << 30) | 0x3900_0000 | (opc << 22) | (HOST_TMP0 << 5) | rt_host
}

/// Emit a direct-mapped 4 KiB software-TLB fastpath check. On hit, executes `emit_access`
/// against `[X9]`, applies optional writeback, restores NZCV from `X13`, and branches to
/// the returned `done_branch_idx` (caller patches after emitting the slowpath trampoline).
fn emit_tlb_fastpath(
    body: &mut Vec<u32>,
    size: u64,
    is_store: bool,
    writeback: Option<(u32, i64)>,
    emit_addr: impl Fn(&mut Vec<u32>),
    emit_access: impl FnOnce(&mut Vec<u32>),
) -> usize {
    let (tag_off, ptr_off) = if is_store { (16u32, 24u32) } else { (0u32, 8u32) };
    body.push(0xD53B_4200 | HOST_TLB_NZCV); // MRS X13, NZCV
    body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_TLB_PTR));
    let null_idx = body.len();
    body.push(0); // CBZ X9, miss_restore
    emit_addr(body); // X1 = guest address
    let xpage_idx = if size > 1 {
        body.push(0x9240_2C2A); // AND X10, X1, #0xFFF
        body.push(enc_cmp_imm(HOST_TMP1, 4096 - (size as u32)));
        let idx = body.len();
        body.push(0); // B.HI miss_restore
        Some(idx)
    } else {
        None
    };
    body.push(0xD34C_FC2C); // LSR X12, X1, #12
    body.push(0x9240_158C); // AND X12, X12, #63 (JIT_TLB_ENTRIES - 1)
    body.push(0x9274_CC2B); // AND X11, X1, #!0xFFF
    body.push(0x8B0C_1529); // ADD X9, X9, X12, LSL #5 (32B entry)
    body.push(enc_ldr_x_imm(HOST_TMP1, HOST_TMP0, tag_off));
    body.push(0xEB0B_015F); // CMP X10, X11
    let miss_tag_idx = body.len();
    body.push(0); // B.NE miss_restore
    body.push(enc_ldr_x_imm(HOST_TMP0, HOST_TMP0, ptr_off));
    if is_store {
        body.push(enc_movz_x(HOST_TMP2, 1, 0));
        body.push(0x9ACC_216B); // LSLV X11, X11, X12
        body.push(enc_ldr_x_imm(HOST_TMP1, HOST_CTX, CTX_OFF_TLB_DIRTY_MASK));
        body.push(0xAA0B_014A); // ORR X10, X10, X11
        body.push(enc_str_x_imm(HOST_TMP1, HOST_CTX, CTX_OFF_TLB_DIRTY_MASK));
    }
    body.push(0x9240_2C2A); // AND X10, X1, #0xFFF
    body.push(0x8B0A_0129); // ADD X9, X9, X10
    emit_access(body);
    if let Some((rn_host, wb_off)) = writeback {
        emit_addr_with_signed_off(body, rn_host, rn_host, wb_off);
    }
    body.push(0xD51B_4200 | HOST_TLB_NZCV); // MSR NZCV, X13
    let done_branch_idx = body.len();
    body.push(0); // B done
    let miss_label = body.len();
    patch_cbz(body, null_idx, miss_label, HOST_TMP0, false, true);
    if let Some(idx) = xpage_idx {
        patch_b_cond(body, idx, miss_label, 8); // HI
    }
    patch_b_cond(body, miss_tag_idx, miss_label, 1); // NE
    body.push(0xD51B_4200 | HOST_TLB_NZCV); // MSR NZCV, X13
    done_branch_idx
}

#[allow(clippy::too_many_arguments)]
fn emit_gpr_load_mem(
    body: &mut Vec<u32>,
    pending_exits: &mut Vec<PendingExit>,
    vmap: &VMap,
    uses_fp: bool,
    pc: u64,
    idx: usize,
    size: u64,
    rt_host: u32,
    sign_ext: Option<bool>,
    writeback: Option<(u32, i64)>,
    emit_addr: impl Fn(&mut Vec<u32>),
) {
    let done_idx = emit_tlb_fastpath(body, size, false, writeback, &emit_addr, |b| {
        b.push(enc_gpr_mem_x9(size, false, sign_ext, rt_host));
    });
    emit_save_nzcv_stack(body);
    emit_pre_call_fp_save(body, vmap, uses_fp);
    body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
    emit_addr(body);
    body.push(enc_str_x_imm(31, 31, SCRATCH_BUF_OFF)); // zero-init buffer
    body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
    emit_mov_u64(body, 3, size);
    body.push(enc_ldr_x_imm(4, HOST_CTX, CTX_OFF_TLB_PTR));
    body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_READ_FN));
    body.push(enc_blr(HOST_TMP0));
    let fail_idx = body.len();
    body.push(0); // placeholder CBNZ X0, memory_fault
    pending_exits.push(PendingExit {
        branch_idx: fail_idx,
        cond: None,
        cbnz_reg: Some(0),
        exit_pc: pc,
        extra_exec: idx as u32,
        reason: JIT_EXIT_MEMORY_FAULT,
        store_v: !uses_fp,
    });
    if rt_host != 31 {
        body.push(enc_ldr_x_imm(rt_host, 31, SCRATCH_BUF_OFF));
        if let Some(to_x) = sign_ext {
            let imms = (size as u32) * 8 - 1;
            let base_op = if to_x { 0x9340_0000 } else { 0x1300_0000 };
            body.push(base_op | (imms << 10) | (rt_host << 5) | rt_host);
        }
    }
    if let Some((rn_host, wb_off)) = writeback {
        emit_addr_with_signed_off(body, rn_host, rn_host, wb_off);
    }
    emit_post_call_fp_restore(body, vmap, uses_fp);
    emit_restore_nzcv_stack(body);
    let done_label = body.len();
    patch_b(body, done_idx, done_label);
}

#[allow(clippy::too_many_arguments)]
fn emit_gpr_store_mem(
    body: &mut Vec<u32>,
    pending_exits: &mut Vec<PendingExit>,
    vmap: &VMap,
    uses_fp: bool,
    pc: u64,
    next_pc: u64,
    start_pc: u64,
    block_end: u64,
    idx: usize,
    size: u64,
    rt_host: u32,
    writeback: Option<(u32, i64)>,
    emit_addr: impl Fn(&mut Vec<u32>),
) {
    let done_idx = emit_tlb_fastpath(body, size, true, writeback, &emit_addr, |b| {
        b.push(enc_gpr_mem_x9(size, true, None, rt_host));
    });
    emit_save_nzcv_stack(body);
    emit_pre_call_fp_save(body, vmap, uses_fp);
    body.push(enc_str_x_imm(rt_host, 31, SCRATCH_BUF_OFF));
    body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
    emit_addr(body);
    body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
    emit_mov_u64(body, 3, size);
    emit_mov_u64(body, 4, start_pc);
    emit_mov_u64(body, 5, block_end);
    body.push(enc_ldr_x_imm(6, HOST_CTX, CTX_OFF_TLB_PTR));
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
        store_v: !uses_fp,
    });
    if let Some((rn_host, wb_off)) = writeback {
        emit_addr_with_signed_off(body, rn_host, rn_host, wb_off);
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
        store_v: !uses_fp,
    });
    emit_post_call_fp_restore(body, vmap, uses_fp);
    emit_restore_nzcv_stack(body);
    let done_label = body.len();
    patch_b(body, done_idx, done_label);
}

fn is_scalar_fp_binary(raw: u32) -> bool {
    let ftype = (raw >> 22) & 3;
    ftype <= 1
        && matches!(
            raw & 0xFF20_FC00,
            0x1E20_2800
                | 0x1E20_3800
                | 0x1E20_0800
                | 0x1E20_1800
                | 0x1E20_4800
                | 0x1E20_5800
                | 0x1E20_6800
                | 0x1E20_7800
        )
}

fn is_scalar_fp_fma(raw: u32) -> bool {
    let ftype = (raw >> 22) & 3;
    ftype <= 1
        && matches!(
            raw & 0xFF20_8000,
            0x1F00_0000 | 0x1F00_8000 | 0x1F20_0000 | 0x1F20_8000
        )
}

fn is_simd_fp_three_same(raw: u32) -> bool {
    let q = (raw >> 30) & 1;
    let is_64 = ((raw >> 22) & 1) != 0;
    if q == 0 && is_64 {
        return false;
    }
    matches!(
        raw & 0xBFA0_FC00,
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
    )
}

fn is_simd_logical_three_same(raw: u32) -> bool {
    matches!(
        raw & 0xBFC0_FC00,
        0x0E00_1C00
            | 0x0E40_1C00
            | 0x0E80_1C00
            | 0x0EC0_1C00
            | 0x2E00_1C00
            | 0x2E40_1C00
            | 0x2E80_1C00
            | 0x2EC0_1C00
    )
}

fn is_simd_int_add_sub(raw: u32) -> bool {
    let q = (raw >> 30) & 1;
    let size = (raw >> 22) & 3;
    if q == 0 && size == 3 {
        return false;
    }
    matches!(raw & 0xBF20_FC00, 0x0E20_8400 | 0x2E20_8400)
}

fn prescan_vregs(raw_words: &[u32]) -> Option<(VMap, bool)> {
    let mut vmap = VMap::default();
    let mut uses_fp = false;
    for &raw in raw_words {
        let vd = raw & 0x1F;
        let vn = (raw >> 5) & 0x1F;
        let vm = (raw >> 16) & 0x1F;
        let va = (raw >> 10) & 0x1F;
        if (raw & 0xFF20_1FE0) == 0x1E20_1000 && ((raw >> 22) & 3) <= 1 {
            uses_fp = true;
            vmap.alloc_v(vd)?;
        } else if matches!(
            raw & 0xFFFF_FC00,
            0x1E20_C000 | 0x1E21_4000 | 0x1E60_C000 | 0x1E61_4000
        ) || ((raw & 0xFF3F_FC00) == 0x1E21_C000 && ((raw >> 22) & 3) <= 1)
        {
            uses_fp = true;
            vmap.alloc_v(vn)?;
            vmap.alloc_v(vd)?;
        } else if matches!(raw & 0xFFFF_FC00, 0x1E27_0000 | 0x9E67_0000) {
            uses_fp = true;
            vmap.alloc_v(vd)?;
        } else if matches!(raw & 0xFFFF_FC00, 0x1E26_0000 | 0x9E66_0000) {
            uses_fp = true;
            vmap.alloc_v(vn)?;
        } else if is_scalar_fp_binary(raw)
            || is_simd_fp_three_same(raw)
            || is_simd_logical_three_same(raw)
            || is_simd_int_add_sub(raw)
        {
            uses_fp = true;
            vmap.alloc_v(vn)?;
            vmap.alloc_v(vm)?;
            vmap.alloc_v(vd)?;
        } else if is_scalar_fp_fma(raw) {
            uses_fp = true;
            vmap.alloc_v(vn)?;
            vmap.alloc_v(vm)?;
            vmap.alloc_v(va)?;
            vmap.alloc_v(vd)?;
        } else if ((raw & 0xFF20_FC1F) == 0x1E20_2000 || (raw & 0xFF20_FC1F) == 0x1E20_2010)
            && ((raw >> 22) & 3) <= 1
        {
            uses_fp = true;
            vmap.alloc_v(vn)?;
            vmap.alloc_v(vm)?;
        } else if ((raw & 0xFF3F_FC1F) == 0x1E20_2008 || (raw & 0xFF3F_FC1F) == 0x1E20_2018)
            && ((raw >> 22) & 3) <= 1
        {
            uses_fp = true;
            vmap.alloc_v(vn)?;
        } else if (raw & 0x9FF8_0C00) == 0x0F00_0400 {
            let q = (raw >> 30) & 1;
            let op = (raw >> 29) & 1;
            let cmode = (raw >> 12) & 0xF;
            if q == 0 && op == 1 && cmode == 0xF {
                return None;
            }
            uses_fp = true;
            vmap.alloc_v(vd)?;
        } else if (raw & 0x3F00_0000) == 0x3D00_0000 {
            let size_log2 = (raw >> 30) & 3;
            let opc = (raw >> 22) & 3;
            if opc <= 1 || (size_log2 == 0 && (opc == 2 || opc == 3)) {
                uses_fp = true;
                vmap.alloc_v(vd)?;
            }
        } else if (raw & 0x3E00_0000) == 0x2C00_0000 {
            let opc = (raw >> 30) & 3;
            let is_load = (raw & (1 << 22)) != 0;
            if opc <= 2 && !(is_load && vd == va) {
                uses_fp = true;
                vmap.alloc_v(vd)?;
                vmap.alloc_v(va)?;
            }
        } else if (raw & 0x3F00_0000) == 0x1C00_0000 && ((raw >> 30) & 3) <= 2 {
            uses_fp = true;
            vmap.alloc_v(vd)?;
        }
    }
    Some((vmap, uses_fp))
}

/// Attempt to compile a hot guest ARM64 basic block into native ARM64 machine code.
///
/// Supported straight-line guest ops:
/// - `NOP`, `MOVZ`/`MOVN`/`MOVK`, `ADR`/`ADRP`
/// - `ADD`/`SUB`/`ADDS`/`SUBS` imm / extended-reg (incl. guest `SP`!) and shifted reg
/// - `AND`/`ORR`/`EOR`/`ANDS` imm (incl. `SP` dest) and shifted reg (incl. inverted operand)
/// - `MADD`/`MSUB`/`MUL`, `CSEL`/`CSINC`/`CSINV`/`CSNEG`, `SBFM`/`BFM`/`UBFM`
/// - `UDIV`/`SDIV`/`LSLV`/`LSRV`/`ASRV`/`RORV` and `RBIT`/`REV16`/`REV32`/`REV`/`CLZ`/`CLS`
/// - GPR `LDR`/`STR` (unsigned-imm incl. `SB`/`SH`/`SW`, `LDUR`/`STUR`/pre/post, reg-offset,
///   literal `W`/`X`/`SW`) and `LDP`/`STP` (`W`/`X` signed/pre/post) via trampolines
/// - Scalar FP (`FMOV` imm/GPR, `FABS`/`FNEG`/`FSQRT`, `FADD`/`FSUB`/`FMUL`/`FDIV`,
///   `FMAX`/`FMIN`/`FMAXNM`/`FMINNM`, `FMADD`/`FMSUB`/`FNMADD`/`FNMSUB`, `FCMP`/`FCMPE`)
/// - AdvSIMD (`MOVI`/`MVNI`/`ORR`/`BIC`/`FMOV` mod-imm, logical three-same,
///   integer `ADD`/`SUB` three-same, vector FP three-same incl. `FMLA`/`FMLS`)
/// - SIMD/FP unsigned-imm `LDR`/`STR` (`B`/`H`/`S`/`D`/`Q`), literal `LDR` (`S`/`D`/`Q`),
///   and `LDP`/`STP`/`LDNP`/`STNP` (`S`/`D`/`Q`) via trampolines
/// - ARMv8.1 LSE atomics (`CAS`, `SWP`, `LDADD`/`LDCLR`/`LDEOR`/`LDSET`/`LDS*`/`LDU*`)
///   via `jit_mem_atomic` trampoline
/// - `B`/`BL`/`B.cond`/`CBZ`/`CBNZ`/`TBZ`/`TBNZ` (incl. budget-bounded self-loops) and
///   `BR`/`BLR`/`RET`
pub fn compile_block_to_arm64(start_pc: u64, raw_words: &[u32]) -> Option<CompiledArm64Block> {
    if raw_words.is_empty() || raw_words.len() > 64 {
        return None;
    }

    let block_end = start_pc.checked_add((raw_words.len() as u64) * 4)?;
    let (mut vmap, uses_fp) = prescan_vregs(raw_words)?;
    let mut regmap = RegMap::default();
    let mut body: Vec<u32> = Vec::with_capacity(raw_words.len() * 3 + 16);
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
        // TBZ / TBNZ
        if raw & 0x7E00_0000 == 0x3600_0000 {
            if !is_last {
                return None;
            }
            let imm = sign_extend(u64::from((raw >> 5) & 0x3FFF), 14) * 4;
            let target = if imm >= 0 {
                pc.checked_add(imm as u64)?
            } else {
                pc.checked_sub(imm.unsigned_abs())?
            };
            let bit = (((raw >> 31) & 1) << 5) | ((raw >> 19) & 0x1F);
            let rt_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            tail = BranchTail::Tbz {
                rt: rt_host,
                bit,
                target,
                nonzero: (raw & (1 << 24)) != 0,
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
        // Logical (immediate): AND / ORR / EOR / ANDS (rd=31 is SP when opc!=3).
        if (raw & 0x1F80_0000) == 0x1200_0000 {
            let is_64 = (raw >> 31) != 0;
            let opc = (raw >> 29) & 3;
            let imm_n = (raw >> 22) & 1;
            let immr = (raw >> 16) & 0x3F;
            let imms = (raw >> 10) & 0x3F;
            crate::a64_ext::decode_bit_masks(imm_n, imms, immr, true, is_64)?;
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let rd_host = if opc != 3 {
                regmap.map_gpr_or_sp(raw & 0x1F)?
            } else {
                regmap.map_gpr_xzr(raw & 0x1F)?
            };
            body.push((raw & !0x03FF) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // ADD / SUB / ADDS / SUBS (extended register; supports SP on rn and !set_flags rd).
        if (raw & 0x1FE0_0000) == 0x0B20_0000 {
            let shift = (raw >> 10) & 7;
            if shift > 4 {
                return None;
            }
            let set_flags = (raw & (1 << 29)) != 0;
            let rn_host = regmap.map_gpr_or_sp((raw >> 5) & 0x1F)?;
            let rm_host = regmap.map_gpr_xzr((raw >> 16) & 0x1F)?;
            let rd_host = if set_flags {
                regmap.map_gpr_xzr(raw & 0x1F)?
            } else {
                regmap.map_gpr_or_sp(raw & 0x1F)?
            };
            body.push((raw & !0x001F_03FF) | (rm_host << 16) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // Data-processing (2-source): UDIV / SDIV / LSLV / LSRV / ASRV / RORV.
        if (raw & 0x7FE0_0000) == 0x1AC0_0000 {
            let opc = (raw >> 10) & 0x3F;
            if !matches!(opc, 2 | 3 | 8 | 9 | 10 | 11) {
                return None;
            }
            let rm_host = regmap.map_gpr_xzr((raw >> 16) & 0x1F)?;
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let rd_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            body.push((raw & !0x001F_03FF) | (rm_host << 16) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // Data-processing (1-source): RBIT / REV16 / REV32 / REV / CLZ / CLS.
        if (raw & 0x7FFF_0000) == 0x5AC0_0000 {
            let is_64 = (raw >> 31) != 0;
            let opc = (raw >> 10) & 0x3F;
            if !matches!(opc, 0..=5) || (!is_64 && opc == 3) {
                return None;
            }
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let rd_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            body.push((raw & !0x03FF) | (rn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // Scalar FP FMOV imm.
        if (raw & 0xFF20_1FE0) == 0x1E20_1000 && ((raw >> 22) & 3) <= 1 {
            let vd_host = vmap.alloc_v(raw & 0x1F)?;
            body.push((raw & !0x1F) | vd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // Scalar FP FABS / FNEG / FSQRT.
        if matches!(
            raw & 0xFFFF_FC00,
            0x1E20_C000 | 0x1E21_4000 | 0x1E60_C000 | 0x1E61_4000
        ) || ((raw & 0xFF3F_FC00) == 0x1E21_C000 && ((raw >> 22) & 3) <= 1)
        {
            let vn_host = vmap.alloc_v((raw >> 5) & 0x1F)?;
            let vd_host = vmap.alloc_v(raw & 0x1F)?;
            body.push((raw & !0x03FF) | (vn_host << 5) | vd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // Scalar FP FMOV GPR -> FP (Sd, Wn / Dd, Xn).
        if matches!(raw & 0xFFFF_FC00, 0x1E27_0000 | 0x9E67_0000) {
            let rn_host = regmap.map_gpr_xzr((raw >> 5) & 0x1F)?;
            let vd_host = vmap.alloc_v(raw & 0x1F)?;
            body.push((raw & !0x03FF) | (rn_host << 5) | vd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // Scalar FP FMOV FP -> GPR (Wd, Sn / Xd, Dn).
        if matches!(raw & 0xFFFF_FC00, 0x1E26_0000 | 0x9E66_0000) {
            let vn_host = vmap.alloc_v((raw >> 5) & 0x1F)?;
            let rd_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            body.push((raw & !0x03FF) | (vn_host << 5) | rd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // Scalar FP binary & AdvSIMD three-same (logical / integer ADD,SUB / vector FP).
        if is_scalar_fp_binary(raw)
            || is_simd_fp_three_same(raw)
            || is_simd_logical_three_same(raw)
            || is_simd_int_add_sub(raw)
        {
            let vm_host = vmap.alloc_v((raw >> 16) & 0x1F)?;
            let vn_host = vmap.alloc_v((raw >> 5) & 0x1F)?;
            let vd_host = vmap.alloc_v(raw & 0x1F)?;
            body.push((raw & !0x001F_03FF) | (vm_host << 16) | (vn_host << 5) | vd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // Scalar FP FMADD / FMSUB / FNMADD / FNMSUB.
        if is_scalar_fp_fma(raw) {
            let vm_host = vmap.alloc_v((raw >> 16) & 0x1F)?;
            let va_host = vmap.alloc_v((raw >> 10) & 0x1F)?;
            let vn_host = vmap.alloc_v((raw >> 5) & 0x1F)?;
            let vd_host = vmap.alloc_v(raw & 0x1F)?;
            body.push(
                (raw & !0x001F_7FFF)
                    | (vm_host << 16)
                    | (va_host << 10)
                    | (vn_host << 5)
                    | vd_host,
            );
            fallthrough_pc = next_pc;
            continue;
        }
        // Scalar FP FCMP / FCMPE (reg).
        if ((raw & 0xFF20_FC1F) == 0x1E20_2000 || (raw & 0xFF20_FC1F) == 0x1E20_2010)
            && ((raw >> 22) & 3) <= 1
        {
            let vm_host = vmap.alloc_v((raw >> 16) & 0x1F)?;
            let vn_host = vmap.alloc_v((raw >> 5) & 0x1F)?;
            body.push((raw & !0x001F_03E0) | (vm_host << 16) | (vn_host << 5));
            fallthrough_pc = next_pc;
            continue;
        }
        // Scalar FP FCMP / FCMPE (#0.0).
        if ((raw & 0xFF3F_FC1F) == 0x1E20_2008 || (raw & 0xFF3F_FC1F) == 0x1E20_2018)
            && ((raw >> 22) & 3) <= 1
        {
            let vn_host = vmap.alloc_v((raw >> 5) & 0x1F)?;
            body.push((raw & !0x03E0) | (vn_host << 5));
            fallthrough_pc = next_pc;
            continue;
        }
        // AdvSIMD modified immediate (MOVI/MVNI/ORR/BIC/FMOV vec).
        if (raw & 0x9FF8_0C00) == 0x0F00_0400 {
            let vd_host = vmap.alloc_v(raw & 0x1F)?;
            body.push((raw & !0x1F) | vd_host);
            fallthrough_pc = next_pc;
            continue;
        }
        // SIMD/FP unsigned-immediate LDR / STR (B/H/S/D/Q).
        if (raw & 0x3F00_0000) == 0x3D00_0000 {
            let size_log2 = (raw >> 30) & 3;
            let opc = (raw >> 22) & 3;
            let (is_load, size) = match (opc, size_log2) {
                (0, s) => (false, 1u64 << s),
                (1, s) => (true, 1u64 << s),
                (2, 0) => (false, 16u64),
                (3, 0) => (true, 16u64),
                _ => return None,
            };
            body_has_mem = true;
            let offset = i64::from((raw >> 10) & 0xFFF) * (size as i64);
            let rn_host = regmap.map_gpr_or_sp((raw >> 5) & 0x1F)?;
            let vt_host = vmap.alloc_v(raw & 0x1F)?;
            let fast_inst =
                (size_log2 << 30) | 0x3D00_0000 | (opc << 22) | (HOST_TMP0 << 5) | vt_host;
            let done_idx = emit_tlb_fastpath(
                &mut body,
                size,
                !is_load,
                None,
                |b| emit_addr_with_signed_off(b, 1, rn_host, offset),
                |b| b.push(fast_inst),
            );
            emit_save_nzcv_stack(&mut body);
            emit_pre_call_fp_save(&mut body, &vmap, uses_fp);
            if is_load {
                body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
                emit_addr_with_signed_off(&mut body, 1, rn_host, offset);
                body.push(enc_str_x_imm(31, 31, SCRATCH_BUF_OFF));
                body.push(enc_str_x_imm(31, 31, SCRATCH_BUF_OFF + 8));
                body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
                emit_mov_u64(&mut body, 3, size);
                body.push(enc_ldr_x_imm(4, HOST_CTX, CTX_OFF_TLB_PTR));
                body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_READ_FN));
                body.push(enc_blr(HOST_TMP0));
                let fail_idx = body.len();
                body.push(0);
                pending_exits.push(PendingExit {
                    branch_idx: fail_idx,
                    cond: None,
                    cbnz_reg: Some(0),
                    exit_pc: pc,
                    extra_exec: idx as u32,
                    reason: JIT_EXIT_MEMORY_FAULT,
                    store_v: !uses_fp,
                });
                emit_post_call_fp_restore(&mut body, &vmap, uses_fp);
                body.push(enc_ldr_q_imm(vt_host, 31, SCRATCH_BUF_OFF));
                emit_restore_nzcv_stack(&mut body);
            } else {
                body.push(enc_str_q_imm(vt_host, 31, SCRATCH_BUF_OFF));
                body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
                emit_addr_with_signed_off(&mut body, 1, rn_host, offset);
                body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
                emit_mov_u64(&mut body, 3, size);
                emit_mov_u64(&mut body, 4, start_pc);
                emit_mov_u64(&mut body, 5, block_end);
                body.push(enc_ldr_x_imm(6, HOST_CTX, CTX_OFF_TLB_PTR));
                body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_WRITE_FN));
                body.push(enc_blr(HOST_TMP0));
                body.push(enc_cmp_imm(0, 1));
                let fault_idx = body.len();
                body.push(0);
                pending_exits.push(PendingExit {
                    branch_idx: fault_idx,
                    cond: Some(0),
                    cbnz_reg: None,
                    exit_pc: pc,
                    extra_exec: idx as u32,
                    reason: JIT_EXIT_MEMORY_FAULT,
                    store_v: !uses_fp,
                });
                body.push(enc_cmp_imm(0, 2));
                let smc_idx = body.len();
                body.push(0);
                pending_exits.push(PendingExit {
                    branch_idx: smc_idx,
                    cond: Some(0),
                    cbnz_reg: None,
                    exit_pc: next_pc,
                    extra_exec: (idx as u32) + 1,
                    reason: JIT_EXIT_SMC_WRITE,
                    store_v: !uses_fp,
                });
                emit_post_call_fp_restore(&mut body, &vmap, uses_fp);
                emit_restore_nzcv_stack(&mut body);
            }
            let done_label = body.len();
            patch_b(&mut body, done_idx, done_label);
            fallthrough_pc = next_pc;
            continue;
        }
        // ARMv8.1 LSE atomics: CAS, SWP, LDADD/LDCLR/LDEOR/LDSET/LDS*/LDU* (B/H/W/X).
        let is_cas = (raw & 0x3FA0_7C00) == 0x08A0_7C00;
        let is_ldop_swp = (raw & 0x3F20_0C00) == 0x3820_0000
            && ((((raw >> 15) & 1) == 0) || (((raw >> 12) & 7) == 0));
        if is_cas || is_ldop_swp {
            body_has_mem = true;
            let rs_host = regmap.map_gpr_xzr((raw >> 16) & 0x1F)?;
            let rn_host = regmap.map_gpr_or_sp((raw >> 5) & 0x1F)?;
            let rt_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            emit_save_nzcv_stack(&mut body);
            emit_pre_call_fp_save(&mut body, &vmap, uses_fp);
            body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
            body.push(enc_mov_reg(1, rn_host));
            body.push(enc_mov_reg(2, rs_host));
            body.push(enc_mov_reg(3, rt_host));
            emit_mov_u64(&mut body, 4, u64::from(raw));
            emit_mov_u64(&mut body, 5, start_pc);
            emit_mov_u64(&mut body, 6, block_end);
            body.push(enc_add_imm(7, 31, SCRATCH_BUF_OFF));
            body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_ATOMIC_FN));
            body.push(enc_blr(HOST_TMP0));
            body.push(enc_cmp_imm(0, 1));
            let fault_idx = body.len();
            body.push(0);
            pending_exits.push(PendingExit {
                branch_idx: fault_idx,
                cond: Some(0),
                cbnz_reg: None,
                exit_pc: pc,
                extra_exec: idx as u32,
                reason: JIT_EXIT_MEMORY_FAULT,
                store_v: !uses_fp,
            });
            let dst_host = if is_cas { rs_host } else { rt_host };
            if dst_host != 31 {
                body.push(enc_ldr_x_imm(dst_host, 31, SCRATCH_BUF_OFF));
            }
            body.push(enc_cmp_imm(0, 2));
            let smc_idx = body.len();
            body.push(0);
            pending_exits.push(PendingExit {
                branch_idx: smc_idx,
                cond: Some(0),
                cbnz_reg: None,
                exit_pc: next_pc,
                extra_exec: (idx as u32) + 1,
                reason: JIT_EXIT_SMC_WRITE,
                store_v: !uses_fp,
            });
            emit_post_call_fp_restore(&mut body, &vmap, uses_fp);
            emit_restore_nzcv_stack(&mut body);
            fallthrough_pc = next_pc;
            continue;
        }
        // Unsigned-immediate GPR LDR / STR / LDRSB / LDRSH / LDRSW (V=0).
        if (raw & 0x3F00_0000) == 0x3900_0000 {
            let opc = (raw >> 22) & 3;
            let size_log2 = (raw >> 30) & 3;
            let size = 1u64 << size_log2;
            if (opc == 2 && size == 8) || (opc == 3 && size >= 4) {
                return None;
            }
            body_has_mem = true;
            let offset = i64::from((raw >> 10) & 0xFFF) * (size as i64);
            let rn_host = regmap.map_gpr_or_sp((raw >> 5) & 0x1F)?;
            let rt_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            if opc == 0 {
                emit_gpr_store_mem(
                    &mut body, &mut pending_exits, &vmap, uses_fp,
                    pc, next_pc, start_pc, block_end, idx, size, rt_host, None,
                    |b| emit_addr_with_signed_off(b, 1, rn_host, offset),
                );
            } else {
                let sign_ext = match opc {
                    2 => Some(true),
                    3 => Some(false),
                    _ => None,
                };
                emit_gpr_load_mem(
                    &mut body, &mut pending_exits, &vmap, uses_fp,
                    pc, idx, size, rt_host, sign_ext, None,
                    |b| emit_addr_with_signed_off(b, 1, rn_host, offset),
                );
            }
            fallthrough_pc = next_pc;
            continue;
        }
        // GPR LDUR / STUR and pre-/post-index LDR / STR (V=0, mode != 2).
        if (raw & 0x3F20_0000) == 0x3800_0000 {
            let size_log2 = (raw >> 30) & 3;
            let size = 1u64 << size_log2;
            let opc = (raw >> 22) & 3;
            let mode = (raw >> 10) & 3;
            if mode == 2 || (opc == 2 && size == 8) || (opc == 3 && size >= 4) {
                return None;
            }
            let rn = (raw >> 5) & 0x1F;
            let rt = raw & 0x1F;
            let is_wb = mode == 1 || mode == 3;
            if is_wb && rn == rt {
                return None;
            }
            body_has_mem = true;
            let offset = sign_extend(u64::from((raw >> 12) & 0x1FF), 9);
            let addr_off = if mode == 1 { 0 } else { offset };
            let rn_host = regmap.map_gpr_or_sp(rn)?;
            let rt_host = regmap.map_gpr_xzr(rt)?;
            let wb = is_wb.then_some((rn_host, offset));
            if opc == 0 {
                emit_gpr_store_mem(
                    &mut body, &mut pending_exits, &vmap, uses_fp,
                    pc, next_pc, start_pc, block_end, idx, size, rt_host, wb,
                    |b| emit_addr_with_signed_off(b, 1, rn_host, addr_off),
                );
            } else {
                let sign_ext = match opc {
                    2 => Some(true),
                    3 => Some(false),
                    _ => None,
                };
                emit_gpr_load_mem(
                    &mut body, &mut pending_exits, &vmap, uses_fp,
                    pc, idx, size, rt_host, sign_ext, wb,
                    |b| emit_addr_with_signed_off(b, 1, rn_host, addr_off),
                );
            }
            fallthrough_pc = next_pc;
            continue;
        }
        // GPR register-offset LDR / STR (UXTW, UXTX, SXTW, SXTX; V=0).
        if (raw & 0x3F20_0C00) == 0x3820_0800 {
            let size_log2 = (raw >> 30) & 3;
            let size = 1u64 << size_log2;
            let opc = (raw >> 22) & 3;
            let option = (raw >> 13) & 7;
            if (opc == 2 && size == 8)
                || (opc == 3 && size >= 4)
                || !matches!(option, 2 | 3 | 6 | 7)
            {
                return None;
            }
            body_has_mem = true;
            let scale_shift = if (raw & (1 << 12)) != 0 { size_log2 } else { 0 };
            let rn_host = regmap.map_gpr_or_sp((raw >> 5) & 0x1F)?;
            let rm_host = regmap.map_gpr_xzr((raw >> 16) & 0x1F)?;
            let rt_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            let add_ext =
                0x8B20_0000 | (rm_host << 16) | (option << 13) | (scale_shift << 10) | (rn_host << 5) | 1;
            if opc == 0 {
                emit_gpr_store_mem(
                    &mut body, &mut pending_exits, &vmap, uses_fp,
                    pc, next_pc, start_pc, block_end, idx, size, rt_host, None,
                    |b| b.push(add_ext),
                );
            } else {
                let sign_ext = match opc {
                    2 => Some(true),
                    3 => Some(false),
                    _ => None,
                };
                emit_gpr_load_mem(
                    &mut body, &mut pending_exits, &vmap, uses_fp,
                    pc, idx, size, rt_host, sign_ext, None,
                    |b| b.push(add_ext),
                );
            }
            fallthrough_pc = next_pc;
            continue;
        }
        // GPR literal LDR (W/X/SW; V=0).
        if (raw & 0x3F00_0000) == 0x1800_0000 {
            let opc = (raw >> 30) & 3;
            if opc == 3 {
                return None;
            }
            let imm = sign_extend(u64::from((raw >> 5) & 0x7_FFFF), 19) * 4;
            let addr = if imm >= 0 {
                pc.checked_add(imm as u64)?
            } else {
                pc.checked_sub(imm.unsigned_abs())?
            };
            body_has_mem = true;
            let size = if opc == 1 { 8u64 } else { 4u64 };
            let sign_ext = (opc == 2).then_some(true);
            let rt_host = regmap.map_gpr_xzr(raw & 0x1F)?;
            emit_gpr_load_mem(
                &mut body, &mut pending_exits, &vmap, uses_fp,
                pc, idx, size, rt_host, sign_ext, None,
                |b| emit_mov_u64(b, 1, addr),
            );
            fallthrough_pc = next_pc;
            continue;
        }
        // SIMD/FP literal LDR (S/D/Q; V=1).
        if (raw & 0x3F00_0000) == 0x1C00_0000 {
            let opc = (raw >> 30) & 3;
            let size = match opc {
                0 => 4u64,
                1 => 8u64,
                2 => 16u64,
                _ => return None,
            };
            let imm = sign_extend(u64::from((raw >> 5) & 0x7_FFFF), 19) * 4;
            let addr = if imm >= 0 {
                pc.checked_add(imm as u64)?
            } else {
                pc.checked_sub(imm.unsigned_abs())?
            };
            body_has_mem = true;
            let vt_host = vmap.alloc_v(raw & 0x1F)?;
            let done_idx = emit_tlb_fastpath(
                &mut body,
                size,
                false,
                None,
                |b| emit_mov_u64(b, 1, addr),
                |b| b.push(enc_ldr_simd_imm(vt_host, HOST_TMP0, 0, size as u32)),
            );
            emit_save_nzcv_stack(&mut body);
            emit_pre_call_fp_save(&mut body, &vmap, uses_fp);
            body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
            emit_mov_u64(&mut body, 1, addr);
            body.push(enc_str_x_imm(31, 31, SCRATCH_BUF_OFF));
            body.push(enc_str_x_imm(31, 31, SCRATCH_BUF_OFF + 8));
            body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
            emit_mov_u64(&mut body, 3, size);
            body.push(enc_ldr_x_imm(4, HOST_CTX, CTX_OFF_TLB_PTR));
            body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_READ_FN));
            body.push(enc_blr(HOST_TMP0));
            let fail_idx = body.len();
            body.push(0);
            pending_exits.push(PendingExit {
                branch_idx: fail_idx,
                cond: None,
                cbnz_reg: Some(0),
                exit_pc: pc,
                extra_exec: idx as u32,
                reason: JIT_EXIT_MEMORY_FAULT,
                store_v: !uses_fp,
            });
            emit_post_call_fp_restore(&mut body, &vmap, uses_fp);
            body.push(enc_ldr_q_imm(vt_host, 31, SCRATCH_BUF_OFF));
            emit_restore_nzcv_stack(&mut body);
            let done_label = body.len();
            patch_b(&mut body, done_idx, done_label);
            fallthrough_pc = next_pc;
            continue;
        }
        // SIMD/FP LDP / STP / LDNP / STNP (S/D/Q; V=1).
        if (raw & 0x3E00_0000) == 0x2C00_0000 {
            let opc = (raw >> 30) & 3;
            let byte_len = match opc {
                0 => 4u32,
                1 => 8u32,
                2 => 16u32,
                _ => return None,
            };
            let mode = (raw >> 23) & 3;
            let is_load = (raw & (1 << 22)) != 0;
            let rt1 = raw & 0x1F;
            let rt2 = (raw >> 10) & 0x1F;
            if is_load && rt1 == rt2 {
                return None;
            }
            let offset = sign_extend(u64::from((raw >> 15) & 0x7F), 7)
                .checked_mul(i64::from(byte_len))?;
            let writeback = mode == 1 || mode == 3;
            let addr_off = if mode == 1 { 0 } else { offset };
            let rn_host = regmap.map_gpr_or_sp((raw >> 5) & 0x1F)?;
            let vt1_host = vmap.alloc_v(rt1)?;
            let vt2_host = vmap.alloc_v(rt2)?;
            body_has_mem = true;
            emit_save_nzcv_stack(&mut body);
            emit_pre_call_fp_save(&mut body, &vmap, uses_fp);
            if is_load {
                for off in [0u32, 8, 16, 24] {
                    body.push(enc_str_x_imm(31, 31, SCRATCH_BUF_OFF + off));
                }
                body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
                emit_addr_with_signed_off(&mut body, 1, rn_host, addr_off);
                body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
                emit_mov_u64(&mut body, 3, u64::from(byte_len * 2));
                body.push(enc_ldr_x_imm(4, HOST_CTX, CTX_OFF_TLB_PTR));
                body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_READ_FN));
                body.push(enc_blr(HOST_TMP0));
                let fail_idx = body.len();
                body.push(0);
                pending_exits.push(PendingExit {
                    branch_idx: fail_idx,
                    cond: None,
                    cbnz_reg: Some(0),
                    exit_pc: pc,
                    extra_exec: idx as u32,
                    reason: JIT_EXIT_MEMORY_FAULT,
                    store_v: !uses_fp,
                });
                if writeback {
                    emit_addr_with_signed_off(&mut body, rn_host, rn_host, offset);
                }
                emit_post_call_fp_restore(&mut body, &vmap, uses_fp);
                body.push(enc_ldr_simd_imm(vt1_host, 31, SCRATCH_BUF_OFF, byte_len));
                body.push(enc_ldr_simd_imm(vt2_host, 31, SCRATCH_BUF_OFF + byte_len, byte_len));
                emit_restore_nzcv_stack(&mut body);
            } else {
                body.push(enc_str_simd_imm(vt1_host, 31, SCRATCH_BUF_OFF, byte_len));
                body.push(enc_str_simd_imm(vt2_host, 31, SCRATCH_BUF_OFF + byte_len, byte_len));
                body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
                emit_addr_with_signed_off(&mut body, 1, rn_host, addr_off);
                body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
                emit_mov_u64(&mut body, 3, u64::from(byte_len * 2));
                emit_mov_u64(&mut body, 4, start_pc);
                emit_mov_u64(&mut body, 5, block_end);
                body.push(enc_ldr_x_imm(6, HOST_CTX, CTX_OFF_TLB_PTR));
                body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_WRITE_FN));
                body.push(enc_blr(HOST_TMP0));
                body.push(enc_cmp_imm(0, 1));
                let fault_idx = body.len();
                body.push(0);
                pending_exits.push(PendingExit {
                    branch_idx: fault_idx,
                    cond: Some(0),
                    cbnz_reg: None,
                    exit_pc: pc,
                    extra_exec: idx as u32,
                    reason: JIT_EXIT_MEMORY_FAULT,
                    store_v: !uses_fp,
                });
                if writeback {
                    emit_addr_with_signed_off(&mut body, rn_host, rn_host, offset);
                }
                body.push(enc_cmp_imm(0, 2));
                let smc_idx = body.len();
                body.push(0);
                pending_exits.push(PendingExit {
                    branch_idx: smc_idx,
                    cond: Some(0),
                    cbnz_reg: None,
                    exit_pc: next_pc,
                    extra_exec: (idx as u32) + 1,
                    reason: JIT_EXIT_SMC_WRITE,
                    store_v: !uses_fp,
                });
                emit_post_call_fp_restore(&mut body, &vmap, uses_fp);
                emit_restore_nzcv_stack(&mut body);
            }
            fallthrough_pc = next_pc;
            continue;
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
                emit_pre_call_fp_save(&mut body, &vmap, uses_fp);
                if is_load {
                    body.push(enc_ldr_x_imm(0, HOST_CTX, CTX_OFF_MEM_PTR));
                    emit_addr_with_signed_off(&mut body, 1, rn_host, addr_off);
                    body.push(enc_add_imm(2, 31, SCRATCH_BUF_OFF));
                    emit_mov_u64(&mut body, 3, u64::from(size * 2));
                    body.push(enc_ldr_x_imm(4, HOST_CTX, CTX_OFF_TLB_PTR));
                    body.push(enc_ldr_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_MEM_READ_FN));
                    body.push(enc_blr(HOST_TMP0));
                    let fail_idx = body.len();
                    body.push(0);
                    pending_exits.push(PendingExit {
                        branch_idx: fail_idx,
                        cond: None,
                        cbnz_reg: Some(0),
                        exit_pc: pc,
                        extra_exec: idx as u32,
                        reason: JIT_EXIT_MEMORY_FAULT,
                        store_v: !uses_fp,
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
                    emit_post_call_fp_restore(&mut body, &vmap, uses_fp);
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
                    body.push(enc_ldr_x_imm(6, HOST_CTX, CTX_OFF_TLB_PTR));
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
                        store_v: !uses_fp,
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
                        store_v: !uses_fp,
                    });
                    emit_post_call_fp_restore(&mut body, &vmap, uses_fp);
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
            | BranchTail::Tbz { target, .. }
            if target == start_pc
    );
    let clears_reservation_on_exit = !matches!(tail, BranchTail::None);

    let mut words: Vec<u32> = Vec::with_capacity(body.len() + 96 + pending_exits.len() * 28);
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
    if uses_fp {
        emit_save_host_fp_load_guest(&mut words);
        emit_load_vregs(&mut words, &vmap);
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
            emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);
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
                emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);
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
                emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);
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
                emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);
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
                emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);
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
                emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);
            }
        }
        BranchTail::Tbz { rt, bit, target, nonzero } => {
            words.push(enc_sub_imm(HOST_BUDGET, HOST_BUDGET, guest_len));
            words.push(enc_add_imm(HOST_EXEC, HOST_EXEC, guest_len));
            if self_loop {
                let back_idx = words.len();
                words.push(0);
                patch_tbz(&mut words, back_idx, loop_hdr_idx, rt, bit, nonzero);
                emit_mov_u64(&mut words, HOST_TMP0, fallthrough_pc);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);
            } else {
                let taken_idx = words.len();
                words.push(0);
                emit_mov_u64(&mut words, HOST_TMP0, fallthrough_pc);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                let skip_idx = words.len();
                words.push(0);
                let taken_label = words.len();
                patch_tbz(&mut words, taken_idx, taken_label, rt, bit, nonzero);
                emit_mov_u64(&mut words, HOST_TMP0, target);
                words.push(enc_str_x_imm(HOST_TMP0, HOST_CTX, CTX_OFF_PC));
                let epi = words.len();
                patch_b(&mut words, skip_idx, epi);
                emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);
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
                store_v: true,
            });
            words.push(enc_str_x_imm(rn_host, HOST_CTX, CTX_OFF_PC));
            if link {
                let lr_host = regmap.alloc_key(30)?;
                emit_mov_u64(&mut words, lr_host, next_pc);
            }
            words.push(enc_sub_imm(HOST_BUDGET, HOST_BUDGET, guest_len));
            words.push(enc_add_imm(HOST_EXEC, HOST_EXEC, guest_len));
            emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);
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
    emit_epilogue(&mut words, &regmap, &vmap, uses_fp, true);

    // Emit dedicated fault / SMC / misaligned-PC exit stubs.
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
        emit_epilogue(&mut words, &regmap, &vmap, uses_fp, ex.store_v);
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
    broken: bool,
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
        Some(Self { ptr, capacity: size, offset: 0, broken: false })
    }

    pub fn install(
        &mut self,
        words: &[u32],
    ) -> Option<extern "C" fn(*mut JitContext, u64) -> u64> {
        extern "C" {
            fn mprotect(addr: *mut core::ffi::c_void, len: usize, prot: i32) -> i32;
        }
        if self.broken {
            return None;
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
                // Fail closed on W^X transition failure: never leave live JIT
                // pages mapped writable, and force fallback to the interpreter.
                self.broken = true;
                let _ = mprotect(self.ptr, self.capacity, 0);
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

    pub fn is_broken(&self) -> bool {
        self.broken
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
    core::mem::size_of::<JitContext>() == 0x358
        && core::mem::size_of::<JitTlbEntry>() == 32
        && JIT_TLB_ENTRIES == 64
        && CTX_OFF_SP == 0x0F8
        && CTX_OFF_PC == 0x100
        && CTX_OFF_PSTATE == 0x108
        && CTX_OFF_EXECUTED == 0x110
        && CTX_OFF_EXIT_REASON == 0x118
        && CTX_OFF_MEM_PTR == 0x120
        && CTX_OFF_MEM_READ_FN == 0x128
        && CTX_OFF_MEM_WRITE_FN == 0x130
        && CTX_OFF_MEM_ATOMIC_FN == 0x138
        && CTX_OFF_V == 0x140
        && CTX_OFF_FPCR == 0x340
        && CTX_OFF_FPSR == 0x344
        && CTX_OFF_TLB_PTR == 0x348
        && CTX_OFF_TLB_DIRTY_MASK == 0x350
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a64_cpu::{A64Cpu, CpuExit};
    use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

    fn jit_mem_read(mem: *mut core::ffi::c_void, addr: u64, dst: *mut u8, size: u64) -> u32 {
        unsafe { super::jit_mem_read(mem, addr, dst, size) }
    }
    fn jit_mem_read_fill(mem: *mut core::ffi::c_void, addr: u64, dst: *mut u8, size: u64, tlb: *mut JitTlbEntry) -> u32 {
        unsafe { super::jit_mem_read_fill(mem, addr, dst, size, tlb) }
    }
    fn jit_mem_write(mem: *mut core::ffi::c_void, addr: u64, src: *const u8, size: u64, block_start: u64, block_end: u64) -> u32 {
        unsafe { super::jit_mem_write(mem, addr, src, size, block_start, block_end) }
    }
    fn jit_mem_write_fill(mem: *mut core::ffi::c_void, addr: u64, src: *const u8, size: u64, block_start: u64, block_end: u64, tlb: *mut JitTlbEntry) -> u32 {
        unsafe { super::jit_mem_write_fill(mem, addr, src, size, block_start, block_end, tlb) }
    }
    fn jit_mem_atomic(mem: *mut core::ffi::c_void, addr: u64, rs: u64, rt: u64, raw: u64, block_start: u64, block_end: u64, old: *mut u64) -> u32 {
        unsafe { super::jit_mem_atomic(mem, addr, rs, rt, raw, block_start, block_end, old) }
    }

    fn read_u64(m: &GuestMemory, addr: u64) -> u64 {
        let mut b = [0u8; 8];
        m.read(addr, &mut b).unwrap();
        u64::from_le_bytes(b)
    }

    fn read_u128(m: &GuestMemory, addr: u64) -> u128 {
        let mut b = [0u8; 16];
        m.read(addr, &mut b).unwrap();
        u128::from_le_bytes(b)
    }

    fn read_u32(m: &GuestMemory, addr: u64) -> u32 {
        let mut b = [0u8; 4];
        m.read(addr, &mut b).unwrap();
        u32::from_le_bytes(b)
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
        // Stub at 0x50000: read_fn -> byte-exact copy of X3 bytes from [X1] to [X2], returns 0.
        // Stub at 0x50020: write_fn -> byte-exact copy of X3 bytes from [X2] to [X1], returns 0.
        // Stub at 0x50040: atomic_fn -> LDADD X (old = [X1]; [X1] = old + X2; [X7] = old; return 0).
        let mut stub_words = [0xD503_201Fu32; 24];
        stub_words[0] = 0xB400_00A3; // CBZ X3, +5
        stub_words[1] = 0x3840_1429; // LDRB W9, [X1], #1
        stub_words[2] = 0x3800_1449; // STRB W9, [X2], #1
        stub_words[3] = 0xD100_0463; // SUB X3, X3, #1
        stub_words[4] = 0xB5FF_FFA3; // CBNZ X3, -3
        stub_words[5] = 0xAA1F_03E0; // MOV X0, XZR
        stub_words[6] = 0xD65F_03C0; // RET

        stub_words[8] = 0xB400_00A3; // CBZ X3, +5
        stub_words[9] = 0x3840_1449; // LDRB W9, [X2], #1
        stub_words[10] = 0x3800_1429; // STRB W9, [X1], #1
        stub_words[11] = 0xD100_0463; // SUB X3, X3, #1
        stub_words[12] = 0xB5FF_FFA3; // CBNZ X3, -3
        stub_words[13] = 0xAA1F_03E0; // MOV X0, XZR
        stub_words[14] = 0xD65F_03C0; // RET

        stub_words[16] = 0xF940_0029; // LDR X9, [X1]
        stub_words[17] = 0xF900_00E9; // STR X9, [X7]
        stub_words[18] = 0x8B02_0129; // ADD X9, X9, X2
        stub_words[19] = 0xF900_0029; // STR X9, [X1]
        stub_words[20] = 0xAA1F_03E0; // MOV X0, XZR
        stub_words[21] = 0xD65F_03C0; // RET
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
        mem.write(
            ctx_addr + u64::from(CTX_OFF_MEM_ATOMIC_FN),
            &(stub_base + 0x40).to_le_bytes(),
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
        mem.write(ctx_addr + 8, &6u64.to_le_bytes()).unwrap();
        mem.write(ctx_addr + 16, &7u64.to_le_bytes()).unwrap();
        mem.write(ctx_addr + 32, &0x12_340u64.to_le_bytes()).unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_PSTATE), &0x4000_0000u64.to_le_bytes())
            .unwrap();

        assert_eq!(cpu.run_slice(&mut mem, 2000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 8);
        assert_eq!(read_u64(&mem, ctx_addr), 42);
        assert_eq!(read_u64(&mem, ctx_addr + 24), 84);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_SP)), 0x40_400);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PC)), 0x12_340);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_EXIT_REASON)), JIT_EXIT_OK);
    }

    #[test]
    fn self_hosting_oracle_rejects_misaligned_ret() {
        let guest_words: [u32; 2] = [0x9100_0400, 0xD65F_0080];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).unwrap();
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 10);
        mem.write(ctx_addr + 32, &0x12_342u64.to_le_bytes()).unwrap();
        assert_eq!(cpu.run_slice(&mut mem, 2000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 1);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PC)), 0x10_004);
        assert_eq!(
            read_u64(&mem, ctx_addr + u64::from(CTX_OFF_EXIT_REASON)),
            JIT_EXIT_MISALIGNED_PC
        );
    }

    #[test]
    fn self_hosting_oracle_executes_scalar_fp_fma_fcmp_and_preserves_host_fpcr_fpsr() {
        // FMOV S0, W0; FMOV S1, #1.0; FADD S2, S0, S1; FMADD S3, S2, S1, S0;
        // FCMP S3, S2; FMOV W1, S3
        let guest_words: [u32; 6] = [
            0x1E27_0000, // FMOV S0, W0 (2.0f)
            0x1E2E_1001, // FMOV S1, #1.0
            0x1E21_2802, // FADD S2, S0, S1 (= 3.0f)
            0x1F01_0043, // FMADD S3, S2, S1, S0 (= 3.0*1.0 + 2.0 = 5.0f)
            0x1E22_2060, // FCMP S3, S2 (5.0 > 3.0 => GT)
            0x1E26_0061, // FMOV W1, S3
        ];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).expect("must compile");
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 100);
        cpu.state.fpcr = 0x0000_0000;
        cpu.state.fpsr = 0x0000_0008; // host FPSR sentinel must survive exit
        mem.write(ctx_addr, &u64::from(2.0f32.to_bits()).to_le_bytes())
            .unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_FPSR), &0x0000_0001u32.to_le_bytes())
            .unwrap();

        assert_eq!(cpu.run_slice(&mut mem, 4000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 6);
        assert_eq!(read_u64(&mem, ctx_addr + 8) as u32, 5.0f32.to_bits());
        assert_eq!(read_u128(&mem, ctx_addr + u64::from(CTX_OFF_V + 2 * 16)), u128::from(3.0f32.to_bits()));
        assert_eq!(read_u32(&mem, ctx_addr + u64::from(CTX_OFF_FPSR)), 0x0000_0001);
        assert_eq!(cpu.state.fpsr, 0x0000_0008);
        // 5.0 > 3.0 sets C=1 (bit 29) and clears N/Z/V.
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_PSTATE)) & 0xF000_0000, 0x2000_0000);
    }

    #[test]
    fn self_hosting_oracle_executes_advsimd_and_str_ldr_q_across_call_spill() {
        let one = u128::from(1.0f32.to_bits());
        let vec_ones = one | (one << 32) | (one << 64) | (one << 96);
        let guest_words: [u32; 5] = [
            0x4E21_D402, // FADD V2.4S, V0.4S, V1.4S (= 2.0f x4)
            0x3D80_03E2, // STR  Q2, [SP, #0] (spills V regs & calls mem_write_fn)
            0x3DC0_03E3, // LDR  Q3, [SP, #0] (reloads V regs & loads Q3)
            0x4E23_CC44, // FMLA V4.4S, V2.4S, V3.4S (0 + 2*2 = 4.0f x4)
            0x4EA4_8485, // ADD  V5.4S, V4.4S, V4.4S (integer bit pattern add)
        ];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).expect("must compile");
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 100);
        mem.write(ctx_addr + u64::from(CTX_OFF_V), &vec_ones.to_le_bytes())
            .unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_V + 16), &vec_ones.to_le_bytes())
            .unwrap();

        assert_eq!(cpu.run_slice(&mut mem, 8000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 5);
        let two = u128::from(2.0f32.to_bits());
        let vec_twos = two | (two << 32) | (two << 64) | (two << 96);
        let four = u128::from(4.0f32.to_bits());
        let vec_fours = four | (four << 32) | (four << 64) | (four << 96);
        let doubled = u128::from(4.0f32.to_bits().wrapping_add(4.0f32.to_bits()));
        let vec_doubled = doubled | (doubled << 32) | (doubled << 64) | (doubled << 96);
        assert_eq!(read_u128(&mem, ctx_addr + u64::from(CTX_OFF_V + 3 * 16)), vec_twos);
        assert_eq!(read_u128(&mem, ctx_addr + u64::from(CTX_OFF_V + 4 * 16)), vec_fours);
        assert_eq!(read_u128(&mem, ctx_addr + u64::from(CTX_OFF_V + 5 * 16)), vec_doubled);
        assert_eq!(read_u128(&mem, 0x40_400), vec_twos);
    }

    #[test]
    fn jit_mem_atomic_handles_cas_swp_ldops_fault_and_smc() {
        let mut mem = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        mem.map(0x20_000, PAGE_SIZE, Permissions::READ_WRITE, Some(&100u32.to_le_bytes()))
            .unwrap();
        let mem_ptr = (&mut mem as *mut GuestMemory) as *mut core::ffi::c_void;
        let mut old = 0u64;

        // LDADD W1, W2, [X0] (100 + 23 = 123)
        let ldadd = 0xB821_0002u64;
        assert_eq!(jit_mem_atomic(mem_ptr, 0x20_000, 23, 0, ldadd, 0x10_000, 0x10_020, &mut old), 0);
        assert_eq!(old, 100);
        assert_eq!(read_u32(&mem, 0x20_000), 123);

        // SWP W1, W2, [X0] (123 -> 55)
        let swp = 0xB821_8002u64;
        assert_eq!(jit_mem_atomic(mem_ptr, 0x20_000, 55, 0, swp, 0x10_000, 0x10_020, &mut old), 0);
        assert_eq!(old, 123);
        assert_eq!(read_u32(&mem, 0x20_000), 55);

        // CASAL W1, W2, [X0]: mismatch then match
        let casal = 0x88E1_FC02u64;
        assert_eq!(jit_mem_atomic(mem_ptr, 0x20_000, 44, 99, casal, 0x10_000, 0x10_020, &mut old), 0);
        assert_eq!(old, 55);
        assert_eq!(read_u32(&mem, 0x20_000), 55);
        assert_eq!(jit_mem_atomic(mem_ptr, 0x20_000, 55, 99, casal, 0x10_000, 0x10_020, &mut old), 0);
        assert_eq!(old, 55);
        assert_eq!(read_u32(&mem, 0x20_000), 99);

        // SMC overlap returns 2; unmapped address returns 1.
        assert_eq!(jit_mem_atomic(mem_ptr, 0x20_000, 1, 0, ldadd, 0x20_000, 0x20_010, &mut old), 2);
        assert_eq!(jit_mem_atomic(mem_ptr, 0x99_000, 1, 0, ldadd, 0x10_000, 0x10_020, &mut old), 1);
    }

    #[test]
    fn self_hosting_oracle_executes_compiled_lse_ldadd() {
        // Guest: LDADD X1, X2, [X0] (0xF821_0002)
        let guest_words: [u32; 1] = [0xF821_0002];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).expect("must compile");
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 100);
        mem.write(0x40_100, &1000u64.to_le_bytes()).unwrap();
        mem.write(ctx_addr, &0x40_100u64.to_le_bytes()).unwrap();
        mem.write(ctx_addr + 8, &77u64.to_le_bytes()).unwrap();
        assert_eq!(cpu.run_slice(&mut mem, 4000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 1);
        assert_eq!(read_u64(&mem, ctx_addr + 16), 1000);
        assert_eq!(read_u64(&mem, 0x40_100), 1077);
    }

    #[test]
    fn self_hosting_oracle_executes_logical_imm_ext_add_div_shift_clz_and_tbnz_loop() {
        let guest_words: [u32; 6] = [
            0xB240_0FE0, // ORR  X0, XZR, #0xF
            0x927C_EC3F, // AND  SP, X1, #~0xF
            0x8B22_4BFF, // ADD  SP, SP, W2, UXTW #2
            0x9AC4_0823, // UDIV X3, X1, X4
            0x9AC0_2064, // LSLV X4, X3, X0
            0xDAC0_1085, // CLZ  X5, X4
        ];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).expect("must compile");
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 100);
        mem.write(ctx_addr + 8, &0x40_507u64.to_le_bytes()).unwrap(); // X1
        mem.write(ctx_addr + 16, &3u64.to_le_bytes()).unwrap(); // X2
        mem.write(ctx_addr + 32, &0x100u64.to_le_bytes()).unwrap(); // X4
        assert_eq!(cpu.run_slice(&mut mem, 4000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 6);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_SP)), 0x40_50C);
        let expected_x3 = 0x40_507u64 / 0x100u64;
        let expected_x4 = expected_x3 << 15;
        assert_eq!(read_u64(&mem, ctx_addr + 24), expected_x3);
        assert_eq!(read_u64(&mem, ctx_addr + 32), expected_x4);
        assert_eq!(read_u64(&mem, ctx_addr + 40), u64::from(expected_x4.leading_zeros()));

        // TBNZ self-loop: X0 starts at 6 (0b110), decrements until bit 2 clears (X0 == 3).
        let loop_words: [u32; 2] = [
            0xD100_0400, // SUB  X0, X0, #1
            0x3717_FFE0, // TBNZ X0, #2, .-4
        ];
        let loop_compiled = compile_block_to_arm64(0x10_000, &loop_words).expect("must compile");
        let (mut mem2, mut cpu2, ctx2) = setup_oracle(&loop_compiled.words, 0x40_400, 100);
        mem2.write(ctx2, &6u64.to_le_bytes()).unwrap();
        assert_eq!(cpu2.run_slice(&mut mem2, 4000), CpuExit::Halted);
        assert_eq!(cpu2.state.x[0], 6); // 3 iterations x 2 guest instructions
        assert_eq!(read_u64(&mem2, ctx2), 3);
    }

    #[test]
    fn self_hosting_oracle_executes_pre_post_ldur_stur_signed_and_reg_offset() {
        let guest_words: [u32; 6] = [
            0xF81F_0FFE, // STR   X30, [SP, #-16]!
            0xB81F_C001, // STUR  W1, [X0, #-4]
            0x3980_0002, // LDRSB X2, [X0, #0]
            0x79C0_0403, // LDRSH W3, [X0, #2]
            0xF861_7804, // LDR   X4, [X0, X1, LSL #3]
            0xF841_07FE, // LDR   X30, [SP], #16
        ];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).expect("must compile");
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 100);
        mem.write(ctx_addr, &0x40_200u64.to_le_bytes()).unwrap(); // X0
        mem.write(ctx_addr + 8, &2u64.to_le_bytes()).unwrap(); // X1
        mem.write(ctx_addr + 30 * 8, &0xDEAD_BEEF_CAFE_BABEu64.to_le_bytes())
            .unwrap(); // X30
        mem.write(0x40_200, &[0xFEu8]).unwrap(); // -2i8
        mem.write(0x40_202, &0xFFF0u16.to_le_bytes()).unwrap(); // -16i16
        mem.write(0x40_210, &0x1122_3344_5566_7788u64.to_le_bytes())
            .unwrap();
        assert_eq!(cpu.run_slice(&mut mem, 12_000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 6);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_SP)), 0x40_400);
        assert_eq!(read_u64(&mem, 0x40_3F0), 0xDEAD_BEEF_CAFE_BABE);
        assert_eq!(read_u32(&mem, 0x40_1FC), 2);
        assert_eq!(read_u64(&mem, ctx_addr + 16), (-2i64) as u64);
        assert_eq!(read_u64(&mem, ctx_addr + 24), 0xFFFF_FFF0);
        assert_eq!(read_u64(&mem, ctx_addr + 32), 0x1122_3344_5566_7788);
        assert_eq!(read_u64(&mem, ctx_addr + 30 * 8), 0xDEAD_BEEF_CAFE_BABE);
    }

    #[test]
    fn self_hosting_oracle_executes_simd_ldp_stp_q_and_literal_ldr() {
        let v0 = 0x0102_0304_0506_0708_090A_0B0C_0D0E_0F10u128;
        let v1 = 0xF1F2_F3F4_F5F6_F7F8_A1A2_A3A4_A5A6_A7A8u128;
        let guest_words: [u32; 4] = [
            0xADBF_07E0, // STP Q0, Q1, [SP, #-32]!
            0xACC1_0FE2, // LDP Q2, Q3, [SP], #32
            0x5800_0800, // LDR X0, +0x100 (0x40_108)
            0x1C00_0824, // LDR S4, +0x104 (0x40_110)
        ];
        let compiled = compile_block_to_arm64(0x40_000, &guest_words).expect("must compile");
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 100);
        mem.write(ctx_addr + u64::from(CTX_OFF_V), &v0.to_le_bytes())
            .unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_V + 16), &v1.to_le_bytes())
            .unwrap();
        mem.write(0x40_108, &0x0123_4567_89AB_CDEFu64.to_le_bytes())
            .unwrap();
        mem.write(0x40_110, &3.5f32.to_bits().to_le_bytes())
            .unwrap();
        assert_eq!(cpu.run_slice(&mut mem, 16_000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 4);
        assert_eq!(read_u64(&mem, ctx_addr + u64::from(CTX_OFF_SP)), 0x40_400);
        assert_eq!(read_u128(&mem, 0x40_3E0), v0);
        assert_eq!(read_u128(&mem, 0x40_3F0), v1);
        assert_eq!(read_u128(&mem, ctx_addr + u64::from(CTX_OFF_V + 2 * 16)), v0);
        assert_eq!(read_u128(&mem, ctx_addr + u64::from(CTX_OFF_V + 3 * 16)), v1);
        assert_eq!(read_u64(&mem, ctx_addr), 0x0123_4567_89AB_CDEF);
        assert_eq!(read_u128(&mem, ctx_addr + u64::from(CTX_OFF_V + 4 * 16)), u128::from(3.5f32.to_bits()));
    }

    #[test]
    fn self_hosting_oracle_hits_software_tlb_fastpath_without_trampoline_calls() {
        let guest_words: [u32; 4] = [
            0xF940_0001, // LDR X1, [X0, #0]
            0x9100_1421, // ADD X1, X1, #5
            0xF900_0401, // STR X1, [X0, #8]
            0x3DC0_0402, // LDR Q2, [X0, #16]
        ];
        let compiled = compile_block_to_arm64(0x10_000, &guest_words).expect("must compile");
        let (mut mem, mut cpu, ctx_addr) = setup_oracle(&compiled.words, 0x40_400, 100);
        let tlb_addr = 0x60_000u64;
        mem.map(tlb_addr, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let page_base = 0x40_000u64;
        let slot = ((page_base >> 12) as usize) & (JIT_TLB_ENTRIES - 1);
        let entry_addr = tlb_addr + (slot as u64) * 32;
        mem.write(entry_addr, &page_base.to_le_bytes()).unwrap();
        mem.write(entry_addr + 8, &page_base.to_le_bytes()).unwrap();
        mem.write(entry_addr + 16, &page_base.to_le_bytes()).unwrap();
        mem.write(entry_addr + 24, &page_base.to_le_bytes()).unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_TLB_PTR), &tlb_addr.to_le_bytes())
            .unwrap();
        // Poison trampoline pointers: any unintended slowpath fallback must fault immediately.
        let poison = 0xDEAD_0000u64;
        mem.write(ctx_addr + u64::from(CTX_OFF_MEM_READ_FN), &poison.to_le_bytes())
            .unwrap();
        mem.write(ctx_addr + u64::from(CTX_OFF_MEM_WRITE_FN), &poison.to_le_bytes())
            .unwrap();
        mem.write(ctx_addr, &0x40_100u64.to_le_bytes()).unwrap();
        mem.write(0x40_100, &40u64.to_le_bytes()).unwrap();
        let q_val = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00u128;
        mem.write(0x40_110, &q_val.to_le_bytes()).unwrap();

        assert_eq!(cpu.run_slice(&mut mem, 4000), CpuExit::Halted);
        assert_eq!(cpu.state.x[0], 4);
        assert_eq!(read_u64(&mem, ctx_addr + 8), 45);
        assert_eq!(read_u64(&mem, 0x40_108), 45);
        assert_eq!(read_u128(&mem, ctx_addr + u64::from(CTX_OFF_V + 2 * 16)), q_val);
        assert_eq!(
            read_u64(&mem, ctx_addr + u64::from(CTX_OFF_TLB_DIRTY_MASK)),
            1u64 << slot
        );
    }

    #[test]
    fn jit_tlb_fill_enforces_permissions_smc_32byte_and_dirty_version() {
        let mut mem = GuestMemory::new((PAGE_SIZE * 5) as u64).unwrap();
        let rw_page = 0x20_000u64;
        let ro_page = 0x21_000u64;
        let rwx_page = 0x22_000u64;
        let sparse_page = 0x23_000u64;
        mem.map(rw_page, PAGE_SIZE, Permissions::READ_WRITE, Some(&[7u8; 32]))
            .unwrap();
        mem.map(ro_page, PAGE_SIZE, Permissions::READ, Some(&[9u8; 16]))
            .unwrap();
        mem.map(
            rwx_page,
            PAGE_SIZE,
            Permissions { read: true, write: true, execute: true },
            Some(&[1u8; 16]),
        )
        .unwrap();
        mem.map(sparse_page, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        assert!(mem.jit_page_ptr(ro_page, false).is_some());
        assert!(mem.jit_page_ptr(ro_page, true).is_none());
        assert!(mem.jit_page_ptr(rwx_page, true).is_none());
        assert!(mem.jit_page_ptr(sparse_page, false).is_none());
        assert!(mem.jit_page_ptr(rw_page + 4, false).is_none());

        let mut tlb = [JitTlbEntry::EMPTY; JIT_TLB_ENTRIES];
        let mem_ptr = (&mut mem as *mut GuestMemory) as *mut core::ffi::c_void;
        let mut buf32 = [0u8; 32];
        assert_eq!(
            jit_mem_read_fill(mem_ptr, rw_page, buf32.as_mut_ptr(), 32, tlb.as_mut_ptr()),
            0
        );
        assert_eq!(buf32, [7u8; 32]);
        let rw_slot = ((rw_page >> 12) as usize) & (JIT_TLB_ENTRIES - 1);
        assert_eq!(tlb[rw_slot].read_page, rw_page);
        assert_eq!(tlb[rw_slot].write_page, u64::MAX);

        // Write populates write_page only when disjoint from executing block.
        let src32 = [0xABu8; 32];
        assert_eq!(
            jit_mem_write_fill(
                mem_ptr,
                rw_page,
                src32.as_ptr(),
                32,
                0x10_000,
                0x10_020,
                tlb.as_mut_ptr(),
            ),
            0
        );
        assert_eq!(tlb[rw_slot].write_page, rw_page);

        // Overlapping block write returns SMC (2) and never caches RWX page.
        assert_eq!(
            jit_mem_write_fill(
                mem_ptr,
                rwx_page,
                src32.as_ptr(),
                4,
                rwx_page,
                rwx_page + 16,
                tlb.as_mut_ptr(),
            ),
            2
        );
        let rwx_slot = ((rwx_page >> 12) as usize) & (JIT_TLB_ENTRIES - 1);
        assert_eq!(tlb[rwx_slot].write_page, u64::MAX);

        let rev_before = mem.read_revision(rw_page, 32).unwrap();
        mem.jit_bump_write_version(rw_page);
        assert_eq!(mem.read_revision(rw_page, 32).unwrap(), rev_before + 1);
    }
}
