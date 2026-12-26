//! Bounded Rust-owned Horizon SVC dispatch policy.
//!
//! This migrates the portable registry/context contract from the native
//! dispatcher. The base registry deliberately contains only two verified
//! terminal services; process-owned synchronization services remain disabled.

use std::collections::BTreeMap;

use crate::a64_cpu::{A64Cpu, A64State, CpuExit};
use crate::guest_handles::GuestHandleError;
use crate::guest_memory::GuestMemory;
use crate::guest_process::{
    GuestProcessError, GuestProcessSession, GuestProcessState, GuestThreadStartError,
    GuestThreadState,
};
use crate::guest_thread_create::{
    AuthenticatedGuestThreadCreatePolicy, GuestThreadCreateCapacity, GuestThreadCreateError,
    GuestThreadEntropySource, GuestThreadCreateRequest,
};
use crate::guest_thread_resources::GuestThreadResourceError;
use crate::guest_thread_transaction::{
    GuestThreadResourceManager, GuestThreadTransactionError,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum HorizonSvcId {
    SetHeapSize = 0x01,
    SetMemoryPermission = 0x02,
    SetMemoryAttribute = 0x03,
    MapMemory = 0x04,
    UnmapMemory = 0x05,
    QueryMemory = 0x06,
    ExitProcess = 0x07,
    CreateThread = 0x08,
    StartThread = 0x09,
    ExitThread = 0x0A,
    GetThreadPriority = 0x0C,
    MapSharedMemory = 0x13,
    UnmapSharedMemory = 0x14,
    CreateTransferMemory = 0x15,
    MapTransferMemory = 0x51,
    UnmapTransferMemory = 0x52,
    ConnectToNamedPort = 0x1F,
    SendSyncRequest = 0x21,
    GetThreadId = 0x25,
}


/// Source-verified result descriptions from Atmosphere's svc_results.hpp.
/// Result encoding is (description << 9) | module, with SVC module 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum HorizonMemorySvcResult {
    Success = 0,
    InvalidSize = (101 << 9) | 1,
    InvalidAddress = (102 << 9) | 1,
    InvalidCurrentMemory = (106 << 9) | 1,
    InvalidCombination = (116 << 9) | 1,
    OutOfResource = (103 << 9) | 1,
    OutOfMemory = (104 << 9) | 1,
    LimitReached = (132 << 9) | 1,
    InvalidMemoryRegion = (110 << 9) | 1,
    InvalidNewMemoryPermission = (108 << 9) | 1,
    InvalidPointer = (115 << 9) | 1,
}

/// Guest result values mirror GuestThreadSvcAbi::Result in
/// app/src/main/cpp/guest_thread_svc_handlers.h.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum HorizonThreadSvcResult {
    Success = 0,
    InvalidPriority = 0xE001,
    InvalidCoreId = 0xE201,
    InvalidHandle = 0xE401,
    InvalidPointer = 0xE601,
    OutOfHandles = 0xD201,
    OutOfResource = 0xCE01,
    InvalidState = 0xFA01,
    LimitReached = 0x10801,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct GuestSvcContext {
    pub thread_id: u64,
    pub pc: u64,
    pub sp: u64,
    pub pstate: u32,
    pub x: [u64; 8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GuestSvcDisposition {
    Handled = 0,
    ThreadExit = 1,
    ProcessExit = 2,
    Blocked = 3,
    Unsupported = 4,
    Invalid = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct GuestSvcResult {
    pub disposition: GuestSvcDisposition,
    pub svc_number: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestSvcHandlerError {
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuestCreateThreadFailure {
    Ordinary(HorizonThreadSvcResult),
    Fatal,
}

/// Mutable process-scoped state required by SVC 0x08. The policy is an opaque
/// capability derived from authenticated NPDM; entropy is injected by the
/// platform layer and must remain cryptographically secure.
pub struct GuestThreadSvcRuntime<'a> {
    resources: &'a mut GuestThreadResourceManager,
    policy: AuthenticatedGuestThreadCreatePolicy,
    entropy: &'a mut dyn GuestThreadEntropySource,
}

impl<'a> GuestThreadSvcRuntime<'a> {
    pub fn new(
        resources: &'a mut GuestThreadResourceManager,
        policy: AuthenticatedGuestThreadCreatePolicy,
        entropy: &'a mut dyn GuestThreadEntropySource,
    ) -> Self {
        Self { resources, policy, entropy }
    }

    pub fn policy_program_id(&self) -> u64 {
        self.policy.program_id()
    }

    /// Start a previously-created thread through its typed process handle.
    /// Queue admission is deliberately separate and remains scheduler-owned.
    pub fn start_created_thread(
        &mut self,
        process: &mut GuestProcessSession,
        handle: u32,
    ) -> Result<u64, GuestThreadStartError> {
        process.start_created_thread_from_handle(handle)
    }

    /// Reverse a StartThread transition when scheduler admission fails, then
    /// release the child's processor/TLR resources. The caller must stop the
    /// process after this method returns.
    pub fn rollback_started_thread_after_admission_failure(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        handle: u32,
    ) -> Result<(), GuestThreadTransactionError> {
        process.rollback_started_thread(thread_id)
            .map_err(GuestThreadTransactionError::Process)?;
        self.resources.retire_unstarted_thread_after_admission_failure(
            process, thread_id, handle,
        )
    }

    /// Retire the execution resources of one terminal thread. Open typed
    /// handle aliases are preserved until guest code closes them.
    pub fn retire_terminal_thread_resources(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
    ) -> Result<(), GuestThreadTransactionError> {
        self.resources.retire_terminal_thread_resources(process, thread_id)
    }

    /// Retire all terminal siblings after process exit or fault. Failed TLR
    /// releases remain in the resource registry for retry and keep their
    /// diagnostic thread lease until the retry succeeds.
    pub fn retire_terminal_process_resources(
        &mut self,
        process: &mut GuestProcessSession,
    ) -> Result<(), GuestThreadTransactionError> {
        if process.state() == GuestProcessState::Faulted {
            process.mark_remaining_threads_exited_after_fault()
                .map_err(GuestThreadTransactionError::Process)?;
        }
        let ids = process.thread_ids();
        let mut first_error = None;
        for id in ids {
            let terminal = process.thread(id).is_some_and(|record| {
                matches!(record.state, GuestThreadState::Exited | GuestThreadState::Faulted)
            });
            if terminal {
                if let Err(error) = self.resources.retire_terminal_thread_resources(process, id) {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Retry pending TLR unmaps outside the guest instruction loop.
    pub fn retry_pending_thread_resource_releases(
        &mut self,
        process: &mut GuestProcessSession,
    ) -> Result<usize, GuestThreadTransactionError> {
        self.resources.retry_pending_tlrs(process)
    }

    /// Dispatch CreateThread (SVC 0x08) against the exact running process.
    /// Register child resources first; output handle publication is the final
    /// fallible guest-memory operation in the successful path.
    pub fn dispatch_create_thread(
        &mut self,
        process: &mut GuestProcessSession,
        context: &mut GuestSvcContext,
    ) -> GuestSvcResult {
        // SVC registers are 64-bit. Reject non-canonical 32-bit arguments
        // instead of truncating high bits into otherwise-valid priorities/cores.
        // Preserve the verified ABI's core-before-priority error precedence.
        let requested_core = match u32::try_from(context.x[5]) {
            Ok(core) => core,
            Err(_) => {
                context.x[0] = HorizonThreadSvcResult::InvalidCoreId as u64;
                return GuestSvcResult {
                    disposition: GuestSvcDisposition::Handled,
                    svc_number: HorizonSvcId::CreateThread as u32,
                };
            }
        };
        let priority = match u32::try_from(context.x[4]) {
            Ok(priority) => priority,
            Err(_) => {
                context.x[0] = HorizonThreadSvcResult::InvalidPriority as u64;
                return GuestSvcResult {
                    disposition: GuestSvcDisposition::Handled,
                    svc_number: HorizonSvcId::CreateThread as u32,
                };
            }
        };
        let request = GuestThreadCreateRequest {
            output_handle_pointer: context.x[0],
            entry_pc: context.x[1],
            argument: context.x[2],
            stack_top: context.x[3],
            priority,
            requested_core,
        };

        let result = self.create_thread(process, context.thread_id, request);
        match result {
            Ok(()) => {
                context.x[0] = HorizonThreadSvcResult::Success as u64;
                GuestSvcResult {
                    disposition: GuestSvcDisposition::Handled,
                    svc_number: HorizonSvcId::CreateThread as u32,
                }
            }
            Err(GuestCreateThreadFailure::Ordinary(code)) => {
                context.x[0] = code as u64;
                GuestSvcResult {
                    disposition: GuestSvcDisposition::Handled,
                    svc_number: HorizonSvcId::CreateThread as u32,
                }
            }
            Err(GuestCreateThreadFailure::Fatal) => {
                // An incomplete rollback cannot be represented as an ordinary
                // SVC error. Stop the process rather than resume with leaked or
                // ambiguously-owned resources.
                context.x[0] = HorizonThreadSvcResult::InvalidState as u64;
                GuestSvcResult {
                    disposition: GuestSvcDisposition::ProcessExit,
                    svc_number: HorizonSvcId::CreateThread as u32,
                }
            }
        }
    }

    fn create_thread(
        &mut self,
        process: &mut GuestProcessSession,
        creator_thread_id: u64,
        request: GuestThreadCreateRequest,
    ) -> Result<(), GuestCreateThreadFailure> {
        // Core mask/sentinel is checked before priority, and both precede any
        // guest-memory or resource validation.
        let plan = self.policy.resolve(request)
            .map_err(|error| GuestCreateThreadFailure::Ordinary(
                map_guest_thread_create_error(error)
            ))?;

        if process.state() != GuestProcessState::Ready
            || process.authenticated_program_id() != Some(self.policy.program_id())
        {
            return Err(GuestCreateThreadFailure::Ordinary(
                HorizonThreadSvcResult::InvalidState
            ));
        }
        let memory = process.address_space().ok_or(
            GuestCreateThreadFailure::Ordinary(HorizonThreadSvcResult::InvalidState)
        )?;
        plan.validate_guest_memory(memory).map_err(|error| {
            GuestCreateThreadFailure::Ordinary(map_guest_thread_create_error(error))
        })?;

        let creator_ready = process.thread(creator_thread_id)
            .is_some_and(|record| record.state == GuestThreadState::Ready);
        if !creator_ready {
            return Err(GuestCreateThreadFailure::Ordinary(
                HorizonThreadSvcResult::InvalidState
            ));
        }

        plan.validate_capacity(GuestThreadCreateCapacity {
            processor_slots_in_use: self.resources.processor_slots_in_use(),
            open_handles: process.handle_count(),
        }).map_err(|error| {
            GuestCreateThreadFailure::Ordinary(map_guest_thread_create_error(error))
        })?;

        let child = self.resources.create_next_initialized_thread(
            process,
            creator_thread_id,
            plan,
            self.entropy,
        ).map_err(map_guest_thread_transaction_error)?;

        self.resources.publish_output_handle(process, plan, child)
            .map_err(map_guest_thread_transaction_error)?;
        Ok(())
    }
}

fn map_guest_thread_create_error(
    error: GuestThreadCreateError,
) -> HorizonThreadSvcResult {
    match error {
        GuestThreadCreateError::InvalidCoreId => HorizonThreadSvcResult::InvalidCoreId,
        GuestThreadCreateError::InvalidPriority => HorizonThreadSvcResult::InvalidPriority,
        GuestThreadCreateError::InvalidEntryPoint
        | GuestThreadCreateError::InvalidStackPointer
        | GuestThreadCreateError::InvalidOutputPointer => HorizonThreadSvcResult::InvalidPointer,
        GuestThreadCreateError::LimitReached => HorizonThreadSvcResult::LimitReached,
        GuestThreadCreateError::OutOfHandles => HorizonThreadSvcResult::OutOfHandles,
        GuestThreadCreateError::OutOfResource
        | GuestThreadCreateError::EntropyUnavailable => HorizonThreadSvcResult::OutOfResource,
    }
}

fn map_guest_thread_transaction_error(
    error: GuestThreadTransactionError,
) -> GuestCreateThreadFailure {
    use GuestCreateThreadFailure::{Fatal, Ordinary};
    match error {
        GuestThreadTransactionError::Preflight(error) => {
            Ordinary(map_guest_thread_create_error(error))
        }
        GuestThreadTransactionError::Process(GuestProcessError::Handle(
            GuestHandleError::OutOfHandles,
        )) => Ordinary(HorizonThreadSvcResult::OutOfHandles),
        GuestThreadTransactionError::Process(
            GuestProcessError::InvalidState
            | GuestProcessError::InvalidThreadState
            | GuestProcessError::ThreadNotFound
            | GuestProcessError::AddressSpaceNotOwned
            | GuestProcessError::AddressSpaceStillInUse
            | GuestProcessError::StaleThreadHandle
            | GuestProcessError::InvalidTransferMemory
            | GuestProcessError::InvalidTransferMemoryPermission,
        ) => Ordinary(HorizonThreadSvcResult::InvalidState),
        GuestThreadTransactionError::Process(
            GuestProcessError::InvalidCoreId,
        ) => Ordinary(HorizonThreadSvcResult::InvalidCoreId),
        GuestThreadTransactionError::Process(
            GuestProcessError::InvalidPriority,
        ) => Ordinary(HorizonThreadSvcResult::InvalidPriority),
        GuestThreadTransactionError::Process(
            GuestProcessError::Handle(_)
            | GuestProcessError::DuplicateThreadHandle
            | GuestProcessError::DuplicateProcessHandle
            | GuestProcessError::ThreadHasOpenHandles
            | GuestProcessError::ThreadResourcesNotRetired
            | GuestProcessError::InvalidThreadId
            | GuestProcessError::DuplicateThreadId
            | GuestProcessError::ThreadIncarnationExhausted
            | GuestProcessError::InvalidExit
            | GuestProcessError::InvalidProcessId,
        ) => Ordinary(HorizonThreadSvcResult::OutOfResource),
        GuestThreadTransactionError::Resource(
            GuestThreadResourceError::OutOfThreadResources
            | GuestThreadResourceError::ProcessorSlotsExhausted
            | GuestThreadResourceError::AllocationFailure
            | GuestThreadResourceError::InvalidCapacity,
        ) => Ordinary(HorizonThreadSvcResult::OutOfResource),
        GuestThreadTransactionError::Resource(
            GuestThreadResourceError::InvalidAddressSpace
            | GuestThreadResourceError::AddressSpaceMismatch
            | GuestThreadResourceError::InvalidThreadId
            | GuestThreadResourceError::DuplicateThreadId,
        ) => Ordinary(HorizonThreadSvcResult::InvalidState),
        GuestThreadTransactionError::Resource(
            GuestThreadResourceError::InvalidAddress
            | GuestThreadResourceError::InvalidProcessorSlot
            | GuestThreadResourceError::ReservationNotFound
            | GuestThreadResourceError::ReservationAlreadyAssigned
            | GuestThreadResourceError::ReleaseFailed
            | GuestThreadResourceError::InvariantFailure,
        ) => Fatal,
        GuestThreadTransactionError::RollbackIncomplete => Fatal,
    }
}


type GuestSvcHandler = Box<
    dyn Fn(&mut GuestSvcContext) -> Result<GuestSvcDisposition, GuestSvcHandlerError>
        + Send
        + Sync
        + 'static,
>;

struct Entry {
    evidence: String,
    handler: GuestSvcHandler,
}

/// Deterministic evidence-gated dispatcher with candidate-context rollback.
///
/// Rust static-library profiles use panic=abort. Handler failures must
/// therefore be reported with Result; this type does not claim panic recovery.
#[derive(Default)]
pub struct GuestSvcDispatcher {
    handlers: BTreeMap<u32, Entry>,
}

impl GuestSvcDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_verified<F>(&mut self, svc_number: u32, evidence: &str, handler: F) -> bool
    where
        F: Fn(&mut GuestSvcContext) -> Result<GuestSvcDisposition, GuestSvcHandlerError>
            + Send
            + Sync
            + 'static,
    {
        if svc_number > 0xFFFF
            || evidence.trim().is_empty()
            || self.handlers.contains_key(&svc_number)
        {
            return false;
        }

        self.handlers.insert(
            svc_number,
            Entry {
                evidence: evidence.to_owned(),
                handler: Box::new(handler),
            },
        );
        true
    }

    pub fn dispatch(&self, svc_number: u32, context: &mut GuestSvcContext) -> GuestSvcResult {
        if svc_number > 0xFFFF {
            return GuestSvcResult {
                disposition: GuestSvcDisposition::Invalid,
                svc_number,
            };
        }

        let Some(entry) = self.handlers.get(&svc_number) else {
            return GuestSvcResult {
                disposition: GuestSvcDisposition::Unsupported,
                svc_number,
            };
        };

        let mut candidate = context.clone();
        let disposition = match (entry.handler)(&mut candidate) {
            Ok(disposition) => disposition,
            Err(_) => GuestSvcDisposition::Invalid,
        };

        match disposition {
            GuestSvcDisposition::Handled
            | GuestSvcDisposition::ThreadExit
            | GuestSvcDisposition::ProcessExit
            | GuestSvcDisposition::Blocked => *context = candidate,
            GuestSvcDisposition::Unsupported | GuestSvcDisposition::Invalid => {}
        }

        GuestSvcResult {
            disposition,
            svc_number,
        }
    }

    pub fn has_verified_handler(&self, svc_number: u32) -> bool {
        self.handlers.contains_key(&svc_number)
    }

    pub fn verified_evidence(&self, svc_number: u32) -> Option<&str> {
        self.handlers.get(&svc_number).map(|entry| entry.evidence.as_str())
    }

    pub fn handler_count(&self) -> usize {
        self.handlers.len()
    }

    pub fn clear(&mut self) {
        self.handlers.clear();
    }
}

/// Register only the source-verified core terminal SVCs. Event, handle,
/// synchronization and address-arbitration SVCs need process-owned state.
pub fn register_core_guest_svc_handlers(dispatcher: &mut GuestSvcDispatcher) -> bool {
    if dispatcher.handler_count() != 0 {
        return false;
    }

    if !dispatcher.register_verified(
        HorizonSvcId::ExitProcess as u32,
        "Atmosphere svc_definition_macro.hpp: SVC 0x07 ExitProcess; libmesosphere/source/svc/kern_svc_process.cpp: ExitProcess64",
        |_| Ok(GuestSvcDisposition::ProcessExit),
    ) {
        return false;
    }

    if !dispatcher.register_verified(
        HorizonSvcId::ExitThread as u32,
        "Atmosphere svc_definition_macro.hpp: SVC 0x0A ExitThread; libmesosphere/source/svc/kern_svc_thread.cpp: ExitThread64",
        |_| Ok(GuestSvcDisposition::ThreadExit),
    ) {
        dispatcher.clear();
        return false;
    }

    true
}

/// Snapshot the thread/runtime identity and x0-x7 only for an actual SVC exit.
/// A64State.pc is the interpreter's saved resume PC at this boundary.
pub fn make_guest_svc_context(
    exit: &CpuExit,
    thread_id: u64,
    state: &A64State,
) -> Option<(u16, GuestSvcContext)> {
    let immediate = match exit {
        CpuExit::SupervisorCall { immediate } => *immediate,
        _ => return None,
    };

    let mut x = [0u64; 8];
    x.copy_from_slice(&state.x[..8]);

    Some((
        immediate,
        GuestSvcContext {
            thread_id,
            pc: state.pc,
            sp: state.sp,
            pstate: state.pstate,
            x,
        },
    ))
}

/// Result of one interpreter slice and its optional Horizon SVC dispatch.
///
/// The original CPU exit is retained so callers can distinguish SVC traps,
/// faults, halts and budget exhaustion. A present SVC result means that the
/// Rust dispatcher handled the SVC boundary (including explicit unsupported
/// or invalid outcomes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestSliceResult {
    pub cpu_exit: CpuExit,
    pub svc_result: Option<GuestSvcResult>,
}

/// Run one bounded Rust AArch64 slice and dispatch an actual SVC exit.
///
/// The dispatcher works on a candidate context. Only commit dispositions
/// (Handled, Blocked, ThreadExit and ProcessExit) are copied back to A64State.
/// Unsupported and Invalid outcomes leave all CPU registers as produced by
/// the interpreter's SVC trap, including its PC-after-SVC and EL1 syndrome.
pub fn run_guest_slice_with_svc_dispatch(
    cpu: &mut A64Cpu,
    memory: &mut GuestMemory,
    instruction_budget: u64,
    thread_id: u64,
    dispatcher: &GuestSvcDispatcher,
) -> GuestSliceResult {
    let cpu_exit = cpu.run_slice(memory, instruction_budget);
    let svc_result = make_guest_svc_context(&cpu_exit, thread_id, &cpu.state)
        .map(|(svc_number, mut context)| {
            let result = dispatcher.dispatch(u32::from(svc_number), &mut context);
            if matches!(
                result.disposition,
                GuestSvcDisposition::Handled
                    | GuestSvcDisposition::Blocked
                    | GuestSvcDisposition::ThreadExit
                    | GuestSvcDisposition::ProcessExit
            ) {
                cpu.state.x[..8].copy_from_slice(&context.x);
                cpu.state.pc = context.pc;
                cpu.state.sp = context.sp;
                cpu.state.pstate = context.pstate;
            }
            result
        });

    GuestSliceResult {
        cpu_exit,
        svc_result,
    }
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<GuestSvcContext>() == 96
        && core::mem::size_of::<GuestSvcResult>() == 8
        && HorizonSvcId::SetHeapSize as u32 == 0x01
        && HorizonSvcId::SetMemoryPermission as u32 == 0x02
        && HorizonMemorySvcResult::InvalidNewMemoryPermission as u32 == 0xD801
        && HorizonMemorySvcResult::OutOfResource as u32 == 0xCE01
        && HorizonMemorySvcResult::OutOfMemory as u32 == 0xD001
        && HorizonMemorySvcResult::LimitReached as u32 == 0x10801
        && HorizonSvcId::SetMemoryAttribute as u32 == 0x03
        && HorizonSvcId::MapMemory as u32 == 0x04
        && HorizonSvcId::UnmapMemory as u32 == 0x05
        && HorizonSvcId::QueryMemory as u32 == 0x06
        && HorizonMemorySvcResult::InvalidPointer as u32 == 0xE601
        && HorizonMemorySvcResult::InvalidMemoryRegion as u32 == 0xDC01
        && HorizonMemorySvcResult::InvalidSize as u32 == 0xCA01
        && HorizonMemorySvcResult::InvalidAddress as u32 == 0xCC01
        && HorizonMemorySvcResult::InvalidCurrentMemory as u32 == 0xD401
        && HorizonMemorySvcResult::InvalidCombination as u32 == 0xE801
        && HorizonSvcId::CreateThread as u32 == 0x08
        && HorizonSvcId::CreateTransferMemory as u32 == 0x15
        && HorizonSvcId::MapSharedMemory as u32 == 0x13
        && HorizonSvcId::UnmapSharedMemory as u32 == 0x14
        && HorizonSvcId::MapTransferMemory as u32 == 0x51
        && HorizonSvcId::UnmapTransferMemory as u32 == 0x52
        && HorizonSvcId::StartThread as u32 == 0x09
        && HorizonSvcId::GetThreadPriority as u32 == 0x0C
        && HorizonSvcId::GetThreadId as u32 == 0x25
        && HorizonThreadSvcResult::Success as u32 == 0
        && HorizonThreadSvcResult::InvalidPriority as u32 == 0xE001
        && HorizonThreadSvcResult::InvalidCoreId as u32 == 0xE201
        && HorizonThreadSvcResult::InvalidHandle as u32 == 0xE401
        && HorizonThreadSvcResult::InvalidPointer as u32 == 0xE601
        && HorizonThreadSvcResult::OutOfHandles as u32 == 0xD201
        && HorizonThreadSvcResult::OutOfResource as u32 == 0xCE01
        && HorizonThreadSvcResult::InvalidState as u32 == 0xFA01
        && HorizonThreadSvcResult::LimitReached as u32 == 0x10801
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_with_svc(svc_number: u16) -> GuestMemory {
        use crate::guest_memory::{Permissions, PAGE_SIZE};

        let mut memory = GuestMemory::new(PAGE_SIZE as u64).unwrap();
        let instruction = 0xD400_0001 | (u32::from(svc_number) << 5);
        memory
            .map(
                0x1000,
                PAGE_SIZE,
                Permissions::READ_EXECUTE,
                Some(&instruction.to_le_bytes()),
            )
            .unwrap();
        memory
    }

    #[test]
    fn guest_slice_runs_cpu_svc_dispatch_and_commits_only_guest_context() {
        let svc_number = 0x1234u16;
        let mut memory = memory_with_svc(svc_number);
        let mut cpu = A64Cpu::new(0x1000, 0x8000);
        cpu.state.x[0] = 10;
        cpu.state.x[1] = 32;
        cpu.state.x[8] = 0x8888;
        cpu.state.fpcr = 0x0100_0000;
        cpu.state.fpsr = 0x0000_0001;
        cpu.state.pstate = 0xA5A5_1357;
        let vectors_before = cpu.state.v.clone();

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(dispatcher.register_verified(
            u32::from(svc_number),
            "unit-test: Rust CPU-to-SVC integration fixture",
            |context| {
                context.x[0] = context.x[0].wrapping_add(context.x[1]);
                context.x[1] = 0;
                context.pc += 4;
                context.sp += 16;
                Ok(GuestSvcDisposition::Handled)
            }
        ));

        let result = run_guest_slice_with_svc_dispatch(
            &mut cpu,
            &mut memory,
            1,
            0xAABB_CCDD,
            &dispatcher,
        );
        assert_eq!(
            result.cpu_exit,
            CpuExit::SupervisorCall {
                immediate: svc_number
            }
        );
        assert_eq!(
            result.svc_result,
            Some(GuestSvcResult {
                disposition: GuestSvcDisposition::Handled,
                svc_number: u32::from(svc_number),
            })
        );

        assert_eq!(cpu.state.x[0], 42);
        assert_eq!(cpu.state.x[1], 0);
        assert_eq!(cpu.state.x[8], 0x8888);
        assert_eq!(cpu.state.pc, 0x1008);
        assert_eq!(cpu.state.sp, 0x8010);
        assert_eq!(cpu.state.pstate, 0xA5A5_1357);
        assert_eq!(cpu.state.fpcr, 0x0100_0000);
        assert_eq!(cpu.state.fpsr, 1);
        assert_eq!(cpu.state.v, vectors_before);
        // The exception snapshot belongs to the CPU trap, before HLE dispatch.
        assert_eq!(cpu.state.elr_el1, 0x1004);
        assert_eq!(cpu.state.spsr_el1, 0xA5A5_1357);
        assert_eq!(cpu.state.esr_el1, 0x5600_1234);
    }

    #[test]
    fn guest_slice_unsupported_svc_preserves_interpreter_context() {
        let svc_number = 0x1235u16;
        let mut memory = memory_with_svc(svc_number);
        let mut cpu = A64Cpu::new(0x1000, 0x8000);
        cpu.state.x[0] = 0x1111;
        cpu.state.x[7] = 0x7777;
        cpu.state.x[8] = 0x8888;
        cpu.state.sp = 0x9000;
        cpu.state.pstate = 0x5A5A_2468;

        let dispatcher = GuestSvcDispatcher::new();
        let result =
            run_guest_slice_with_svc_dispatch(&mut cpu, &mut memory, 1, 42, &dispatcher);

        assert_eq!(
            result.cpu_exit,
            CpuExit::SupervisorCall {
                immediate: svc_number
            }
        );
        assert_eq!(
            result.svc_result,
            Some(GuestSvcResult {
                disposition: GuestSvcDisposition::Unsupported,
                svc_number: u32::from(svc_number),
            })
        );
        // The interpreter advances past SVC and records ESR/ELR, but HLE must
        // not mutate guest registers for an unsupported service.
        assert_eq!(cpu.state.x[0], 0x1111);
        assert_eq!(cpu.state.x[7], 0x7777);
        assert_eq!(cpu.state.x[8], 0x8888);
        assert_eq!(cpu.state.pc, 0x1004);
        assert_eq!(cpu.state.sp, 0x9000);
        assert_eq!(cpu.state.pstate, 0x5A5A_2468);
        assert_eq!(cpu.state.elr_el1, 0x1004);
        assert_eq!(cpu.state.esr_el1, 0x5600_1235);
    }

    #[test]
    fn guest_slice_handler_error_rolls_back_cpu_context() {
        let svc_number = 0x1236u16;
        let mut memory = memory_with_svc(svc_number);
        let mut cpu = A64Cpu::new(0x1000, 0x8000);
        cpu.state.x[0] = 0xCAFE;
        cpu.state.x[1] = 0xBABE;
        cpu.state.sp = 0x9000;
        cpu.state.pstate = 0x1234_5678;

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(dispatcher.register_verified(
            u32::from(svc_number),
            "unit-test: handler rollback fixture",
            |context| {
                context.x[0] = 0;
                context.sp = 0;
                context.pstate = u32::MAX;
                Err(GuestSvcHandlerError::Failed)
            }
        ));

        let result =
            run_guest_slice_with_svc_dispatch(&mut cpu, &mut memory, 1, 7, &dispatcher);
        assert_eq!(
            result.svc_result,
            Some(GuestSvcResult {
                disposition: GuestSvcDisposition::Invalid,
                svc_number: u32::from(svc_number),
            })
        );
        assert_eq!(cpu.state.x[0], 0xCAFE);
        assert_eq!(cpu.state.x[1], 0xBABE);
        assert_eq!(cpu.state.sp, 0x9000);
        assert_eq!(cpu.state.pstate, 0x1234_5678);
        assert_eq!(cpu.state.pc, 0x1004);
    }

    #[test]
    fn guest_slice_dispatches_source_verified_terminal_svcs() {
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));

        for (svc, expected) in [
            (HorizonSvcId::ExitProcess, GuestSvcDisposition::ProcessExit),
            (HorizonSvcId::ExitThread, GuestSvcDisposition::ThreadExit),
        ] {
            let svc_number = svc as u16;
            let mut memory = memory_with_svc(svc_number);
            let mut cpu = A64Cpu::new(0x1000, 0x8000);
            let result = run_guest_slice_with_svc_dispatch(
                &mut cpu,
                &mut memory,
                1,
                0x55,
                &dispatcher,
            );

            assert_eq!(
                result.cpu_exit,
                CpuExit::SupervisorCall {
                    immediate: svc_number
                }
            );
            assert_eq!(
                result.svc_result,
                Some(GuestSvcResult {
                    disposition: expected,
                    svc_number: u32::from(svc_number),
                })
            );
            assert_eq!(cpu.state.pc, 0x1004);
        }
    }

    #[test]
    fn guest_slice_non_svc_exit_does_not_invoke_dispatcher() {
        let mut memory = GuestMemory::new(4096).unwrap();
        let mut cpu = A64Cpu::new(0x1000, 0x8000);
        let dispatcher = GuestSvcDispatcher::new();

        let result =
            run_guest_slice_with_svc_dispatch(&mut cpu, &mut memory, 0, 1, &dispatcher);
        assert_eq!(result.cpu_exit, CpuExit::SliceBudgetExhausted);
        assert_eq!(result.svc_result, None);
        assert_eq!(cpu.state.pc, 0x1000);
    }

    fn sample_context() -> GuestSvcContext {
        GuestSvcContext {
            thread_id: 0x1234,
            pc: 0x1004,
            sp: 0x7000,
            pstate: 0x3C5,
            x: [11, 31, 2, 3, 4, 5, 6, 7],
        }
    }

    #[test]
    fn core_registry_contains_only_two_verified_terminal_services() {
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        assert_eq!(dispatcher.handler_count(), 2);
        assert!(dispatcher.has_verified_handler(HorizonSvcId::ExitProcess as u32));
        assert!(dispatcher.has_verified_handler(HorizonSvcId::ExitThread as u32));
        // StartThread is process/session-dependent and is handled by the scheduler.
        assert!(!dispatcher.has_verified_handler(HorizonSvcId::StartThread as u32));
        assert!(dispatcher
            .verified_evidence(HorizonSvcId::ExitProcess as u32)
            .unwrap()
            .contains("ExitProcess64"));
        assert!(dispatcher
            .verified_evidence(HorizonSvcId::ExitThread as u32)
            .unwrap()
            .contains("ExitThread64"));

        for svc_number in [
            0x11, 0x12, 0x16, 0x17, 0x18, 0x19, 0x45, 0x1A, 0x1B, 0x1C, 0x1D, 0x34, 0x35,
        ] {
            let mut context = sample_context();
            let before = context.clone();
            let result = dispatcher.dispatch(svc_number, &mut context);
            assert_eq!(result.disposition, GuestSvcDisposition::Unsupported);
            assert_eq!(result.svc_number, svc_number);
            assert_eq!(context, before);
        }

        let mut process_context = sample_context();
        assert_eq!(
            dispatcher
                .dispatch(HorizonSvcId::ExitProcess as u32, &mut process_context)
                .disposition,
            GuestSvcDisposition::ProcessExit
        );
        let mut thread_context = sample_context();
        assert_eq!(
            dispatcher
                .dispatch(HorizonSvcId::ExitThread as u32, &mut thread_context)
                .disposition,
            GuestSvcDisposition::ThreadExit
        );
    }

    #[test]
    fn registration_requires_valid_svc_range_evidence_and_unique_ids() {
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(!dispatcher.register_verified(
            0x1_0000,
            "out of architectural range",
            |_| Ok(GuestSvcDisposition::Handled)
        ));
        assert!(!dispatcher.register_verified(
            0x10,
            "   ",
            |_| Ok(GuestSvcDisposition::Handled)
        ));
        assert!(dispatcher.register_verified(
            0x10,
            "unit-test: synthetic verified fixture",
            |_| Ok(GuestSvcDisposition::Handled)
        ));
        assert!(!dispatcher.register_verified(
            0x10,
            "duplicate fixture",
            |_| Ok(GuestSvcDisposition::Handled)
        ));
        assert_eq!(dispatcher.handler_count(), 1);
    }

    #[test]
    fn handled_dispatch_commits_candidate_and_preserves_x0_through_x7_abi() {
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(dispatcher.register_verified(
            0x10,
            "unit-test: x0-x7 ABI fixture",
            |context| {
                context.x[0] += context.x[1];
                context.x[1] = 0;
                context.pc += 4;
                Ok(GuestSvcDisposition::Handled)
            }
        ));

        let mut context = sample_context();
        let result = dispatcher.dispatch(0x10, &mut context);
        assert_eq!(result.disposition, GuestSvcDisposition::Handled);
        assert_eq!(result.svc_number, 0x10);
        assert_eq!(context.x[0], 42);
        assert_eq!(context.x[1], 0);
        assert_eq!(&context.x[2..], &[2, 3, 4, 5, 6, 7]);
        assert_eq!(context.pc, 0x1008);
        assert_eq!(context.thread_id, 0x1234);
        assert_eq!(context.sp, 0x7000);
        assert_eq!(context.pstate, 0x3C5);
    }

    #[test]
    fn unsupported_invalid_and_handler_errors_do_not_commit_state() {
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(dispatcher.register_verified(
            0x10,
            "unit-test: explicit unsupported rollback",
            |context| {
                context.x[0] = 0;
                context.sp = 0;
                Ok(GuestSvcDisposition::Unsupported)
            }
        ));
        assert!(dispatcher.register_verified(
            0x11,
            "unit-test: explicit invalid rollback",
            |context| {
                context.pstate = u32::MAX;
                Ok(GuestSvcDisposition::Invalid)
            }
        ));
        assert!(dispatcher.register_verified(
            0x12,
            "unit-test: handler error rollback",
            |context| {
                context.x[0] = 0xDEAD_BEEF;
                context.sp = 0xBAD0;
                context.pstate = u32::MAX;
                Err(GuestSvcHandlerError::Failed)
            }
        ));

        let mut context = sample_context();
        let before = context.clone();
        assert_eq!(
            dispatcher.dispatch(0x10, &mut context).disposition,
            GuestSvcDisposition::Unsupported
        );
        assert_eq!(context, before);
        assert_eq!(
            dispatcher.dispatch(0x11, &mut context).disposition,
            GuestSvcDisposition::Invalid
        );
        assert_eq!(context, before);
        assert_eq!(
            dispatcher.dispatch(0x12, &mut context).disposition,
            GuestSvcDisposition::Invalid
        );
        assert_eq!(context, before);
        assert_eq!(
            dispatcher.dispatch(0x1_0000, &mut context).disposition,
            GuestSvcDisposition::Invalid
        );
        assert_eq!(
            dispatcher.dispatch(0xFFFF, &mut context).disposition,
            GuestSvcDisposition::Unsupported
        );
        assert_eq!(context, before);
    }

    #[test]
    fn blocked_thread_exit_and_process_exit_are_distinct_commit_outcomes() {
        let mut dispatcher = GuestSvcDispatcher::new();
        for (svc, disposition) in [
            (0x20, GuestSvcDisposition::Blocked),
            (0x21, GuestSvcDisposition::ThreadExit),
            (0x22, GuestSvcDisposition::ProcessExit),
        ] {
            assert!(dispatcher.register_verified(
                svc,
                "unit-test: scheduler disposition fixture",
                move |context| {
                    context.x[0] = svc as u64;
                    Ok(disposition)
                }
            ));
        }

        for (svc, disposition) in [
            (0x20, GuestSvcDisposition::Blocked),
            (0x21, GuestSvcDisposition::ThreadExit),
            (0x22, GuestSvcDisposition::ProcessExit),
        ] {
            let mut context = sample_context();
            assert_eq!(dispatcher.dispatch(svc, &mut context).disposition, disposition);
            assert_eq!(context.x[0], svc as u64);
        }
    }

    #[test]
    fn make_context_snapshots_only_real_svc_exit_and_all_dispatch_registers() {
        let mut state = A64State {
            pc: 0x2004,
            sp: 0x8000,
            pstate: 0x3C5,
            ..A64State::default()
        };
        for (index, register) in state.x.iter_mut().enumerate() {
            *register = 0x100 + index as u64;
        }

        let (svc_number, context) = make_guest_svc_context(
            &CpuExit::SupervisorCall { immediate: 0x1234 },
            0xAABB_CCDD,
            &state,
        )
        .unwrap();
        assert_eq!(svc_number, 0x1234);
        assert_eq!(context.thread_id, 0xAABB_CCDD);
        assert_eq!(context.pc, 0x2004);
        assert_eq!(context.sp, 0x8000);
        assert_eq!(context.pstate, 0x3C5);
        assert_eq!(context.x, [0x100, 0x101, 0x102, 0x103, 0x104, 0x105, 0x106, 0x107]);
        assert!(make_guest_svc_context(&CpuExit::SliceBudgetExhausted, 1, &state).is_none());
        assert!(make_guest_svc_context(&CpuExit::Halted, 1, &state).is_none());
    }

    #[test]
    fn core_registry_does_not_replace_existing_handlers() {
        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(dispatcher.register_verified(
            0x20,
            "unit-test: pre-existing handler",
            |_| Ok(GuestSvcDisposition::Handled)
        ));
        assert!(!register_core_guest_svc_handlers(&mut dispatcher));
        assert_eq!(dispatcher.handler_count(), 1);
        assert!(dispatcher.has_verified_handler(0x20));
        assert!(!dispatcher.has_verified_handler(HorizonSvcId::ExitProcess as u32));
    }

    #[test]
    fn start_thread_svc_id_and_result_values_match_native_abi() {
        assert_eq!(HorizonSvcId::StartThread as u32, 0x09);
        assert_eq!(HorizonThreadSvcResult::Success as u32, 0);
        assert_eq!(HorizonThreadSvcResult::InvalidHandle as u32, 0xE401);
        assert_eq!(HorizonThreadSvcResult::InvalidState as u32, 0xFA01);
        assert!(abi_self_check());
    }

    #[test]
    fn abi_layout_matches_the_64_bit_static_library_contract() {
        assert!(abi_self_check());
        assert_eq!(core::mem::size_of::<GuestSvcContext>(), 96);
        assert_eq!(core::mem::size_of::<GuestSvcResult>(), 8);
    }
}
