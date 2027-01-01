//! Persistent Rust-owned guest process runtime.
//!
//! Joins the static AArch64 ELF loader, process-owned GuestMemory, per-thread
//! saved CPU contexts, the cooperative scheduler, and verified SVC dispatch.
//! This is a bounded bring-up runtime; authenticated Switch titles use the
//! separate verified Program NCA -> NPDM -> NSO coordinator path.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use crate::a64_cpu::A64State;
use crate::elf_loader::{load_static_elf64_aarch64, ElfLoadError, STACK_BASE, STACK_SIZE};
use crate::guest_memory::{MemoryError, Permissions};
use crate::guest_process::{GuestProcessError, GuestProcessSession, GuestProcessState, GuestThreadRecord, GuestThreadState};
use crate::guest_scheduler::{EnqueueResult, GuestRoundRobinScheduler, GuestSchedulerStep};
use crate::guest_sync_runtime::GuestSyncRuntime;
use crate::horizon_svc::{register_core_guest_svc_handlers, GuestSvcDispatcher};

pub const ABI_VERSION: u32 = 1;
pub const MAIN_THREAD_ID: u64 = 1;
pub const DEFAULT_THREAD_PRIORITY: i32 = 32;
pub const DEFAULT_IDEAL_CORE: i32 = 0;
static NEXT_DIAGNOSTIC_PROCESS_ID: AtomicU64 = AtomicU64::new(1u64 << 63);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestProcessRuntimeError {
    Loader(ElfLoadError),
    Process(GuestProcessError),
    Memory(MemoryError),
    SchedulerAdmission(EnqueueResult),
    InvalidThreadContext,
    ProcessNotTerminal,
    ProcessIdExhausted,
    ServiceRegistrationFailed,
    AddressSpaceUnavailable,
    Destroyed,
    InvariantFailure,
    AllocationFailure,
}
impl From<GuestProcessError> for GuestProcessRuntimeError {
    fn from(value: GuestProcessError) -> Self { Self::Process(value) }
}
impl From<MemoryError> for GuestProcessRuntimeError {
    fn from(value: MemoryError) -> Self { Self::Memory(value) }
}

/// One process owns its loaded ELF memory for every scheduled thread slice.
pub struct GuestProcessRuntime {
    process_id: u64,
    session: GuestProcessSession,
    scheduler: GuestRoundRobinScheduler,
    dispatcher: GuestSvcDispatcher,
    sync_runtime: GuestSyncRuntime,
    entry_point: u64,
    stack_pointer: u64,
    next_thread_id: u64,
    next_stack_base: u64,
    stack_ranges: HashMap<u64, (u64, u64)>,
    destroyed: bool,
}
impl GuestProcessRuntime {
    /// Load a bounded static ELF and transfer its memory into a persistent
    /// process before publishing the bootstrap thread.
    pub fn from_static_elf(image: &[u8], process_memory_budget: u64)
        -> Result<Self, GuestProcessRuntimeError>
    {
        let loaded = load_static_elf64_aarch64(image, process_memory_budget)
            .map_err(GuestProcessRuntimeError::Loader)?;
        let process_id = NEXT_DIAGNOSTIC_PROCESS_ID.try_update(
            Ordering::Relaxed, Ordering::Relaxed, |current| current.checked_add(1)
        ).map_err(|_| GuestProcessRuntimeError::ProcessIdExhausted)?;
        if process_id == 0 { return Err(GuestProcessRuntimeError::ProcessIdExhausted); }

        let entry_point = loaded.entry_point;
        let stack_pointer = loaded.stack_pointer;
        let mut stack_ranges = HashMap::new();
        stack_ranges.try_reserve(1)
            .map_err(|_| GuestProcessRuntimeError::AllocationFailure)?;
        stack_ranges.insert(MAIN_THREAD_ID, (STACK_BASE, stack_pointer));

        let mut session = GuestProcessSession::new();
        session.create(loaded.memory)?;
        session.bind_address_space_owner(process_id)?;
        session.begin_loading()?;
        session.finish_loading()?;
        session.add_thread(
            MAIN_THREAD_ID,
            A64State { pc: entry_point, sp: stack_pointer, ..A64State::default() },
            GuestThreadState::Ready,
            DEFAULT_THREAD_PRIORITY,
            DEFAULT_IDEAL_CORE,
        )?;

        let mut dispatcher = GuestSvcDispatcher::new();
        if !register_core_guest_svc_handlers(&mut dispatcher) {
            return Err(GuestProcessRuntimeError::ServiceRegistrationFailed);
        }
        let mut scheduler = GuestRoundRobinScheduler::new();
        match scheduler.enqueue_ready_thread(&session, MAIN_THREAD_ID) {
            EnqueueResult::Queued => {}
            failure => return Err(GuestProcessRuntimeError::SchedulerAdmission(failure)),
        }

        Ok(Self {
            process_id, session, scheduler, dispatcher,
            sync_runtime: GuestSyncRuntime::new(),
            entry_point, stack_pointer, next_thread_id: MAIN_THREAD_ID + 1,
            next_stack_base: STACK_BASE + STACK_SIZE,
            stack_ranges,
            destroyed: false,
        })
    }

    fn ensure_live(&self) -> Result<(), GuestProcessRuntimeError> {
        if self.destroyed { Err(GuestProcessRuntimeError::Destroyed) } else { Ok(()) }
    }

    fn validate_thread_context(&self, context: &A64State, ignore_thread_id: Option<u64>) -> Result<(), GuestProcessRuntimeError> {
        if context.pc & 3 != 0 || context.sp & 0xF != 0 || context.sp < 16 {
            return Err(GuestProcessRuntimeError::InvalidThreadContext);
        }
        let memory = self.session.address_space()
            .ok_or(GuestProcessRuntimeError::AddressSpaceUnavailable)?;
        let stack_base = context.sp.checked_sub(STACK_SIZE)
            .ok_or(GuestProcessRuntimeError::InvalidThreadContext)?;
        if stack_base % crate::guest_memory::PAGE_SIZE as u64 != 0
            || !memory.validate_execute(context.pc, 4)
            || !memory.validate_write(stack_base, usize::try_from(STACK_SIZE)
                .map_err(|_| GuestProcessRuntimeError::InvalidThreadContext)?)
        {
            return Err(GuestProcessRuntimeError::InvalidThreadContext);
        }
        // A live thread may not share any part of another thread's private
        // 1 MiB stack. The process runtime records stack leases explicitly,
        // keyed by thread ID, so thread records need not expose their map.
        if self.stack_ranges.iter().any(|(thread_id, (other_base, other_end))| {
            Some(*thread_id) != ignore_thread_id
                && stack_base < *other_end && *other_base < context.sp
        }) {
            return Err(GuestProcessRuntimeError::InvalidThreadContext);
        }
        Ok(())
    }

    /// Replace a quiescent Ready thread's complete architectural snapshot.
    pub fn update_ready_thread_context(&mut self, thread_id: u64, context: A64State)
        -> Result<(), GuestProcessRuntimeError>
    {
        self.ensure_live()?;
        self.validate_thread_context(&context, Some(thread_id))?;
        self.session.update_ready_thread_context(thread_id, context)?;
        Ok(())
    }

    /// Add a cooperative thread using the same process address space.
    /// Failed scheduler admission rolls the new record back before returning.
    pub fn add_ready_thread(&mut self, context: A64State, priority: i32, ideal_core_id: i32)
        -> Result<u64, GuestProcessRuntimeError>
    {
        self.ensure_live()?;
        if self.session.state() != GuestProcessState::Ready {
            return Err(GuestProcessRuntimeError::Process(GuestProcessError::InvalidState));
        }
        self.validate_thread_context(&context, None)?;
        let thread_id = self.next_thread_id;
        let next = thread_id.checked_add(1).ok_or(GuestProcessRuntimeError::InvariantFailure)?;
        let stack_top = context.sp;
        let stack_base = stack_top.checked_sub(STACK_SIZE)
            .ok_or(GuestProcessRuntimeError::InvalidThreadContext)?;
        self.stack_ranges.try_reserve(1)
            .map_err(|_| GuestProcessRuntimeError::AllocationFailure)?;
        self.session.add_thread(thread_id, context, GuestThreadState::Ready, priority, ideal_core_id)?;
        match self.scheduler.enqueue_ready_thread(&self.session, thread_id) {
            EnqueueResult::Queued => {
                self.next_thread_id = next;
                self.stack_ranges.insert(thread_id, (stack_base, stack_top));
                Ok(thread_id)
            }
            error => {
                self.session.remove_ready_thread(thread_id)
                    .map_err(|_| GuestProcessRuntimeError::InvariantFailure)?;
                Err(GuestProcessRuntimeError::SchedulerAdmission(error))
            }
        }
    }

    /// Allocate a private 1 MiB RW stack and add another thread at the ELF
    /// entry point. The stack mapping and thread/queue publication are one
    /// transaction; a failed admission unmaps the stack before returning.
    pub fn add_thread_with_private_stack(
        &mut self,
        priority: i32,
        ideal_core_id: i32,
    ) -> Result<u64, GuestProcessRuntimeError> {
        self.ensure_live()?;
        let stack_base = self.next_stack_base;
        let stack_top = stack_base.checked_add(STACK_SIZE)
            .ok_or(GuestProcessRuntimeError::InvariantFailure)?;
        let stack_size = usize::try_from(STACK_SIZE)
            .map_err(|_| GuestProcessRuntimeError::InvalidThreadContext)?;
        self.session.address_space_mut()
            .ok_or(GuestProcessRuntimeError::AddressSpaceUnavailable)?
            .map(stack_base, stack_size, Permissions::READ_WRITE, None)?;
        let context = A64State { pc: self.entry_point, sp: stack_top, ..A64State::default() };
        match self.add_ready_thread(context, priority, ideal_core_id) {
            Ok(thread_id) => {
                self.next_stack_base = stack_top;
                Ok(thread_id)
            }
            Err(error) => {
                let rollback = self.session.address_space_mut()
                    .ok_or(GuestProcessRuntimeError::AddressSpaceUnavailable)?
                    .unmap(stack_base);
                if rollback.is_err() { Err(GuestProcessRuntimeError::InvariantFailure) }
                else { Err(error) }
            }
        }
    }

    /// Execute one slice against process-owned memory, dispatching verified
    /// terminal/thread-query services and the existing event/wait runtime.
    pub fn run_next_slice(&mut self, instruction_budget: u64)
        -> Result<GuestSchedulerStep, GuestProcessRuntimeError>
    {
        self.ensure_live()?;
        let step = self.scheduler.run_next_slice_with_process_and_sync_services(
            &mut self.session, instruction_budget, &self.dispatcher, &mut self.sync_runtime
        );
        if step.disposition == crate::guest_scheduler::GuestSchedulerDisposition::ThreadExited {
            if let Some((stack_base, _)) = self.stack_ranges.remove(&step.thread_id) {
                self.session.address_space_mut()
                    .ok_or(GuestProcessRuntimeError::AddressSpaceUnavailable)?
                    .unmap(stack_base)?;
            }
        }
        Ok(step)
    }

    pub fn read_guest_memory(&self, address: u64, output: &mut [u8])
        -> Result<(), GuestProcessRuntimeError>
    {
        self.ensure_live()?;
        self.session.address_space()
            .ok_or(GuestProcessRuntimeError::AddressSpaceUnavailable)?
            .read(address, output)?;
        Ok(())
    }

    pub fn write_guest_memory(&mut self, address: u64, input: &[u8])
        -> Result<(), GuestProcessRuntimeError>
    {
        self.ensure_live()?;
        self.session.address_space_mut()
            .ok_or(GuestProcessRuntimeError::AddressSpaceUnavailable)?
            .write(address, input)?;
        Ok(())
    }

    pub fn register_thread_handle(&mut self, thread_id: u64)
        -> Result<u32, GuestProcessRuntimeError>
    {
        self.ensure_live()?;
        Ok(self.session.register_thread_handle(thread_id)?)
    }

    pub fn thread(&self, thread_id: u64) -> Option<&GuestThreadRecord> {
        if self.destroyed { None } else { self.session.thread(thread_id) }
    }
    pub fn process_state(&self) -> GuestProcessState { self.session.state() }
    pub fn process_id(&self) -> u64 { self.process_id }
    pub fn entry_point(&self) -> u64 { self.entry_point }
    pub fn stack_pointer(&self) -> u64 { self.stack_pointer }
    pub fn address_space_generation(&self) -> u64 { self.session.process_object_generation() }
    pub fn is_destroyed(&self) -> bool { self.destroyed }

    /// Stop a quiescent Ready process. Guest execution itself is synchronous
    /// within run_next_slice, so callers cannot race a currently running slice.
    pub fn request_stop(&mut self) -> Result<(), GuestProcessRuntimeError> {
        self.ensure_live()?;
        match self.session.state() {
            GuestProcessState::Stopped | GuestProcessState::Faulted => Ok(()),
            GuestProcessState::Ready => { self.session.request_stop()?; Ok(()) }
            _ => Err(GuestProcessRuntimeError::Process(GuestProcessError::InvalidState)),
        }
    }

    /// Release backing memory only after the process is terminal and the exact
    /// process owner is verified by GuestProcessSession.
    pub fn destroy_address_space(&mut self) -> Result<(), GuestProcessRuntimeError> {
        self.ensure_live()?;
        if !matches!(self.session.state(), GuestProcessState::Stopped | GuestProcessState::Faulted) {
            return Err(GuestProcessRuntimeError::ProcessNotTerminal);
        }
        self.session.release_address_space(self.process_id)?;
        self.session.reset();
        self.scheduler = GuestRoundRobinScheduler::new();
        self.sync_runtime.reset();
        self.stack_ranges.clear();
        self.destroyed = true;
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg(any(test, feature = "bringup-diagnostics"))]
pub struct RustGuestProcessRuntimeReport {
    pub abi_version: u32,
    pub status: i32,
    pub first_slice_disposition: i32,
    pub second_slice_disposition: i32,
    pub process_state: i32,
    pub reserved: u32,
    pub process_id: u64,
    pub address_space_generation: u64,
    pub entry_point: u64,
    pub stack_pointer: u64,
    pub result_x0: u64,
    pub persisted_data: u64,
    pub memory_region_count: u32,
    pub address_space_destroyed: u32,
}

#[cfg(any(test, feature = "bringup-diagnostics"))]
const PROCESS_SMOKE_IMAGE_BASE: u64 = 0x1_0000;
const PROCESS_SMOKE_DATA_BASE: u64 = 0x2_0000;

#[cfg(any(test, feature = "bringup-diagnostics"))]
fn controlled_process_smoke_elf() -> Vec<u8> {
    let mut image = vec![0u8; 0x2000];
    image[..4].copy_from_slice(b"\x7fELF");
    image[4] = 2;
    image[5] = 1;
    image[6] = 1;
    image[16..18].copy_from_slice(&2u16.to_le_bytes());
    image[18..20].copy_from_slice(&183u16.to_le_bytes());
    image[20..24].copy_from_slice(&1u32.to_le_bytes());
    image[24..32].copy_from_slice(&PROCESS_SMOKE_IMAGE_BASE.to_le_bytes());
    image[32..40].copy_from_slice(&64u64.to_le_bytes());
    image[52..54].copy_from_slice(&64u16.to_le_bytes());
    image[54..56].copy_from_slice(&56u16.to_le_bytes());
    image[56..58].copy_from_slice(&2u16.to_le_bytes());

    // RX PT_LOAD: MOVZ X2,#42; STR X2,[X1]; LDR X0,[X1]; SVC #7.
    image[64..68].copy_from_slice(&1u32.to_le_bytes());
    image[68..72].copy_from_slice(&5u32.to_le_bytes());
    image[72..80].copy_from_slice(&0x1000u64.to_le_bytes());
    image[80..88].copy_from_slice(&PROCESS_SMOKE_IMAGE_BASE.to_le_bytes());
    image[96..104].copy_from_slice(&16u64.to_le_bytes());
    image[104..112].copy_from_slice(&16u64.to_le_bytes());
    image[112..120].copy_from_slice(&(crate::guest_memory::PAGE_SIZE as u64).to_le_bytes());

    // RW zero-filled BSS/data PT_LOAD.
    image[120..124].copy_from_slice(&1u32.to_le_bytes());
    image[124..128].copy_from_slice(&6u32.to_le_bytes());
    image[128..136].copy_from_slice(&0x2000u64.to_le_bytes());
    image[136..144].copy_from_slice(&PROCESS_SMOKE_DATA_BASE.to_le_bytes());
    image[152..160].copy_from_slice(&0u64.to_le_bytes());
    image[160..168].copy_from_slice(&(crate::guest_memory::PAGE_SIZE as u64).to_le_bytes());
    image[168..176].copy_from_slice(&(crate::guest_memory::PAGE_SIZE as u64).to_le_bytes());

    for (index, instruction) in [0xD280_0542u32, 0xF900_0022, 0xF940_0020, 0xD400_00E1]
        .into_iter()
        .enumerate()
    {
        let offset = 0x1000 + index * 4;
        image[offset..offset + 4].copy_from_slice(&instruction.to_le_bytes());
    }
    image
}

#[cfg(any(test, feature = "bringup-diagnostics"))]
fn disposition_code(disposition: crate::guest_scheduler::GuestSchedulerDisposition) -> i32 {
    use crate::guest_scheduler::GuestSchedulerDisposition as D;
    match disposition {
        D::SliceBudgetYield => 1,
        D::ProcessStopped => 2,
        D::ProcessFaulted => 3,
        D::ThreadExited => 4,
        D::ThreadBlocked => 5,
        D::ServiceHandled => 6,
        _ => -1,
    }
}

#[cfg(any(test, feature = "bringup-diagnostics"))]
fn run_controlled_process_runtime_smoke() -> RustGuestProcessRuntimeReport {
    let mut report = RustGuestProcessRuntimeReport {
        abi_version: ABI_VERSION,
        status: -1,
        ..RustGuestProcessRuntimeReport::default()
    };
    let image = controlled_process_smoke_elf();
    let mut runtime = match GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024) {
        Ok(runtime) => runtime,
        Err(_) => { report.status = -2; return report; }
    };
    report.process_id = runtime.process_id();
    report.address_space_generation = runtime.address_space_generation();
    report.entry_point = runtime.entry_point();
    report.stack_pointer = runtime.stack_pointer();

    let mut context = A64State {
        pc: runtime.entry_point(),
        sp: runtime.stack_pointer(),
        ..A64State::default()
    };
    context.x[1] = PROCESS_SMOKE_DATA_BASE;
    if runtime.update_ready_thread_context(MAIN_THREAD_ID, context).is_err() {
        report.status = -3;
        return report;
    }

    let first = match runtime.run_next_slice(2) {
        Ok(step) => step,
        Err(_) => { report.status = -4; return report; }
    };
    report.first_slice_disposition = disposition_code(first.disposition);
    if first.disposition != crate::guest_scheduler::GuestSchedulerDisposition::SliceBudgetYield {
        report.status = -5;
        return report;
    }

    let mut bytes = [0u8; 8];
    if runtime.read_guest_memory(PROCESS_SMOKE_DATA_BASE, &mut bytes).is_err() {
        report.status = -6;
        return report;
    }
    report.persisted_data = u64::from_le_bytes(bytes);
    if report.persisted_data != 42 {
        report.status = -7;
        return report;
    }

    let second = match runtime.run_next_slice(2) {
        Ok(step) => step,
        Err(_) => { report.status = -8; return report; }
    };
    report.second_slice_disposition = disposition_code(second.disposition);
    if second.disposition != crate::guest_scheduler::GuestSchedulerDisposition::ProcessStopped {
        report.status = -9;
        return report;
    }
    report.process_state = runtime.process_state() as i32;
    report.memory_region_count = runtime.session.address_space()
        .map(|memory| memory.region_count() as u32)
        .unwrap_or(0);
    report.result_x0 = runtime.thread(MAIN_THREAD_ID).map(|thread| thread.context.x[0]).unwrap_or(0);
    if report.result_x0 != 42 || report.memory_region_count < 3 {
        report.status = -10;
        return report;
    }
    if runtime.destroy_address_space().is_err() {
        report.status = -11;
        return report;
    }
    report.address_space_destroyed = if runtime.is_destroyed() { 1 } else { 0 };
    if report.address_space_destroyed != 1 {
        report.status = -12;
        return report;
    }
    report.status = 0;
    report
}

/// Run a fixed synthetic non-user-title diagnostic through the process runtime.
/// This API is compiled only for tests or explicit bring-up diagnostic builds.
#[cfg(any(test, feature = "bringup-diagnostics"))]
pub unsafe fn peanuts_rust_guest_process_runtime_smoke(
    output: *mut RustGuestProcessRuntimeReport,
) -> i32 {
    if output.is_null() { return -1; }
    let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        run_controlled_process_runtime_smoke,
    )).unwrap_or_else(|_| RustGuestProcessRuntimeReport {
        abi_version: ABI_VERSION,
        status: -127,
        ..RustGuestProcessRuntimeReport::default()
    });
    let status = report.status;
    // SAFETY: the Rust caller supplies a writable report pointer.
    unsafe { output.write(report); }
    status
}

pub fn abi_self_check() -> bool {
    ABI_VERSION == 1 && MAIN_THREAD_ID == 1
        && DEFAULT_THREAD_PRIORITY == 32 && DEFAULT_IDEAL_CORE == 0
        && GuestProcessState::Faulted as u8 == 7
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::PAGE_SIZE;
    use crate::guest_scheduler::GuestSchedulerDisposition;
    const IMAGE_BASE: u64 = 0x1_0000;
    const DATA_BASE: u64 = 0x2_0000;

    fn put16(b: &mut [u8], o: usize, v: u16) { b[o..o+2].copy_from_slice(&v.to_le_bytes()); }
    fn put32(b: &mut [u8], o: usize, v: u32) { b[o..o+4].copy_from_slice(&v.to_le_bytes()); }
    fn put64(b: &mut [u8], o: usize, v: u64) { b[o..o+8].copy_from_slice(&v.to_le_bytes()); }

    fn fixture(instructions: &[u32]) -> Vec<u8> {
        assert!(!instructions.is_empty() && instructions.len() * 4 <= PAGE_SIZE);
        let mut image = vec![0u8; 0x2000];
        image[..4].copy_from_slice(b"\x7fELF");
        image[4] = 2; image[5] = 1; image[6] = 1;
        put16(&mut image, 16, 2); put16(&mut image, 18, 183); put32(&mut image, 20, 1);
        put64(&mut image, 24, IMAGE_BASE); put64(&mut image, 32, 64);
        put16(&mut image, 52, 64); put16(&mut image, 54, 56); put16(&mut image, 56, 2);
        // RX text.
        put32(&mut image, 64, 1); put32(&mut image, 68, 5);
        put64(&mut image, 72, 0x1000); put64(&mut image, 80, IMAGE_BASE);
        put64(&mut image, 96, (instructions.len() * 4) as u64);
        put64(&mut image, 104, (instructions.len() * 4) as u64);
        put64(&mut image, 112, PAGE_SIZE as u64);
        // RW zero-backed data/BSS.
        put32(&mut image, 120, 1); put32(&mut image, 124, 6);
        put64(&mut image, 128, 0x2000); put64(&mut image, 136, DATA_BASE);
        put64(&mut image, 152, 0); put64(&mut image, 160, PAGE_SIZE as u64);
        put64(&mut image, 168, PAGE_SIZE as u64);
        for (index, instruction) in instructions.iter().enumerate() {
            let off = 0x1000 + index * 4;
            image[off..off+4].copy_from_slice(&instruction.to_le_bytes());
        }
        image
    }
    fn context(runtime: &GuestProcessRuntime) -> A64State {
        A64State { pc: runtime.entry_point(), sp: runtime.stack_pointer(), ..A64State::default() }
    }

    #[test]
    fn diagnostic_report_keeps_its_layout() {
        assert_eq!(core::mem::size_of::<RustGuestProcessRuntimeReport>(), 80);
        assert_eq!(core::mem::offset_of!(RustGuestProcessRuntimeReport, process_id), 24);
        assert_eq!(core::mem::offset_of!(RustGuestProcessRuntimeReport, memory_region_count), 72);
    }

    #[test]
    fn controlled_smoke_elf_uses_the_standard_four_byte_magic() {
        let image = controlled_process_smoke_elf();
        assert_eq!(&image[..4], b"\x7fELF");
    }

    #[test]
    fn diagnostic_process_runtime_smoke_proves_persistent_memory_and_terminal_reclamation() {
        let report = run_controlled_process_runtime_smoke();
        assert_eq!(report.abi_version, ABI_VERSION);
        assert_eq!(report.status, 0);
        assert_eq!(report.first_slice_disposition, 1);
        assert_eq!(report.second_slice_disposition, 2);
        assert_eq!(report.process_state, GuestProcessState::Stopped as i32);
        assert_ne!(report.process_id, 0);
        assert_ne!(report.address_space_generation, 0);
        assert_eq!(report.persisted_data, 42);
        assert_eq!(report.result_x0, 42);
        assert_eq!(report.memory_region_count, 3);
        assert_eq!(report.address_space_destroyed, 1);
    }

    #[test]
    fn elf_memory_is_process_owned_and_persists_across_cpu_slices() {
        let image = fixture(&[0xD280_0542, 0xF900_0022, 0xF940_0020, 0xD400_00E1]);
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let mut initial = context(&runtime); initial.x[1] = DATA_BASE;
        runtime.update_ready_thread_context(MAIN_THREAD_ID, initial).unwrap();
        assert_eq!(runtime.run_next_slice(2).unwrap().disposition, GuestSchedulerDisposition::SliceBudgetYield);
        let mut bytes = [0u8; 8]; runtime.read_guest_memory(DATA_BASE, &mut bytes).unwrap();
        assert_eq!(u64::from_le_bytes(bytes), 42);
        assert_eq!(runtime.run_next_slice(2).unwrap().disposition, GuestSchedulerDisposition::ProcessStopped);
        assert_eq!(runtime.process_state(), GuestProcessState::Stopped);
        assert_eq!(runtime.thread(MAIN_THREAD_ID).unwrap().context.x[0], 42);
        assert_eq!(runtime.session.address_space().unwrap().region_count(), 3);
        runtime.destroy_address_space().unwrap();
        assert!(runtime.is_destroyed());
        assert_eq!(runtime.process_state(), GuestProcessState::Empty);
        assert!(matches!(runtime.read_guest_memory(DATA_BASE, &mut bytes), Err(GuestProcessRuntimeError::Destroyed)));
    }

    #[test]
    fn get_thread_id_svc_writes_typed_handle_identity_to_guest_memory() {
        let image = fixture(&[0xD400_04A1]); // SVC #0x25
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let handle = runtime.register_thread_handle(MAIN_THREAD_ID).unwrap();
        let mut initial = context(&runtime); initial.x[0] = DATA_BASE; initial.x[1] = u64::from(handle);
        runtime.update_ready_thread_context(MAIN_THREAD_ID, initial).unwrap();
        let step = runtime.run_next_slice(1).unwrap();
        assert_eq!(step.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(runtime.thread(MAIN_THREAD_ID).unwrap().context.x[0], 0);
        let mut bytes = [0u8; 8]; runtime.read_guest_memory(DATA_BASE, &mut bytes).unwrap();
        assert_eq!(u64::from_le_bytes(bytes), MAIN_THREAD_ID);
    }

    #[test]
    fn get_thread_priority_svc_writes_authenticated_session_priority() {
        let image = fixture(&[0xD400_0181]); // SVC #0x0C
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let handle = runtime.register_thread_handle(MAIN_THREAD_ID).unwrap();
        let mut initial = context(&runtime); initial.x[0] = DATA_BASE; initial.x[1] = u64::from(handle);
        runtime.update_ready_thread_context(MAIN_THREAD_ID, initial).unwrap();
        let step = runtime.run_next_slice(1).unwrap();
        assert_eq!(step.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(runtime.thread(MAIN_THREAD_ID).unwrap().context.x[0], 0);
        let mut bytes = [0u8; 4]; runtime.read_guest_memory(DATA_BASE, &mut bytes).unwrap();
        assert_eq!(i32::from_le_bytes(bytes), DEFAULT_THREAD_PRIORITY);
    }

    #[test]
    fn get_thread_priority_svc_rejects_handle_values_with_high_bits_set() {
        let image = fixture(&[0xD400_0181]); // SVC #0x0C
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let handle = runtime.register_thread_handle(MAIN_THREAD_ID).unwrap();
        let mut initial = context(&runtime);
        initial.x[0] = DATA_BASE;
        initial.x[1] = (1_u64 << 32) | u64::from(handle);
        runtime.update_ready_thread_context(MAIN_THREAD_ID, initial).unwrap();

        let step = runtime.run_next_slice(1).unwrap();
        assert_eq!(step.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            runtime.thread(MAIN_THREAD_ID).unwrap().context.x[0],
            crate::horizon_svc::HorizonThreadSvcResult::InvalidHandle as u64
        );
        let mut bytes = [0xA5; 4];
        runtime.read_guest_memory(DATA_BASE, &mut bytes).unwrap();
        assert_eq!(bytes, [0; 4]);
    }

    #[test]
    fn get_thread_id_svc_rejects_handle_values_with_high_bits_set() {
        let image = fixture(&[0xD400_04A1]); // SVC #0x25
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let handle = runtime.register_thread_handle(MAIN_THREAD_ID).unwrap();
        let mut initial = context(&runtime);
        initial.x[0] = DATA_BASE;
        initial.x[1] = (1_u64 << 32) | u64::from(handle);
        runtime.update_ready_thread_context(MAIN_THREAD_ID, initial).unwrap();

        let step = runtime.run_next_slice(1).unwrap();
        assert_eq!(step.disposition, GuestSchedulerDisposition::ServiceHandled);
        assert_eq!(
            runtime.thread(MAIN_THREAD_ID).unwrap().context.x[0],
            crate::horizon_svc::HorizonThreadSvcResult::InvalidHandle as u64
        );
        let mut bytes = [0xA5; 8];
        runtime.read_guest_memory(DATA_BASE, &mut bytes).unwrap();
        assert_eq!(bytes, [0; 8]);
    }

    #[test]
    fn memory_fault_is_terminal_and_address_space_releases_only_after_fault() {
        let image = fixture(&[0xF940_0020]); // LDR X0, [X1]
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let mut initial = context(&runtime); initial.x[1] = 0x9000_0000;
        runtime.update_ready_thread_context(MAIN_THREAD_ID, initial).unwrap();
        assert_eq!(runtime.run_next_slice(1).unwrap().disposition, GuestSchedulerDisposition::ProcessFaulted);
        assert_eq!(runtime.process_state(), GuestProcessState::Faulted);
        let thread = runtime.thread(MAIN_THREAD_ID).unwrap();
        assert_eq!(thread.state, GuestThreadState::Faulted);
        assert!(matches!(thread.last_exit.as_ref(), Some(crate::a64_cpu::CpuExit::Fault(_))));
        assert_eq!(thread.context.pc, runtime.entry_point());
        runtime.destroy_address_space().unwrap();
        assert!(runtime.is_destroyed());
    }

    #[test]
    fn additional_threads_have_independent_contexts_and_share_the_process_space() {
        let image = fixture(&[0xD503_201F, 0xD400_00E1]);
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let mut main = context(&runtime); main.x[0] = 11;
        runtime.update_ready_thread_context(MAIN_THREAD_ID, main).unwrap();
        let child_id = runtime.add_thread_with_private_stack(40, 1).unwrap();
        assert_eq!(child_id, 2);
        assert_eq!(runtime.thread(MAIN_THREAD_ID).unwrap().context.x[0], 11);
        assert_ne!(runtime.thread(child_id).unwrap().context.sp, runtime.thread(MAIN_THREAD_ID).unwrap().context.sp);
        assert_eq!(runtime.address_space_generation(), runtime.session.process_object_generation());
        assert_eq!(runtime.session.address_space().unwrap().region_count(), 4);
    }

    #[test]
    fn exited_thread_releases_only_its_private_stack_mapping() {
        let image = fixture(&[0xD400_0141]); // SVC #0x0A ExitThread
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let main_stack = STACK_BASE;
        let child_id = runtime.add_thread_with_private_stack(40, 1).unwrap();
        let child_stack = STACK_BASE + STACK_SIZE;
        assert_eq!(runtime.session.address_space().unwrap().region_count(), 4);

        let main_exit = runtime.run_next_slice(1).unwrap();
        assert_eq!(main_exit.disposition, GuestSchedulerDisposition::ThreadExited);
        assert_eq!(main_exit.thread_id, MAIN_THREAD_ID);
        assert_eq!(runtime.session.address_space().unwrap().region_count(), 3);
        assert!(!runtime.session.address_space().unwrap().validate_write(main_stack, 1));
        assert!(runtime.session.address_space().unwrap().validate_write(child_stack, 1));

        let child_exit = runtime.run_next_slice(1).unwrap();
        assert_eq!(child_exit.disposition, GuestSchedulerDisposition::ThreadExited);
        assert_eq!(child_exit.thread_id, child_id);
        assert_eq!(runtime.session.address_space().unwrap().region_count(), 2);
        assert!(!runtime.session.address_space().unwrap().validate_write(child_stack, 1));
        runtime.request_stop().unwrap();
        runtime.destroy_address_space().unwrap();
    }

    #[test]
    fn one_stack_cannot_be_shared_by_two_live_guest_threads() {
        let image = fixture(&[0xD503_201F]);
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let shared = context(&runtime);
        assert_eq!(
            runtime.add_ready_thread(shared, 40, 1),
            Err(GuestProcessRuntimeError::InvalidThreadContext)
        );
        assert_eq!(runtime.session.thread_count(), 1);
    }

    #[test]
    fn invalid_thread_context_does_not_publish_a_thread() {
        let image = fixture(&[0xD503_201F]);
        let mut runtime = GuestProcessRuntime::from_static_elf(&image, 8 * 1024 * 1024).unwrap();
        let mut child = context(&runtime); child.pc = 0x9000_0000;
        assert_eq!(runtime.add_ready_thread(child, 40, 1), Err(GuestProcessRuntimeError::InvalidThreadContext));
        assert_eq!(runtime.session.thread_count(), 1);
        assert_eq!(runtime.session.live_thread_count(), 1);
    }
}
