//! Pure-Rust AArch64 basic-block decode/dispatch cache.
//!
//! Eliminates repeated instruction fetch + cascading decode overhead inside
//! tight loops without introducing any C++/Dynarmic dependency, keeping memory
//! strictly bounded for Nothing Phone 3a (A059).
//!
//! Soundness invariants:
//! - Every cached block records `GuestMemory::read_revision(start_pc, byte_len)`.
//! - Re-entry validates the mapping revision before executing a single fast op.
//! - Fast-path stores (`STR`/`STP`) that overlap `[start_pc, end_pc)` break
//!   immediately so self-modifying code is never executed from stale decode.
//! - `Fallback` instructions delegate straight to `A64Cpu::execute_one` and
//!   break on exits, PC redirects, or faults.
//! - Branch instructions clear the CPU's exclusive reservation to match
//!   `A64Cpu::execute_one`.

use crate::a64_cpu::{condition_passed, shift_operand, sign_extend, width_mask, A64Cpu, CpuExit, CpuFault};
use crate::guest_memory::GuestMemory;
use std::collections::HashMap;

/// Maximum straight-line instructions packed into one cached block.
pub const MAX_BLOCK_LEN: usize = 64;
/// Hard cap on resident cached blocks (keeps cache compact on Nothing Phone 3a).
pub const MAX_CACHED_BLOCKS: usize = 4096;
/// Execution threshold at which a block is marked hot for future pure-Rust JIT lowering.
pub const HOT_BLOCK_THRESHOLD: u64 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BasicBlockCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub invalidations: u64,
    pub evictions: u64,
    pub fast_ops: u64,
    pub fallback_ops: u64,
    pub hot_blocks: u64,
    pub jit_blocks_compiled: u64,
    pub jit_ops: u64,
    pub jit_chain_jumps: u64,
    pub jit_mem_fault_exits: u64,
    pub jit_smc_exits: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BranchRegKind {
    Br,
    Blr,
    Ret,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodedInst {
    Nop,
    Adr {
        rd: u32,
        target: u64,
        next_pc: u64,
    },
    MovWide {
        rd: u32,
        imm: u64,
        lane_mask: u64,
        opc: u8, // 0=MOVN, 1=MOVZ, 2=MOVK
        is_64: bool,
        next_pc: u64,
    },
    AddSubImm {
        rd: u32,
        rn: u32,
        imm: u64,
        subtract: bool,
        set_flags: bool,
        is_64: bool,
        next_pc: u64,
    },
    AddSubReg {
        rd: u32,
        rn: u32,
        rm: u32,
        shift_type: u32,
        shift: u32,
        subtract: bool,
        set_flags: bool,
        is_64: bool,
        next_pc: u64,
    },
    LogicalReg {
        rd: u32,
        rn: u32,
        rm: u32,
        opc: u32,
        shift_type: u32,
        shift: u32,
        invert: bool,
        is_64: bool,
        next_pc: u64,
    },
    LdrStrImm {
        rt: u32,
        rn: u32,
        offset: u64,
        size: usize,
        is_load: bool,
        is_64: bool,
        next_pc: u64,
    },
    LdpStpSigned {
        rt1: u32,
        rt2: u32,
        rn: u32,
        offset: i64,
        size: usize,
        mode: u32,
        is_load: bool,
        opc: u32,
        next_pc: u64,
    },
    BranchImm {
        target: u64,
        link: bool,
        next_pc: u64,
    },
    BranchCond {
        cond: u32,
        target: u64,
        next_pc: u64,
    },
    CbzCbnz {
        rt: u32,
        target: u64,
        next_pc: u64,
        nonzero: bool,
        is_64: bool,
    },
    TbzTbnz {
        rt: u32,
        bit: u32,
        target: u64,
        next_pc: u64,
        nonzero: bool,
    },
    BranchReg {
        rn: u32,
        kind: BranchRegKind,
        next_pc: u64,
    },
    Svc {
        imm: u16,
        next_pc: u64,
    },
    Hlt {
        next_pc: u64,
    },
    Fallback {
        raw: u32,
        next_pc: u64,
        ends_block: bool,
    },
}

impl DecodedInst {
    fn is_terminator(self) -> bool {
        matches!(
            self,
            Self::BranchImm { .. }
                | Self::BranchCond { .. }
                | Self::CbzCbnz { .. }
                | Self::TbzTbnz { .. }
                | Self::BranchReg { .. }
                | Self::Svc { .. }
                | Self::Hlt { .. }
                | Self::Fallback { ends_block: true, .. }
        )
    }
}

use crate::a64_jit_arm64::{
    compile_block_to_arm64, jit_mem_atomic, jit_mem_read_fill, jit_mem_write_fill, JitContext,
    JitExecSlab, JitTlbEntry, JIT_EXIT_MEMORY_FAULT, JIT_EXIT_MISALIGNED_PC, JIT_EXIT_OK,
    JIT_EXIT_SMC_WRITE, JIT_SLAB_BYTES, JIT_TLB_ENTRIES,
};

type JitEntryFn = extern "C" fn(*mut JitContext, u64) -> u64;

struct CachedBlock {
    start_pc: u64,
    byte_len: usize,
    memory_version: u64,
    raw_words: Vec<u32>,
    insts: Vec<DecodedInst>,
    exec_count: u64,
    marked_hot: bool,
    jit_attempted: bool,
    jit_fn: Option<(JitEntryFn, bool)>, // (entry, clears_reservation_on_exit)
    chain_next_pc: Option<u64>,
}

pub struct A64BlockCache {
    blocks: HashMap<u64, CachedBlock>,
    insertion_order: Vec<u64>,
    jit_slab: Option<JitExecSlab>,
    tlb: Box<[JitTlbEntry; JIT_TLB_ENTRIES]>,
    last_executed_pc: Option<u64>,
    stats: BasicBlockCacheStats,
}

impl Default for A64BlockCache {
    fn default() -> Self {
        Self::new()
    }
}

impl A64BlockCache {
    pub fn new() -> Self {
        Self {
            blocks: HashMap::new(),
            insertion_order: Vec::new(),
            jit_slab: JitExecSlab::new(JIT_SLAB_BYTES),
            tlb: Box::new([JitTlbEntry::EMPTY; JIT_TLB_ENTRIES]),
            last_executed_pc: None,
            stats: BasicBlockCacheStats::default(),
        }
    }

    pub fn stats(&self) -> BasicBlockCacheStats {
        self.stats
    }

    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    pub fn clear(&mut self) {
        self.blocks.clear();
        self.insertion_order.clear();
        self.last_executed_pc = None;
        if let Some(slab) = self.jit_slab.as_mut() {
            slab.reset();
        }
    }

    /// Execute at most `instruction_budget` guest instructions using the
    /// revision-validated basic-block decode cache and optional ARM64 W^X JIT
    /// with direct multi-block chaining.
    pub fn run_slice(
        &mut self,
        cpu: &mut A64Cpu,
        memory: &mut GuestMemory,
        instruction_budget: u64,
    ) -> CpuExit {
        let mut remaining = instruction_budget;
        while remaining > 0 {
            let pc = cpu.state.pc;
            if pc & 3 != 0 {
                return CpuExit::Fault(CpuFault::MisalignedProgramCounter);
            }

            if let Some(prev_pc) = self.last_executed_pc {
                if prev_pc != pc {
                    if let Some(prev) = self.blocks.get_mut(&prev_pc) {
                        prev.chain_next_pc = Some(pc);
                    }
                }
            }

            let cache_hit = if let Some(block) = self.blocks.get(&pc) {
                match memory.read_revision(block.start_pc, block.byte_len) {
                    Ok(rev) if rev == block.memory_version => true,
                    _ => {
                        self.stats.invalidations = self.stats.invalidations.saturating_add(1);
                        false
                    }
                }
            } else {
                false
            };

            if !cache_hit {
                self.stats.misses = self.stats.misses.saturating_add(1);
                if self.blocks.remove(&pc).is_some() {
                    self.insertion_order.retain(|k| *k != pc);
                }
                let block = match Self::compile_block(pc, memory) {
                    Ok(b) => b,
                    Err(fault) => return CpuExit::Fault(fault),
                };
                if self.blocks.len() >= MAX_CACHED_BLOCKS {
                    self.evict_oldest_half();
                }
                self.insertion_order.push(pc);
                self.blocks.insert(pc, block);
            } else {
                self.stats.hits = self.stats.hits.saturating_add(1);
            }

            let mut jit_to_run: Option<(JitEntryFn, bool, u32)> = None;
            {
                let block = self.blocks.get_mut(&pc).expect("block just inserted or validated");
                block.exec_count = block.exec_count.saturating_add(1);
                if !block.marked_hot && block.exec_count >= HOT_BLOCK_THRESHOLD {
                    block.marked_hot = true;
                    self.stats.hot_blocks = self.stats.hot_blocks.saturating_add(1);
                }
                if block.marked_hot && !block.jit_attempted {
                    block.jit_attempted = true;
                    if let Some(slab) = self.jit_slab.as_mut() {
                        if let Some(compiled) = compile_block_to_arm64(block.start_pc, &block.raw_words) {
                            if let Some(entry) = slab.install(&compiled.words) {
                                block.jit_fn = Some((entry, compiled.clears_reservation_on_exit));
                                self.stats.jit_blocks_compiled =
                                    self.stats.jit_blocks_compiled.saturating_add(1);
                            }
                        }
                    }
                }
                if let Some((entry, clears_res)) = block.jit_fn {
                    jit_to_run = Some((entry, clears_res, block.insts.len() as u32));
                }
            }

            if let Some((mut entry, mut clears_res, guest_len)) = jit_to_run {
                if remaining >= u64::from(guest_len) {
                    let mut v_regs = [[0u64; 2]; 32];
                    for (i, slot) in v_regs.iter_mut().enumerate() {
                        if let Ok(raw) = cpu.state.v.read_raw(i) {
                            *slot = [raw as u64, (raw >> 64) as u64];
                        }
                    }
                    self.tlb.fill(JitTlbEntry::EMPTY);
                    let mut ctx = JitContext {
                        x: cpu.state.x,
                        sp: cpu.state.sp,
                        pc: cpu.state.pc,
                        pstate: u64::from(cpu.state.pstate),
                        executed: 0,
                        exit_reason: JIT_EXIT_OK,
                        mem_ptr: 0,
                        mem_read_fn: jit_mem_read_fill as *const () as usize as u64,
                        mem_write_fn: jit_mem_write_fill as *const () as usize as u64,
                        mem_atomic_fn: jit_mem_atomic as *const () as usize as u64,
                        v: v_regs,
                        fpcr: cpu.state.fpcr,
                        fpsr: cpu.state.fpsr,
                        tlb_ptr: self.tlb.as_mut_ptr() as usize as u64,
                        tlb_dirty_mask: 0,
                    };
                    let mut cur_pc = pc;
                    let mut any_clears_res = false;
                    let mut handled_exit: Option<CpuExit> = None;

                    loop {
                        ctx.exit_reason = JIT_EXIT_OK;
                        ctx.mem_ptr = (memory as *mut GuestMemory) as usize as u64;
                        let executed = entry(&mut ctx, remaining);
                        cpu.executed_instructions =
                            cpu.executed_instructions.saturating_add(executed);
                        self.stats.jit_ops = self.stats.jit_ops.saturating_add(executed);
                        remaining = remaining.saturating_sub(executed);
                        if clears_res && ctx.exit_reason == JIT_EXIT_OK {
                            any_clears_res = true;
                        }
                        self.last_executed_pc = Some(cur_pc);

                        match ctx.exit_reason {
                            JIT_EXIT_OK => {
                                if executed == 0 {
                                    break;
                                }
                                let next_pc = ctx.pc;
                                let chain_target = self
                                    .blocks
                                    .get(&cur_pc)
                                    .and_then(|b| b.chain_next_pc)
                                    .filter(|&t| t == next_pc);
                                if let Some(target_pc) = chain_target {
                                    if let Some(next_blk) = self.blocks.get(&target_pc) {
                                        if let Some((next_entry, next_clears)) = next_blk.jit_fn {
                                            let next_len = next_blk.insts.len() as u32;
                                            let rev_ok = memory
                                                .read_revision(next_blk.start_pc, next_blk.byte_len)
                                                .is_ok_and(|rev| rev == next_blk.memory_version);
                                            if rev_ok && remaining >= u64::from(next_len) {
                                                self.stats.jit_chain_jumps =
                                                    self.stats.jit_chain_jumps.saturating_add(1);
                                                cur_pc = target_pc;
                                                entry = next_entry;
                                                clears_res = next_clears;
                                                continue;
                                            }
                                        }
                                    }
                                }
                                break;
                            }
                            JIT_EXIT_MISALIGNED_PC => {
                                handled_exit =
                                    Some(CpuExit::Fault(CpuFault::MisalignedProgramCounter));
                                break;
                            }
                            JIT_EXIT_MEMORY_FAULT => {
                                self.stats.jit_mem_fault_exits =
                                    self.stats.jit_mem_fault_exits.saturating_add(1);
                                break;
                            }
                            JIT_EXIT_SMC_WRITE => {
                                self.stats.jit_smc_exits =
                                    self.stats.jit_smc_exits.saturating_add(1);
                                break;
                            }
                            _ => break,
                        }
                    }

                    let mut dirty = ctx.tlb_dirty_mask;
                    while dirty != 0 {
                        let slot = dirty.trailing_zeros() as usize;
                        dirty &= dirty - 1;
                        let write_page = self.tlb[slot].write_page;
                        if write_page != u64::MAX {
                            memory.jit_bump_write_version(write_page);
                        }
                    }
                    self.tlb.fill(JitTlbEntry::EMPTY);

                    cpu.state.x = ctx.x;
                    cpu.state.sp = ctx.sp;
                    cpu.state.pc = ctx.pc;
                    cpu.state.pstate = ctx.pstate as u32;
                    for (i, &[lo, hi]) in ctx.v.iter().enumerate() {
                        let _ = cpu.state.v.write_raw(i, u128::from(lo) | (u128::from(hi) << 64));
                    }
                    cpu.state.fpcr = ctx.fpcr;
                    cpu.state.fpsr = ctx.fpsr;
                    if any_clears_res {
                        cpu.clear_exclusive_state();
                    }
                    if let Some(exit) = handled_exit {
                        return exit;
                    }
                    if ctx.exit_reason == JIT_EXIT_MEMORY_FAULT {
                        // Re-execute exact faulting instruction via interpreter for typed MemoryError.
                        if let Ok(raw) = memory.fetch_u32(cpu.state.pc) {
                            match cpu.execute_one(memory, raw) {
                                Ok(Some(exit)) => {
                                    cpu.executed_instructions =
                                        cpu.executed_instructions.saturating_add(1);
                                    return exit;
                                }
                                Ok(None) => {
                                    cpu.executed_instructions =
                                        cpu.executed_instructions.saturating_add(1);
                                    remaining = remaining.saturating_sub(1);
                                    continue;
                                }
                                Err(fault) => return CpuExit::Fault(fault),
                            }
                        }
                    }
                    if ctx.exit_reason != JIT_EXIT_OK || ctx.executed > 0 {
                        continue;
                    }
                }
            }

            self.last_executed_pc = Some(pc);

            let block = self.blocks.get(&pc).expect("block present");
            let block_start = block.start_pc;
            let block_end = block_start.saturating_add(block.byte_len as u64);

            for inst in block.insts.iter().copied() {
                if remaining == 0 {
                    return CpuExit::SliceBudgetExhausted;
                }
                let (res, is_fast, may_have_written_code) =
                    execute_decoded(cpu, memory, inst, block_start, block_end);
                if is_fast {
                    self.stats.fast_ops = self.stats.fast_ops.saturating_add(1);
                } else {
                    self.stats.fallback_ops = self.stats.fallback_ops.saturating_add(1);
                }
                match res {
                    Ok(Some(exit)) => {
                        cpu.executed_instructions = cpu.executed_instructions.saturating_add(1);
                        return exit;
                    }
                    Ok(None) => {
                        cpu.executed_instructions = cpu.executed_instructions.saturating_add(1);
                        remaining -= 1;
                        if may_have_written_code {
                            break;
                        }
                    }
                    Err(fault) => return CpuExit::Fault(fault),
                }
            }
        }
        CpuExit::SliceBudgetExhausted
    }

    fn evict_oldest_half(&mut self) {
        let drop_count = self.insertion_order.len() / 2;
        if drop_count == 0 {
            return;
        }
        // Reset JIT slab and clear all stored entry pointers before removing blocks
        // so evicted slab space can be reclaimed with zero dangling function pointers.
        if let Some(slab) = self.jit_slab.as_mut() {
            slab.reset();
            for block in self.blocks.values_mut() {
                block.jit_fn = None;
                block.jit_attempted = false;
            }
        }
        for key in self.insertion_order.drain(..drop_count) {
            if self.blocks.remove(&key).is_some() {
                self.stats.evictions = self.stats.evictions.saturating_add(1);
            }
        }
    }

    fn compile_block(start_pc: u64, memory: &GuestMemory) -> Result<CachedBlock, CpuFault> {
        let first_rev = memory
            .read_revision(start_pc, 4)
            .map_err(CpuFault::Memory)?;
        let mut insts = Vec::with_capacity(16);
        let mut raw_words = Vec::with_capacity(16);
        let mut cur_pc = start_pc;

        while insts.len() < MAX_BLOCK_LEN {
            let byte_len_if_added = (insts.len() + 1) * 4;
            if !insts.is_empty() {
                // Keep every cached block within one contiguous GuestMemory region
                // so a single `read_revision` validates the entire block.
                match memory.read_revision(start_pc, byte_len_if_added) {
                    Ok(rev) if rev == first_rev => {}
                    _ => break,
                }
            }
            let raw = match memory.fetch_u32(cur_pc) {
                Ok(v) => v,
                Err(e) => {
                    if insts.is_empty() {
                        return Err(CpuFault::Memory(e));
                    }
                    break;
                }
            };
            let next_pc = match cur_pc.checked_add(4) {
                Some(v) => v,
                None => {
                    if insts.is_empty() {
                        return Err(CpuFault::AddressOverflow);
                    }
                    break;
                }
            };
            let decoded = decode_fast(raw, cur_pc, next_pc);
            let done = decoded.is_terminator();
            raw_words.push(raw);
            insts.push(decoded);
            cur_pc = next_pc;
            if done {
                break;
            }
        }

        let byte_len = insts.len() * 4;
        let memory_version = memory
            .read_revision(start_pc, byte_len)
            .map_err(CpuFault::Memory)?;
        Ok(CachedBlock {
            start_pc,
            byte_len,
            memory_version,
            raw_words,
            insts,
            exec_count: 0,
            marked_hot: false,
            jit_attempted: false,
            jit_fn: None,
            chain_next_pc: None,
        })
    }
}

fn decode_fast(instruction: u32, pc: u64, next_pc: u64) -> DecodedInst {
    if instruction == 0xD503_201F {
        return DecodedInst::Nop;
    }
    if instruction & 0xFFE0_001F == 0xD400_0001 {
        return DecodedInst::Svc {
            imm: ((instruction >> 5) & 0xFFFF) as u16,
            next_pc,
        };
    }
    if instruction == 0xD440_0000 {
        return DecodedInst::Hlt { next_pc };
    }
    if instruction & 0x7C00_0000 == 0x1400_0000 {
        let imm = sign_extend(u64::from(instruction & 0x03FF_FFFF), 26) * 4;
        let target = if imm >= 0 {
            pc.checked_add(imm as u64)
        } else {
            pc.checked_sub(imm.unsigned_abs())
        };
        if let Some(target) = target {
            return DecodedInst::BranchImm {
                target,
                link: (instruction & 0x8000_0000) != 0,
                next_pc,
            };
        }
        return DecodedInst::Fallback { raw: instruction, next_pc, ends_block: true };
    }
    if instruction & 0xFF00_0010 == 0x5400_0000 {
        let imm = sign_extend(u64::from((instruction >> 5) & 0x7FFFF), 19) * 4;
        let target = if imm >= 0 {
            pc.checked_add(imm as u64)
        } else {
            pc.checked_sub(imm.unsigned_abs())
        };
        if let Some(target) = target {
            return DecodedInst::BranchCond {
                cond: instruction & 0xF,
                target,
                next_pc,
            };
        }
        return DecodedInst::Fallback { raw: instruction, next_pc, ends_block: true };
    }
    if instruction & 0x7E00_0000 == 0x3400_0000 {
        let imm = sign_extend(u64::from((instruction >> 5) & 0x7FFFF), 19) * 4;
        let target = if imm >= 0 {
            pc.checked_add(imm as u64)
        } else {
            pc.checked_sub(imm.unsigned_abs())
        };
        if let Some(target) = target {
            return DecodedInst::CbzCbnz {
                rt: instruction & 0x1F,
                target,
                next_pc,
                nonzero: (instruction & (1 << 24)) != 0,
                is_64: (instruction >> 31) != 0,
            };
        }
        return DecodedInst::Fallback { raw: instruction, next_pc, ends_block: true };
    }
    if instruction & 0x7E00_0000 == 0x3600_0000 {
        let imm = sign_extend(u64::from((instruction >> 5) & 0x3FFF), 14) * 4;
        let target = if imm >= 0 {
            pc.checked_add(imm as u64)
        } else {
            pc.checked_sub(imm.unsigned_abs())
        };
        if let Some(target) = target {
            return DecodedInst::TbzTbnz {
                rt: instruction & 0x1F,
                bit: (((instruction >> 31) & 1) << 5) | ((instruction >> 19) & 0x1F),
                target,
                next_pc,
                nonzero: (instruction & (1 << 24)) != 0,
            };
        }
        return DecodedInst::Fallback { raw: instruction, next_pc, ends_block: true };
    }
    match instruction & 0xFFFF_FC1F {
        0xD61F_0000 => {
            return DecodedInst::BranchReg {
                rn: (instruction >> 5) & 0x1F,
                kind: BranchRegKind::Br,
                next_pc,
            };
        }
        0xD63F_0000 => {
            return DecodedInst::BranchReg {
                rn: (instruction >> 5) & 0x1F,
                kind: BranchRegKind::Blr,
                next_pc,
            };
        }
        0xD65F_0000 => {
            return DecodedInst::BranchReg {
                rn: (instruction >> 5) & 0x1F,
                kind: BranchRegKind::Ret,
                next_pc,
            };
        }
        _ => {}
    }
    if instruction & 0x1F00_0000 == 0x1000_0000 {
        let imm = (((instruction >> 5) & 0x7FFFF) << 2) | ((instruction >> 29) & 3);
        let disp = sign_extend(u64::from(imm), 21);
        let page_rel = (instruction & 0x8000_0000) != 0;
        let base = if page_rel { pc & !0xFFF } else { pc };
        let scaled = if page_rel {
            disp.checked_mul(4096)
        } else {
            Some(disp)
        };
        if let Some(scaled) = scaled {
            let target = if scaled >= 0 {
                base.checked_add(scaled as u64)
            } else {
                base.checked_sub(scaled.unsigned_abs())
            };
            if let Some(target) = target {
                return DecodedInst::Adr {
                    rd: instruction & 0x1F,
                    target,
                    next_pc,
                };
            }
        }
        return DecodedInst::Fallback { raw: instruction, next_pc, ends_block: false };
    }
    let mw = instruction & 0x7F80_0000;
    if mw == 0x1280_0000 || mw == 0x5280_0000 || mw == 0x7280_0000 {
        let is_64 = (instruction >> 31) != 0;
        let hw = (instruction >> 21) & 3;
        if is_64 || hw <= 1 {
            let shift = hw * 16;
            let opc = match mw {
                0x1280_0000 => 0,
                0x5280_0000 => 1,
                _ => 2,
            };
            return DecodedInst::MovWide {
                rd: instruction & 0x1F,
                imm: u64::from((instruction >> 5) & 0xFFFF) << shift,
                lane_mask: 0xFFFFu64 << shift,
                opc,
                is_64,
                next_pc,
            };
        }
    }
    if instruction & 0x1F00_0000 == 0x1100_0000 {
        let shift = if (instruction & (1 << 22)) != 0 { 12 } else { 0 };
        return DecodedInst::AddSubImm {
            rd: instruction & 0x1F,
            rn: (instruction >> 5) & 0x1F,
            imm: u64::from((instruction >> 10) & 0xFFF) << shift,
            subtract: (instruction & (1 << 30)) != 0,
            set_flags: (instruction & (1 << 29)) != 0,
            is_64: (instruction >> 31) != 0,
            next_pc,
        };
    }
    if instruction & 0x1F20_0000 == 0x0B00_0000 {
        let shift_type = (instruction >> 22) & 3;
        if (instruction & (1 << 21)) == 0 && shift_type != 3 {
            return DecodedInst::AddSubReg {
                rd: instruction & 0x1F,
                rn: (instruction >> 5) & 0x1F,
                rm: (instruction >> 16) & 0x1F,
                shift_type,
                shift: (instruction >> 10) & 0x3F,
                subtract: (instruction & (1 << 30)) != 0,
                set_flags: (instruction & (1 << 29)) != 0,
                is_64: (instruction >> 31) != 0,
                next_pc,
            };
        }
    }
    if instruction & 0x1F00_0000 == 0x0A00_0000 {
        return DecodedInst::LogicalReg {
            rd: instruction & 0x1F,
            rn: (instruction >> 5) & 0x1F,
            rm: (instruction >> 16) & 0x1F,
            opc: (instruction >> 29) & 3,
            shift_type: (instruction >> 22) & 3,
            shift: (instruction >> 10) & 0x3F,
            invert: (instruction & (1 << 21)) != 0,
            is_64: (instruction >> 31) != 0,
            next_pc,
        };
    }
    // Unsigned-immediate LDR/STR B/H/W/X (opc=0 STR, opc=1 LDR zero-ext).
    if instruction & 0x3B00_0000 == 0x3900_0000 && (instruction & (1 << 26)) == 0 {
        let opc = (instruction >> 22) & 3;
        if opc == 0 || opc == 1 {
            let size_log2 = (instruction >> 30) & 3;
            let size = 1usize << size_log2;
            let offset = u64::from((instruction >> 10) & 0xFFF) << size_log2;
            return DecodedInst::LdrStrImm {
                rt: instruction & 0x1F,
                rn: (instruction >> 5) & 0x1F,
                offset,
                size,
                is_load: opc == 1,
                is_64: size_log2 == 3,
                next_pc,
            };
        }
    }
    // LDP/STP W/X signed offset / pre / post (mode != 0).
    if instruction & 0x3A00_0000 == 0x2800_0000 && (instruction & (1 << 26)) == 0 {
        let opc = (instruction >> 30) & 3;
        let mode = (instruction >> 23) & 3;
        let is_load = (instruction & (1 << 22)) != 0;
        if opc != 3 && mode != 0 && !(opc == 1 && !is_load) {
            let size = if opc == 2 { 8usize } else { 4usize };
            if let Some(offset) =
                sign_extend(u64::from((instruction >> 15) & 0x7F), 7).checked_mul(size as i64)
            {
                let rt1 = instruction & 0x1F;
                let rt2 = (instruction >> 10) & 0x1F;
                let rn = (instruction >> 5) & 0x1F;
                let writeback = mode == 1 || mode == 3;
                if !(writeback && (rn == rt1 || rn == rt2)) && !(is_load && rt1 == rt2) {
                    return DecodedInst::LdpStpSigned {
                        rt1,
                        rt2,
                        rn,
                        offset,
                        size,
                        mode,
                        is_load,
                        opc,
                        next_pc,
                    };
                }
            }
        }
    }
    // Unknown / system / FP / AdvSIMD / LSE / exclusive ops delegate cleanly and end the block.
    DecodedInst::Fallback {
        raw: instruction,
        next_pc,
        ends_block: true,
    }
}

fn execute_decoded(
    cpu: &mut A64Cpu,
    memory: &mut GuestMemory,
    inst: DecodedInst,
    block_start: u64,
    block_end: u64,
) -> (Result<Option<CpuExit>, CpuFault>, bool, bool) {
    match inst {
        DecodedInst::Nop => {
            cpu.state.pc = cpu.state.pc.wrapping_add(4);
            (Ok(None), true, false)
        }
        DecodedInst::Adr { rd, target, next_pc } => {
            cpu.state.write_x(rd, target, true);
            cpu.state.pc = next_pc;
            (Ok(None), true, false)
        }
        DecodedInst::MovWide { rd, imm, lane_mask, opc, is_64, next_pc } => {
            let val = match opc {
                0 => !imm,
                1 => imm,
                _ => {
                    let prev = cpu.state.read_general(rd, is_64, false);
                    (prev & !lane_mask) | imm
                }
            };
            cpu.state.write_x(rd, val, is_64);
            cpu.state.pc = next_pc;
            (Ok(None), true, false)
        }
        DecodedInst::AddSubImm { rd, rn, imm, subtract, set_flags, is_64, next_pc } => {
            let left = cpu.state.read_general(rn, is_64, true);
            let res = cpu.state.arithmetic(left, imm, is_64, subtract, set_flags);
            cpu.state.write_general(rd, res, is_64, !set_flags);
            cpu.state.pc = next_pc;
            (Ok(None), true, false)
        }
        DecodedInst::AddSubReg {
            rd,
            rn,
            rm,
            shift_type,
            shift,
            subtract,
            set_flags,
            is_64,
            next_pc,
        } => {
            let left = cpu.state.read_general(rn, is_64, false);
            let right = cpu.state.read_general(rm, is_64, false);
            let Some((right, _)) = shift_operand(right, shift_type, shift, is_64) else {
                return (
                    Err(CpuFault::UnsupportedInstruction(0)),
                    true,
                    true,
                );
            };
            let res = cpu.state.arithmetic(left, right, is_64, subtract, set_flags);
            cpu.state.write_general(rd, res, is_64, false);
            cpu.state.pc = next_pc;
            (Ok(None), true, false)
        }
        DecodedInst::LogicalReg {
            rd,
            rn,
            rm,
            opc,
            shift_type,
            shift,
            invert,
            is_64,
            next_pc,
        } => {
            let left = cpu.state.read_general(rn, is_64, false);
            let right_src = cpu.state.read_general(rm, is_64, false);
            let Some((mut right, carry)) = shift_operand(right_src, shift_type, shift, is_64) else {
                return (Err(CpuFault::UnsupportedInstruction(0)), true, true);
            };
            let mask = width_mask(is_64);
            if invert {
                right = !right & mask;
            }
            let res = match opc {
                0 | 3 => left & right,
                1 => left | right,
                _ => left ^ right,
            } & mask;
            if opc == 3 {
                cpu.state.set_nzcv(res, carry, false, is_64);
            }
            cpu.state.write_general(rd, res, is_64, false);
            cpu.state.pc = next_pc;
            (Ok(None), true, false)
        }
        DecodedInst::LdrStrImm { rt, rn, offset, size, is_load, is_64, next_pc } => {
            let base = cpu.state.read_general(rn, true, true);
            let addr = match base.checked_add(offset) {
                Some(a) => a,
                None => return (Err(CpuFault::AddressOverflow), true, true),
            };
            let Some(end) = addr.checked_add(size as u64) else {
                return (Err(CpuFault::AddressOverflow), true, true);
            };
            if is_load {
                let mut bytes = [0u8; 8];
                if let Err(e) = memory.read(addr, &mut bytes[..size]) {
                    return (Err(CpuFault::Memory(e)), true, true);
                }
                cpu.state.write_general(rt, u64::from_le_bytes(bytes), is_64, false);
                cpu.state.pc = next_pc;
                (Ok(None), true, false)
            } else {
                let val = cpu.state.read_general(rt, is_64, false);
                if let Err(e) = memory.write(addr, &val.to_le_bytes()[..size]) {
                    return (Err(CpuFault::Memory(e)), true, true);
                }
                let wrote_code = addr < block_end && end > block_start;
                cpu.state.pc = next_pc;
                (Ok(None), true, wrote_code)
            }
        }
        DecodedInst::LdpStpSigned {
            rt1,
            rt2,
            rn,
            offset,
            size,
            mode,
            is_load,
            opc,
            next_pc,
        } => {
            let base = cpu.state.read_general(rn, true, true);
            let updated_base = if offset >= 0 {
                base.checked_add(offset as u64)
            } else {
                base.checked_sub(offset.unsigned_abs())
            };
            let Some(updated_base) = updated_base else {
                return (Err(CpuFault::AddressOverflow), true, true);
            };
            let addr = if mode == 1 { base } else { updated_base };
            let total_size = size * 2;
            let Some(end) = addr.checked_add(total_size as u64) else {
                return (Err(CpuFault::AddressOverflow), true, true);
            };
            let mut wrote_code = false;
            if is_load {
                let mut bytes = [0u8; 16];
                if let Err(e) = memory.read(addr, &mut bytes[..total_size]) {
                    return (Err(CpuFault::Memory(e)), true, true);
                }
                let mut b1 = [0u8; 8];
                let mut b2 = [0u8; 8];
                b1[..size].copy_from_slice(&bytes[..size]);
                b2[..size].copy_from_slice(&bytes[size..total_size]);
                let mut v1 = u64::from_le_bytes(b1);
                let mut v2 = u64::from_le_bytes(b2);
                if opc == 1 {
                    v1 = (v1 as u32 as i32 as i64) as u64;
                    v2 = (v2 as u32 as i32 as i64) as u64;
                }
                let dst64 = opc != 0;
                cpu.state.write_general(rt1, v1, dst64, false);
                cpu.state.write_general(rt2, v2, dst64, false);
            } else {
                let v1 = cpu.state.read_general(rt1, opc == 2, false);
                let v2 = cpu.state.read_general(rt2, opc == 2, false);
                let mut bytes = [0u8; 16];
                bytes[..size].copy_from_slice(&v1.to_le_bytes()[..size]);
                bytes[size..total_size].copy_from_slice(&v2.to_le_bytes()[..size]);
                if let Err(e) = memory.write(addr, &bytes[..total_size]) {
                    return (Err(CpuFault::Memory(e)), true, true);
                }
                wrote_code = addr < block_end && end > block_start;
            }
            if mode == 1 || mode == 3 {
                cpu.state.write_general(rn, updated_base, true, true);
            }
            cpu.state.pc = next_pc;
            (Ok(None), true, wrote_code)
        }
        DecodedInst::BranchImm { target, link, next_pc } => {
            if link {
                cpu.state.x[30] = next_pc;
            }
            cpu.state.pc = target;
            cpu.clear_exclusive_state();
            (Ok(None), true, true)
        }
        DecodedInst::BranchCond { cond, target, next_pc } => {
            if condition_passed(cond, cpu.state.pstate) {
                cpu.state.pc = target;
                cpu.clear_exclusive_state();
            } else {
                cpu.state.pc = next_pc;
            }
            (Ok(None), true, true)
        }
        DecodedInst::CbzCbnz { rt, target, next_pc, nonzero, is_64 } => {
            let val = cpu.state.read_general(rt, is_64, false);
            if if nonzero { val != 0 } else { val == 0 } {
                cpu.state.pc = target;
                cpu.clear_exclusive_state();
            } else {
                cpu.state.pc = next_pc;
            }
            (Ok(None), true, true)
        }
        DecodedInst::TbzTbnz { rt, bit, target, next_pc, nonzero } => {
            let val = cpu.state.read_general(rt, true, false);
            if ((val & (1u64 << bit)) != 0) == nonzero {
                cpu.state.pc = target;
                cpu.clear_exclusive_state();
            } else {
                cpu.state.pc = next_pc;
            }
            (Ok(None), true, true)
        }
        DecodedInst::BranchReg { rn, kind, next_pc } => {
            let target = cpu.state.read_general(rn, true, false);
            if target & 3 != 0 {
                return (Err(CpuFault::MisalignedProgramCounter), true, true);
            }
            if kind == BranchRegKind::Blr {
                cpu.state.x[30] = next_pc;
            }
            cpu.state.pc = target;
            cpu.clear_exclusive_state();
            (Ok(None), true, true)
        }
        DecodedInst::Svc { imm, next_pc } => {
            let raw = 0xD400_0001u32 | (u32::from(imm) << 5);
            let _ = next_pc;
            (cpu.execute_one(memory, raw), false, true)
        }
        DecodedInst::Hlt { .. } => (cpu.execute_one(memory, 0xD440_0000), false, true),
        DecodedInst::Fallback { raw, ends_block, .. } => {
            (cpu.execute_one(memory, raw), false, ends_block)
        }
    }
}

pub const fn abi_self_check() -> bool {
    MAX_BLOCK_LEN > 0 && MAX_CACHED_BLOCKS >= 2 && HOT_BLOCK_THRESHOLD > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{Permissions, PAGE_SIZE};

    #[test]
    fn matches_interpreter_on_tight_loop_and_marks_hot_blocks() {
        // Loop:
        //   0x10000: ADD X0, X0, #3   (0x9100_0C00)
        //   0x10004: SUBS X1, X1, #1  (0xF100_0421)
        //   0x10008: B.NE -8          (0x54FF_FFC1)
        //   0x1000C: HLT #0           (0xD440_0000)
        let words: [u32; 4] = [0x9100_0C00, 0xF100_0421, 0x54FF_FFC1, 0xD440_0000];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut mem_interp = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        let mut mem_cached = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        mem_interp.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code)).unwrap();
        mem_cached.map(0x10_000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code)).unwrap();

        let mut cpu_interp = A64Cpu::new(0x10_000, 0x10_800);
        let mut cpu_cached = A64Cpu::new(0x10_000, 0x10_800);
        cpu_interp.state.x[1] = 100;
        cpu_cached.state.x[1] = 100;

        let exit_i = cpu_interp.run_slice(&mut mem_interp, 1000);
        let mut cache = A64BlockCache::new();
        let exit_c = cache.run_slice(&mut cpu_cached, &mut mem_cached, 1000);

        assert_eq!(exit_i, CpuExit::Halted);
        assert_eq!(exit_c, CpuExit::Halted);
        assert_eq!(cpu_cached.state, cpu_interp.state);
        assert_eq!(cpu_cached.executed_instructions, cpu_interp.executed_instructions);
        assert_eq!(cpu_cached.state.x[0], 300);
        assert!(cache.stats().hits >= 99);
        assert!(cache.stats().hot_blocks >= 1);
        assert!(cache.stats().fast_ops >= 300);
    }

    #[test]
    fn invalidates_block_on_self_modifying_write() {
        // 0x10000: STR W1, [X0]  -> overwrites 0x10004 NOP with HLT #0
        // 0x10004: NOP           -> must execute updated HLT #0, not stale NOP
        // 0x10008: ADD X2, X2, #1
        // 0x1000C: HLT #0
        let words: [u32; 4] = [0xB900_0001, 0xD503_201F, 0x9100_0442, 0xD440_0000];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut mem = GuestMemory::new((PAGE_SIZE * 2) as u64).unwrap();
        mem.map(
            0x10_000,
            PAGE_SIZE,
            Permissions { read: true, write: true, execute: true },
            Some(&code),
        )
        .unwrap();
        let mut cpu = A64Cpu::new(0x10_000, 0x10_800);
        cpu.state.x[0] = 0x10_004;
        cpu.state.x[1] = 0xD440_0000; // HLT #0
        let mut cache = A64BlockCache::new();
        let exit = cache.run_slice(&mut cpu, &mut mem, 16);
        assert_eq!(exit, CpuExit::Halted);
        assert_eq!(cpu.state.x[2], 0); // ADD was never reached!
        assert_eq!(cpu.state.pc, 0x10_008);
    }
}
