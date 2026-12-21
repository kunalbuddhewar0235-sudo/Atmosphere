//! Pure Rust preflight and initial-context construction for Horizon CreateThread.
//!
//! This module deliberately does not allocate guest TLS or publish handles.
//! Those operations require a process-owned address-space/resource adapter.
//! The caller must supply an authenticated process policy and a cryptographic
//! entropy provider; absent either, CreateThread must fail closed.

use crate::a64_cpu::A64State;
use crate::npdm::AuthenticatedNpdmMetadata;

pub const GUEST_PROCESSOR_SLOT_LIMIT: usize = 64;
pub const GUEST_THREAD_HANDLE_LIMIT: usize = 1024;
pub const GUEST_THREAD_LOCAL_REGION_SIZE: u64 = 0x200;

pub trait GuestThreadCreateMemory {
    fn validate_execute(&self, address: u64, length: usize) -> bool;
    fn validate_write(&self, address: u64, length: usize) -> bool;
}

pub trait GuestThreadEntropySource {
    /// Fill the entire buffer from a cryptographically secure source.
    /// Implementations must return an error rather than fall back to a PRNG.
    fn fill_secure_random(&mut self, output: &mut [u8]) -> Result<(), ()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestThreadCreateRequest {
    pub output_handle_pointer: u64,
    pub entry_pc: u64,
    pub argument: u64,
    pub stack_top: u64,
    pub priority: u32,
    pub requested_core: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestThreadCreatePolicy {
    pub minimum_priority: u8,
    pub maximum_priority: u8,
    pub ideal_core: u8,
    pub allowed_core_mask: u8,
    /// ABI-supplied sentinel for "use process ideal core". It is deliberately
    /// supplied by the verified ABI adapter rather than guessed in this layer.
    pub ideal_core_sentinel: u32,
    pub virtual_core_count: u8,
}

/// Errors while turning an opaque authenticated NPDM capability into the
/// process thread policy used by CreateThread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthenticatedGuestThreadPolicyError {
    ProgramIdMismatch,
    InvalidAffinity,
}

/// A CreateThread policy that can only be constructed from successfully
/// authenticated NPDM metadata for the selected program. Its inner policy is
/// private so the SVC path cannot receive caller-invented affinity/priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthenticatedGuestThreadCreatePolicy {
    program_id: u64,
    policy: GuestThreadCreatePolicy,
}

impl AuthenticatedGuestThreadCreatePolicy {
    pub fn from_authenticated_npdm(
        metadata: &AuthenticatedNpdmMetadata,
        expected_program_id: u64,
    ) -> Result<Self, AuthenticatedGuestThreadPolicyError> {
        if expected_program_id == 0 || metadata.program_id() != expected_program_id {
            return Err(AuthenticatedGuestThreadPolicyError::ProgramIdMismatch);
        }
        let affinity = metadata.thread_affinity();
        let allowed_core_mask = u8::try_from(affinity.core_mask())
            .map_err(|_| AuthenticatedGuestThreadPolicyError::InvalidAffinity)?;
        let ideal_core = affinity.default_core_id();
        let minimum_priority = affinity.minimum_thread_priority();
        let maximum_priority = affinity.maximum_thread_priority();
        let main_priority = affinity.main_thread_priority();
        if allowed_core_mask == 0
            || allowed_core_mask & !0x0F != 0
            || ideal_core >= 4
            || allowed_core_mask & (1u8 << ideal_core) == 0
            || minimum_priority > maximum_priority
            || maximum_priority > 63
            || main_priority < minimum_priority
            || main_priority > maximum_priority
        {
            return Err(AuthenticatedGuestThreadPolicyError::InvalidAffinity);
        }
        Ok(Self {
            program_id: expected_program_id,
            policy: GuestThreadCreatePolicy {
                minimum_priority,
                maximum_priority,
                ideal_core,
                allowed_core_mask,
                // Native GuestThreadSvcAbi::IdealCoreUseProcessValue is -2.
                ideal_core_sentinel: (-2i32) as u32,
                virtual_core_count: 4,
            },
        })
    }

    pub fn program_id(&self) -> u64 {
        self.program_id
    }

    pub fn resolve(
        &self,
        request: GuestThreadCreateRequest,
    ) -> Result<GuestThreadCreatePlan, GuestThreadCreateError> {
        self.policy.resolve(request)
    }
}

/// The authenticated process profile applied to its first guest thread.
///
/// Unlike child CreateThread, the main thread inherits NPDM's
/// main_thread_priority and default_cpu_id. This opaque value can only be
/// created from authenticated NPDM metadata; callers cannot invent a core or
/// priority pair and pass it to the coordinator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthenticatedGuestMainThreadPolicy {
    program_id: u64,
    priority: u8,
    ideal_core: u8,
}

impl AuthenticatedGuestMainThreadPolicy {
    pub fn from_authenticated_npdm(
        metadata: &AuthenticatedNpdmMetadata,
        expected_program_id: u64,
    ) -> Result<Self, AuthenticatedGuestThreadPolicyError> {
        if expected_program_id == 0 || metadata.program_id() != expected_program_id {
            return Err(AuthenticatedGuestThreadPolicyError::ProgramIdMismatch);
        }
        let affinity = metadata.thread_affinity();
        let allowed_core_mask = u8::try_from(affinity.core_mask())
            .map_err(|_| AuthenticatedGuestThreadPolicyError::InvalidAffinity)?;
        let ideal_core = affinity.default_core_id();
        let minimum_priority = affinity.minimum_thread_priority();
        let maximum_priority = affinity.maximum_thread_priority();
        let priority = affinity.main_thread_priority();
        if allowed_core_mask == 0
            || allowed_core_mask & !0x0F != 0
            || ideal_core >= 4
            || allowed_core_mask & (1u8 << ideal_core) == 0
            || minimum_priority > maximum_priority
            || maximum_priority > 63
            || priority < minimum_priority
            || priority > maximum_priority
        {
            return Err(AuthenticatedGuestThreadPolicyError::InvalidAffinity);
        }
        Ok(Self {
            program_id: expected_program_id,
            priority,
            ideal_core,
        })
    }

    pub fn program_id(&self) -> u64 {
        self.program_id
    }

    pub fn priority(&self) -> u8 {
        self.priority
    }

    pub fn ideal_core(&self) -> u8 {
        self.ideal_core
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestThreadCreateCapacity {
    pub processor_slots_in_use: usize,
    pub open_handles: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestThreadCreatePlan {
    pub output_handle_pointer: u64,
    pub entry_pc: u64,
    pub argument: u64,
    pub aligned_stack_pointer: u64,
    pub priority: u8,
    pub resolved_core: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestThreadCreateError {
    InvalidCoreId,
    InvalidPriority,
    InvalidEntryPoint,
    InvalidStackPointer,
    InvalidOutputPointer,
    OutOfResource,
    LimitReached,
    OutOfHandles,
    EntropyUnavailable,
}

impl GuestThreadCreatePolicy {
    /// Validate native SVC argument policy. Core is intentionally checked
    /// before priority, matching GuestThreadSvcHandlers::CreateThread.
    pub fn resolve(
        self,
        request: GuestThreadCreateRequest,
    ) -> Result<GuestThreadCreatePlan, GuestThreadCreateError> {
        let resolved_core = if request.requested_core == self.ideal_core_sentinel {
            self.ideal_core
        } else {
            u8::try_from(request.requested_core)
                .map_err(|_| GuestThreadCreateError::InvalidCoreId)?
        };

        if self.virtual_core_count == 0
            || resolved_core >= self.virtual_core_count
            || resolved_core >= 8
            || (self.allowed_core_mask & (1u8 << resolved_core)) == 0
        {
            return Err(GuestThreadCreateError::InvalidCoreId);
        }

        if self.minimum_priority > self.maximum_priority
            || request.priority < u32::from(self.minimum_priority)
            || request.priority > u32::from(self.maximum_priority)
        {
            return Err(GuestThreadCreateError::InvalidPriority);
        }

        if request.entry_pc == 0 || (request.entry_pc & 0x3) != 0 {
            return Err(GuestThreadCreateError::InvalidEntryPoint);
        }
        let entry_pc = request.entry_pc & !1;
        let aligned_stack_pointer = request.stack_top & !0xF;
        if aligned_stack_pointer < 16 {
            return Err(GuestThreadCreateError::InvalidStackPointer);
        }

        Ok(GuestThreadCreatePlan {
            output_handle_pointer: request.output_handle_pointer,
            entry_pc,
            argument: request.argument,
            aligned_stack_pointer,
            priority: request.priority as u8,
            resolved_core,
        })
    }
}

impl GuestThreadCreatePlan {
    /// Validate code and initial stack memory without modifying guest memory.
    pub fn validate_guest_memory<M: GuestThreadCreateMemory>(
        self,
        memory: &M,
    ) -> Result<(), GuestThreadCreateError> {
        if !memory.validate_execute(self.entry_pc, 4) {
            return Err(GuestThreadCreateError::InvalidEntryPoint);
        }
        let Some(stack_frame_start) = self.aligned_stack_pointer.checked_sub(16) else {
            return Err(GuestThreadCreateError::InvalidStackPointer);
        };
        if !memory.validate_write(stack_frame_start, 16) {
            return Err(GuestThreadCreateError::InvalidStackPointer);
        }
        Ok(())
    }

    /// Check processor/handle capacity only after guest entry and initial
    /// stack memory have been validated, matching the native CreateThread
    /// argument/resource validation order.
    pub fn validate_capacity(
        self,
        capacity: GuestThreadCreateCapacity,
    ) -> Result<(), GuestThreadCreateError> {
        if capacity.processor_slots_in_use >= GUEST_PROCESSOR_SLOT_LIMIT {
            return Err(GuestThreadCreateError::LimitReached);
        }
        if capacity.open_handles >= GUEST_THREAD_HANDLE_LIMIT {
            return Err(GuestThreadCreateError::OutOfHandles);
        }
        Ok(())
    }

    /// Native code publishes the output handle only after thread resources have
    /// been created. Call this immediately before the final guest write.
    pub fn validate_output_handle_pointer<M: GuestThreadCreateMemory>(
        self,
        memory: &M,
    ) -> Result<(), GuestThreadCreateError> {
        if !memory.validate_write(self.output_handle_pointer, core::mem::size_of::<u32>()) {
            return Err(GuestThreadCreateError::InvalidOutputPointer);
        }
        Ok(())
    }

    /// Construct the initial AArch64 state. TLS allocation and the thread
    /// handle are caller-owned resources and are intentionally injected.
    pub fn build_initial_context<E: GuestThreadEntropySource + ?Sized>(
        self,
        creator: &A64State,
        thread_local_region_base: u64,
        entropy: &mut E,
    ) -> Result<A64State, GuestThreadCreateError> {
        if thread_local_region_base == 0
            || (thread_local_region_base % GUEST_THREAD_LOCAL_REGION_SIZE) != 0
        {
            return Err(GuestThreadCreateError::OutOfResource);
        }

        let mut random = [0u8; core::mem::size_of::<u64>()];
        entropy
            .fill_secure_random(&mut random)
            .map_err(|_| GuestThreadCreateError::EntropyUnavailable)?;
        let cfi_value = u64::from_le_bytes(random) | 1;

        let mut state = A64State::default();
        state.pc = self.entry_pc;
        state.sp = self.aligned_stack_pointer;
        state.x[0] = self.argument;
        state.x[18] = cfi_value;
        state.fpcr = creator.fpcr;
        state.fpsr = creator.fpsr;
        state.tpidrro_el0 = thread_local_region_base;
        Ok(state)
    }

    pub fn abi_self_check() -> bool {
        GUEST_PROCESSOR_SLOT_LIMIT == 64
            && GUEST_THREAD_HANDLE_LIMIT == 1024
            && GUEST_THREAD_LOCAL_REGION_SIZE == 0x200
            && (-2i32) as u32 == 0xFFFF_FFFE
            && core::mem::size_of::<GuestThreadCreateRequest>() == 40
            && core::mem::size_of::<GuestThreadCreateCapacity>() == 16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct TestMemory {
        executable_start: u64,
        executable_end: u64,
        writable_start: u64,
        writable_end: u64,
    }

    impl GuestThreadCreateMemory for TestMemory {
        fn validate_execute(&self, address: u64, length: usize) -> bool {
            address >= self.executable_start
                && address.checked_add(length as u64)
                    .is_some_and(|end| end <= self.executable_end)
        }

        fn validate_write(&self, address: u64, length: usize) -> bool {
            address >= self.writable_start
                && address.checked_add(length as u64)
                    .is_some_and(|end| end <= self.writable_end)
        }
    }

    struct DeterministicEntropy([u8; 8]);

    impl GuestThreadEntropySource for DeterministicEntropy {
        fn fill_secure_random(&mut self, output: &mut [u8]) -> Result<(), ()> {
            if output.len() != self.0.len() {
                return Err(());
            }
            output.copy_from_slice(&self.0);
            Ok(())
        }
    }

    struct FailedEntropy;

    impl GuestThreadEntropySource for FailedEntropy {
        fn fill_secure_random(&mut self, _output: &mut [u8]) -> Result<(), ()> {
            Err(())
        }
    }

    fn policy() -> GuestThreadCreatePolicy {
        GuestThreadCreatePolicy {
            minimum_priority: 10,
            maximum_priority: 40,
            ideal_core: 2,
            allowed_core_mask: 0b0101,
            ideal_core_sentinel: 0xFFFF_FFFE,
            virtual_core_count: 4,
        }
    }

    fn request() -> GuestThreadCreateRequest {
        GuestThreadCreateRequest {
            output_handle_pointer: 0x3000,
            entry_pc: 0x1000,
            argument: 0xCAFE,
            stack_top: 0x900F,
            priority: 20,
            requested_core: 0xFFFF_FFFE,
        }
    }

    fn capacity() -> GuestThreadCreateCapacity {
        GuestThreadCreateCapacity {
            processor_slots_in_use: 1,
            open_handles: 1,
        }
    }

    fn memory() -> TestMemory {
        TestMemory {
            executable_start: 0x1000,
            executable_end: 0x2000,
            writable_start: 0x3000,
            writable_end: 0xA000,
        }
    }

    #[test]
    fn ideal_core_sentinel_resolves_to_configured_allowed_core() {
        let plan = policy().resolve(request()).unwrap();
        assert_eq!(plan.resolved_core, 2);
        assert_eq!(plan.priority, 20);
    }

    #[test]
    fn explicit_core_is_resolved_without_changing_request() {
        let mut req = request();
        req.requested_core = 0;
        let plan = policy().resolve(req).unwrap();
        assert_eq!(plan.resolved_core, 0);
    }

    #[test]
    fn disallowed_core_is_rejected() {
        let mut req = request();
        req.requested_core = 1;
        assert_eq!(
            policy().resolve(req),
            Err(GuestThreadCreateError::InvalidCoreId)
        );
    }

    #[test]
    fn core_validation_precedes_priority_validation() {
        let mut req = request();
        req.requested_core = 1;
        req.priority = 250;
        assert_eq!(
            policy().resolve(req),
            Err(GuestThreadCreateError::InvalidCoreId)
        );
    }

    #[test]
    fn priority_bounds_are_inclusive() {
        let mut req = request();
        req.priority = 10;
        assert_eq!(policy().resolve(req).unwrap().priority, 10);
        req.priority = 40;
        assert_eq!(policy().resolve(req).unwrap().priority, 40);
    }

    #[test]
    fn out_of_range_priority_is_rejected() {
        let mut req = request();
        req.priority = 9;
        assert_eq!(
            policy().resolve(req),
            Err(GuestThreadCreateError::InvalidPriority)
        );
        req.priority = 0x100;
        assert_eq!(
            policy().resolve(req),
            Err(GuestThreadCreateError::InvalidPriority)
        );
    }

    #[test]
    fn processor_capacity_is_enforced() {
        let cap = GuestThreadCreateCapacity {
            processor_slots_in_use: GUEST_PROCESSOR_SLOT_LIMIT,
            open_handles: 0,
        };
        let plan = policy().resolve(request()).unwrap();
        assert_eq!(
            plan.validate_guest_memory(&memory()),
            Ok(())
        );
        assert_eq!(
            plan.validate_capacity(cap),
            Err(GuestThreadCreateError::LimitReached)
        );
    }

    #[test]
    fn handle_capacity_is_enforced() {
        let cap = GuestThreadCreateCapacity {
            processor_slots_in_use: 0,
            open_handles: GUEST_THREAD_HANDLE_LIMIT,
        };
        let plan = policy().resolve(request()).unwrap();
        assert_eq!(plan.validate_guest_memory(&memory()), Ok(()));
        assert_eq!(
            plan.validate_capacity(cap),
            Err(GuestThreadCreateError::OutOfHandles)
        );
    }

    #[test]
    fn code_entry_must_be_nonzero_and_four_byte_aligned() {
        let mut req = request();
        req.entry_pc = 0;
        assert_eq!(
            policy().resolve(req),
            Err(GuestThreadCreateError::InvalidEntryPoint)
        );
        req.entry_pc = 0x1002;
        assert_eq!(
            policy().resolve(req),
            Err(GuestThreadCreateError::InvalidEntryPoint)
        );
        req.entry_pc = 0x1001;
        assert_eq!(
            policy().resolve(req),
            Err(GuestThreadCreateError::InvalidEntryPoint)
        );
    }

    #[test]
    fn stack_pointer_must_leave_room_for_the_initial_sixteen_byte_frame() {
        let mut req = request();
        req.stack_top = 0x000F;
        assert_eq!(
            policy().resolve(req),
            Err(GuestThreadCreateError::InvalidStackPointer)
        );
    }

    #[test]
    fn stack_pointer_is_rounded_down_to_sixteen_byte_alignment() {
        let plan = policy().resolve(request()).unwrap();
        assert_eq!(plan.aligned_stack_pointer, 0x9000);
    }

    #[test]
    fn guest_code_and_stack_are_validated_without_mutation() {
        let plan = policy().resolve(request()).unwrap();
        assert_eq!(plan.validate_guest_memory(&memory()), Ok(()));
        let invalid = TestMemory { executable_end: 0x1002, ..memory() };
        assert_eq!(
            plan.validate_guest_memory(&invalid),
            Err(GuestThreadCreateError::InvalidEntryPoint)
        );
        let invalid_stack = TestMemory { writable_start: 0x9000, ..memory() };
        assert_eq!(
            plan.validate_guest_memory(&invalid_stack),
            Err(GuestThreadCreateError::InvalidStackPointer)
        );
        let partial_stack = TestMemory { writable_start: 0x8FF8, ..memory() };
        assert_eq!(
            plan.validate_guest_memory(&partial_stack),
            Err(GuestThreadCreateError::InvalidStackPointer)
        );
    }

    #[test]
    fn guest_memory_validation_precedes_capacity_validation() {
        let plan = policy().resolve(request()).unwrap();
        let invalid_code = TestMemory { executable_end: 0x1002, ..memory() };
        assert_eq!(
            plan.validate_guest_memory(&invalid_code),
            Err(GuestThreadCreateError::InvalidEntryPoint)
        );

        let full = GuestThreadCreateCapacity {
            processor_slots_in_use: GUEST_PROCESSOR_SLOT_LIMIT,
            open_handles: GUEST_THREAD_HANDLE_LIMIT,
        };
        let valid_plan = policy().resolve(request()).unwrap();
        assert_eq!(valid_plan.validate_guest_memory(&memory()), Ok(()));
        assert_eq!(
            valid_plan.validate_capacity(full),
            Err(GuestThreadCreateError::LimitReached)
        );
    }

    #[test]
    fn output_handle_pointer_is_validated_separately_for_late_publication() {
        let plan = policy().resolve(request()).unwrap();
        assert_eq!(plan.validate_output_handle_pointer(&memory()), Ok(()));
        let invalid = TestMemory { writable_start: 0x3004, ..memory() };
        assert_eq!(
            plan.validate_output_handle_pointer(&invalid),
            Err(GuestThreadCreateError::InvalidOutputPointer)
        );
    }

    #[test]
    fn initial_context_sets_entry_argument_stack_tls_and_secure_cfi_register() {
        let plan = policy().resolve(request()).unwrap();
        let creator = A64State {
            fpcr: 0x123,
            fpsr: 0x456,
            ..A64State::default()
        };
        let mut entropy = DeterministicEntropy([0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0]);
        let state = plan.build_initial_context(&creator, 0x5000, &mut entropy).unwrap();
        assert_eq!(state.pc, 0x1000);
        assert_eq!(state.sp, 0x9000);
        assert_eq!(state.x[0], 0xCAFE);
        assert_eq!(state.x[18] & 1, 1);
        assert_eq!(state.fpcr, creator.fpcr);
        assert_eq!(state.fpsr, creator.fpsr);
        assert_eq!(state.tpidrro_el0, 0x5000);
    }

    #[test]
    fn missing_secure_entropy_fails_closed_without_context() {
        let plan = policy().resolve(request()).unwrap();
        let result = plan.build_initial_context(
            &A64State::default(),
            0x5000,
            &mut FailedEntropy,
        );
        assert!(matches!(
            result,
            Err(GuestThreadCreateError::EntropyUnavailable)
        ));
    }

    #[test]
    fn missing_or_misaligned_tls_resource_fails_closed() {
        let plan = policy().resolve(request()).unwrap();
        let mut entropy = DeterministicEntropy([0; 8]);
        assert_eq!(
            plan.build_initial_context(&A64State::default(), 0, &mut entropy),
            Err(GuestThreadCreateError::OutOfResource)
        );
        assert_eq!(
            plan.build_initial_context(&A64State::default(), 0x5001, &mut entropy),
            Err(GuestThreadCreateError::OutOfResource)
        );
    }

    #[test]
    fn authenticated_policy_uses_signed_npdm_affinity_and_native_sentinel() {
        let image = crate::npdm::signed_npdm_fixture_for_tests();
        let modulus = crate::npdm::test_npdm_trust_modulus_for_tests();
        let metadata = crate::npdm::authenticate_npdm_with_trust_modulus_for_tests(
            &image, &modulus, 0,
        ).unwrap();
        let program_id = metadata.program_id();
        let authenticated = AuthenticatedGuestThreadCreatePolicy::from_authenticated_npdm(
            &metadata, program_id,
        ).unwrap();
        assert_eq!(authenticated.program_id(), program_id);

        let mut req = request();
        req.requested_core = (-2i32) as u32;
        req.priority = 20;
        assert_eq!(authenticated.resolve(req).unwrap().resolved_core, 2);
        req.requested_core = 0;
        assert_eq!(
            authenticated.resolve(req),
            Err(GuestThreadCreateError::InvalidCoreId)
        );
    }

    #[test]
    fn authenticated_policy_rejects_a_different_selected_program() {
        let image = crate::npdm::signed_npdm_fixture_for_tests();
        let modulus = crate::npdm::test_npdm_trust_modulus_for_tests();
        let metadata = crate::npdm::authenticate_npdm_with_trust_modulus_for_tests(
            &image, &modulus, 0,
        ).unwrap();
        assert_eq!(
            AuthenticatedGuestThreadCreatePolicy::from_authenticated_npdm(
                &metadata,
                metadata.program_id() ^ 1,
            ),
            Err(AuthenticatedGuestThreadPolicyError::ProgramIdMismatch)
        );
    }

    #[test]
    fn abi_layout_and_resource_limits_are_stable() {
        assert!(GuestThreadCreatePlan::abi_self_check());
        assert_eq!(core::mem::size_of::<GuestThreadCreateRequest>(), 40);
        assert_eq!(core::mem::size_of::<GuestThreadCreateCapacity>(), 16);
    }
}
