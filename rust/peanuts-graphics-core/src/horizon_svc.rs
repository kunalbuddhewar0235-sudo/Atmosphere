//! Bounded Rust-owned Horizon SVC dispatch policy.
//!
//! This migrates the portable registry/context contract from the native
//! dispatcher. The base registry deliberately contains only two verified
//! terminal services; process-owned synchronization services remain disabled.

use std::collections::BTreeMap;

use crate::a64_cpu::{A64State, CpuExit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum HorizonSvcId {
    ExitProcess = 0x07,
    ExitThread = 0x0A,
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

pub fn abi_self_check() -> bool {
    core::mem::size_of::<GuestSvcContext>() == 96
        && core::mem::size_of::<GuestSvcResult>() == 8
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut state = A64State::default();
        state.pc = 0x2004;
        state.sp = 0x8000;
        state.pstate = 0x3C5;
        for index in 0..31 {
            state.x[index] = 0x100 + index as u64;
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
    fn abi_layout_matches_the_64_bit_static_library_contract() {
        assert!(abi_self_check());
        assert_eq!(core::mem::size_of::<GuestSvcContext>(), 96);
        assert_eq!(core::mem::size_of::<GuestSvcResult>(), 8);
    }
}
