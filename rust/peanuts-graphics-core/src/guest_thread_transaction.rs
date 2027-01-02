//! Process-scoped, transactional Rust child-thread resource creation.
//!
//! This phase composes the existing preflight, processor-slot pool, real guest
//! TLR allocator, process thread record and typed handle table. It deliberately
//! stops before SVC 0x08 dispatch: the caller invokes publish_output_handle only
//! after a successful transaction, and that method rolls the child back if the
//! final guest-memory write fails. A single manager instance belongs to one
//! process executor/session.

use crate::a64_cpu::A64State;
use crate::guest_handles::GuestHandle;
use crate::guest_memory::GuestMemory;
use crate::guest_process::{
    GuestProcessError, GuestProcessSession, GuestProcessState, GuestThreadState,
};
use crate::guest_thread_create::{
    GuestThreadCreateCapacity, GuestThreadCreateError, GuestThreadCreateMemory,
    GuestThreadCreatePlan, GuestThreadEntropySource,
};
use crate::guest_thread_resources::{
    GuestProcessorSlotPool, GuestThreadLocalRegionRegistry, GuestThreadLocalRegionProvider,
    GuestThreadResourceError,
};

impl GuestThreadCreateMemory for GuestMemory {
    fn validate_execute(&self, address: u64, length: usize) -> bool {
        GuestMemory::validate_execute(self, address, length)
    }

    fn validate_write(&self, address: u64, length: usize) -> bool {
        GuestMemory::validate_write(self, address, length)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestThreadTransactionError {
    Process(GuestProcessError),
    Preflight(GuestThreadCreateError),
    Resource(GuestThreadResourceError),
    RollbackIncomplete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestCreatedThread {
    pub thread_id: u64,
    pub handle: GuestHandle,
    pub processor_slot: usize,
    pub thread_local_region: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestThreadResourceOwnerEpoch {
    identity: u64,
    generation: u64,
}

/// Own one processor pool and TLR retry ledger for exactly one guest process.
/// A different address-space identity/generation is rejected until explicit
/// confirmation that the previous owning address space has been destroyed.
pub struct GuestThreadResourceManager {
    processor_slots: GuestProcessorSlotPool,
    thread_local_regions: GuestThreadLocalRegionRegistry,
    owner_epoch: Option<GuestThreadResourceOwnerEpoch>,
    /// Native process executor's monotonically increasing session-local ID.
    /// Zero is the exhausted sentinel and is never issued to a guest thread.
    next_thread_id: u64,
}

impl GuestThreadResourceManager {
    pub fn new() -> Result<Self, GuestThreadResourceError> {
        Ok(Self {
            processor_slots: GuestProcessorSlotPool::for_guest_process()?,
            thread_local_regions: GuestThreadLocalRegionRegistry::new(),
            owner_epoch: None,
            next_thread_id: 1,
        })
    }

    /// Create the initial process thread with the same process-owned
    /// processor/TLR/typed-handle transaction used by the native executor's
    /// addThread path. Unlike a child thread, this entry context is supplied by
    /// the verified program loader and is Ready when published.
    pub fn create_main_thread(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        initial_context: A64State,
        priority: u8,
        ideal_core_id: u8,
    ) -> Result<GuestCreatedThread, GuestThreadTransactionError> {
        if process.state() != GuestProcessState::Ready || process.thread_count() != 0 {
            return Err(GuestThreadTransactionError::Process(
                GuestProcessError::InvalidState,
            ));
        }
        self.ensure_process_owner(process)?;
        if thread_id == 0 {
            return Err(GuestThreadTransactionError::Process(
                GuestProcessError::InvalidThreadId,
            ));
        }
        if process.contains_thread(thread_id) {
            return Err(GuestThreadTransactionError::Process(
                GuestProcessError::DuplicateThreadId,
            ));
        }
        if !(crate::guest_process::HIGHEST_THREAD_PRIORITY
            ..=crate::guest_process::LOWEST_THREAD_PRIORITY)
            .contains(&i32::from(priority))
        {
            return Err(GuestThreadTransactionError::Process(
                GuestProcessError::InvalidPriority,
            ));
        }
        if !(0..crate::guest_process::VIRTUAL_CORE_COUNT)
            .contains(&i32::from(ideal_core_id))
        {
            return Err(GuestThreadTransactionError::Process(
                GuestProcessError::InvalidCoreId,
            ));
        }

        let memory = process.address_space().ok_or(
            GuestThreadTransactionError::Process(GuestProcessError::InvalidState),
        )?;
        if initial_context.pc == 0
            || initial_context.pc & 3 != 0
            || !memory.validate_execute(initial_context.pc, 4)
        {
            return Err(GuestThreadTransactionError::Preflight(
                GuestThreadCreateError::InvalidEntryPoint,
            ));
        }
        let Some(stack_frame_start) = initial_context.sp.checked_sub(16) else {
            return Err(GuestThreadTransactionError::Preflight(
                GuestThreadCreateError::InvalidStackPointer,
            ));
        };
        if initial_context.sp & 0xF != 0
            || !memory.validate_write(stack_frame_start, 16)
        {
            return Err(GuestThreadTransactionError::Preflight(
                GuestThreadCreateError::InvalidStackPointer,
            ));
        }
        if self.processor_slots.in_use()
            >= crate::guest_thread_create::GUEST_PROCESSOR_SLOT_LIMIT
        {
            return Err(GuestThreadTransactionError::Preflight(
                GuestThreadCreateError::LimitReached,
            ));
        }
        if process.handle_count() >= crate::guest_thread_create::GUEST_THREAD_HANDLE_LIMIT {
            return Err(GuestThreadTransactionError::Preflight(
                GuestThreadCreateError::OutOfHandles,
            ));
        }

        self.retry_pending_tlrs(process)?;
        let processor_slot = self
            .processor_slots
            .acquire()
            .map_err(GuestThreadTransactionError::Resource)?;
        let thread_local_region = match self
            .thread_local_regions
            .allocate_for_thread_after_pending_retry(thread_id, process)
        {
            Ok(address) => address,
            Err(error) => {
                return Err(if self.processor_slots.release(processor_slot).is_ok() {
                    GuestThreadTransactionError::Resource(error)
                } else {
                    GuestThreadTransactionError::RollbackIncomplete
                });
            }
        };

        let mut context = initial_context;
        context.tpidrro_el0 = thread_local_region;
        if let Err(error) = process.add_thread(
            thread_id,
            context,
            GuestThreadState::Ready,
            i32::from(priority),
            i32::from(ideal_core_id),
        ) {
            return Err(if self.release_unregistered_resources(
                process,
                thread_id,
                processor_slot,
            ) {
                GuestThreadTransactionError::Process(error)
            } else {
                GuestThreadTransactionError::RollbackIncomplete
            });
        }

        if let Err(error) = process.set_thread_resource_lease(
            thread_id,
            Some(processor_slot),
            Some(thread_local_region),
        ) {
            let cleanup = self.rollback_registered_thread_resources(
                process,
                thread_id,
                None,
                processor_slot,
                thread_local_region,
                GuestThreadState::Ready,
            );
            return Err(if cleanup {
                GuestThreadTransactionError::Process(error)
            } else {
                GuestThreadTransactionError::RollbackIncomplete
            });
        }

        let handle = match process.register_thread_handle(thread_id) {
            Ok(handle) => handle,
            Err(error) => {
                let cleanup = self.rollback_registered_thread_resources(
                    process,
                    thread_id,
                    None,
                    processor_slot,
                    thread_local_region,
                    GuestThreadState::Ready,
                );
                return Err(if cleanup {
                    GuestThreadTransactionError::Process(error)
                } else {
                    GuestThreadTransactionError::RollbackIncomplete
                });
            }
        };

        if let Err(error) = process.set_ready_thread_entry_arguments(
            thread_id,
            0,
            u64::from(handle),
        ) {
            let cleanup = self.rollback_registered_thread_resources(
                process,
                thread_id,
                Some(handle),
                processor_slot,
                thread_local_region,
                GuestThreadState::Ready,
            );
            return Err(if cleanup {
                GuestThreadTransactionError::Process(error)
            } else {
                GuestThreadTransactionError::RollbackIncomplete
            });
        }

        let tls_handle_address = match thread_local_region.checked_add(
            crate::guest_memory::THREAD_LOCAL_REGION_THREAD_HANDLE_OFFSET as u64,
        ) {
            Some(address) => address,
            None => {
                let cleanup = self.rollback_registered_thread_resources(
                    process,
                    thread_id,
                    Some(handle),
                    processor_slot,
                    thread_local_region,
                    GuestThreadState::Ready,
                );
                return Err(if cleanup {
                    GuestThreadTransactionError::Resource(
                        GuestThreadResourceError::InvalidAddress,
                    )
                } else {
                    GuestThreadTransactionError::RollbackIncomplete
                });
            }
        };
        let write_result = match process.address_space_mut() {
            Some(memory) => memory.write(tls_handle_address, &handle.to_le_bytes()),
            None => {
                let cleanup = self.rollback_registered_thread_resources(
                    process,
                    thread_id,
                    Some(handle),
                    processor_slot,
                    thread_local_region,
                    GuestThreadState::Ready,
                );
                return Err(if cleanup {
                    GuestThreadTransactionError::Process(GuestProcessError::InvalidState)
                } else {
                    GuestThreadTransactionError::RollbackIncomplete
                });
            }
        };
        if write_result.is_err() {
            let cleanup = self.rollback_registered_thread_resources(
                process,
                thread_id,
                Some(handle),
                processor_slot,
                thread_local_region,
                GuestThreadState::Ready,
            );
            return Err(if cleanup {
                GuestThreadTransactionError::Resource(
                    GuestThreadResourceError::InvariantFailure,
                )
            } else {
                GuestThreadTransactionError::RollbackIncomplete
            });
        }

        Ok(GuestCreatedThread {
            thread_id,
            handle,
            processor_slot,
            thread_local_region,
        })
    }

    /// Run the source-ordered resource half of CreateThread. The caller must
    /// resolve the policy first; entry and stack permissions are rechecked here.
    /// Output-pointer validation/write is intentionally deferred to publish.
    pub fn create_initialized_thread<E: GuestThreadEntropySource + ?Sized>(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        creator_thread_id: u64,
        plan: GuestThreadCreatePlan,
        entropy: &mut E,
    ) -> Result<GuestCreatedThread, GuestThreadTransactionError> {
        if process.state() != GuestProcessState::Ready {
            return Err(GuestThreadTransactionError::Process(GuestProcessError::InvalidState));
        }
        self.ensure_process_owner(process)?;
        if thread_id == 0 {
            return Err(GuestThreadTransactionError::Process(GuestProcessError::InvalidThreadId));
        }
        if process.contains_thread(thread_id) {
            return Err(GuestThreadTransactionError::Process(GuestProcessError::DuplicateThreadId));
        }
        let creator_context: A64State = process.thread(creator_thread_id)
            .filter(|record| record.state == GuestThreadState::Ready)
            .map(|record| record.context.clone())
            .ok_or(GuestThreadTransactionError::Process(GuestProcessError::InvalidThreadState))?;

        let memory = process.address_space()
            .ok_or(GuestThreadTransactionError::Process(GuestProcessError::InvalidState))?;
        plan.validate_guest_memory(memory)
            .map_err(GuestThreadTransactionError::Preflight)?;
        plan.validate_capacity(GuestThreadCreateCapacity {
            processor_slots_in_use: self.processor_slots.in_use(),
            open_handles: process.handle_count(),
        }).map_err(GuestThreadTransactionError::Preflight)?;

        // Reconcile failed TLR releases before acquiring new resources, exactly
        // on the thread-creation path (never in the execution slice).
        self.retry_pending_tlrs(process)?;
        let processor_slot = self.processor_slots.acquire()
            .map_err(GuestThreadTransactionError::Resource)?;
        let thread_local_region = match self.thread_local_regions
            .allocate_for_thread_after_pending_retry(thread_id, process) {
            Ok(address) => address,
            Err(error) => {
                let slot_released = self.processor_slots.release(processor_slot).is_ok();
                return Err(if slot_released {
                    GuestThreadTransactionError::Resource(error)
                } else {
                    GuestThreadTransactionError::RollbackIncomplete
                });
            }
        };

        let context = match plan.build_initial_context(&creator_context, thread_local_region, entropy) {
            Ok(context) => context,
            Err(error) => {
                if self.release_unregistered_resources(process, thread_id, processor_slot) {
                    return Err(GuestThreadTransactionError::Preflight(error));
                }
                return Err(GuestThreadTransactionError::RollbackIncomplete);
            }
        };

        if let Err(error) = process.add_thread(
            thread_id,
            context,
            GuestThreadState::Initialized,
            i32::from(plan.priority),
            i32::from(plan.resolved_core),
        ) {
            if self.release_unregistered_resources(process, thread_id, processor_slot) {
                return Err(GuestThreadTransactionError::Process(error));
            }
            return Err(GuestThreadTransactionError::RollbackIncomplete);
        }

        if let Err(error) = process.set_thread_resource_lease(
            thread_id,
            Some(processor_slot),
            Some(thread_local_region),
        ) {
            let cleanup = self.rollback_child_resources(
                process, thread_id, None, processor_slot, thread_local_region, true,
            );
            return Err(if cleanup {
                GuestThreadTransactionError::Process(error)
            } else {
                GuestThreadTransactionError::RollbackIncomplete
            });
        }

        let handle = match process.register_thread_handle(thread_id) {
            Ok(handle) => handle,
            Err(error) => {
                let cleanup = self.rollback_child_resources(
                    process, thread_id, None, processor_slot, thread_local_region, true,
                );
                return Err(if cleanup {
                    GuestThreadTransactionError::Process(error)
                } else {
                    GuestThreadTransactionError::RollbackIncomplete
                });
            }
        };

        // Atmosphère's ARM64 ThreadLocalRegion stores the new 32-bit handle
        // at offset 0x110. This is part of child initialization, before the
        // caller's output-handle pointer is touched.
        let tls_handle_address = match thread_local_region.checked_add(
            crate::guest_memory::THREAD_LOCAL_REGION_THREAD_HANDLE_OFFSET as u64,
        ) {
            Some(address) => address,
            None => {
                let cleanup = self.rollback_child_resources(
                    process, thread_id, Some(handle), processor_slot, thread_local_region, true,
                );
                return Err(if cleanup {
                    GuestThreadTransactionError::Resource(GuestThreadResourceError::InvalidAddress)
                } else {
                    GuestThreadTransactionError::RollbackIncomplete
                });
            }
        };
        let tls_handle_write = match process.address_space_mut() {
            Some(memory) => memory.write(tls_handle_address, &handle.to_le_bytes()),
            None => {
                let cleanup = self.rollback_child_resources(
                    process, thread_id, Some(handle), processor_slot, thread_local_region, true,
                );
                return Err(if cleanup {
                    GuestThreadTransactionError::Process(GuestProcessError::InvalidState)
                } else {
                    GuestThreadTransactionError::RollbackIncomplete
                });
            }
        };
        if tls_handle_write.is_err() {
            let cleanup = self.rollback_child_resources(
                process, thread_id, Some(handle), processor_slot, thread_local_region, true,
            );
            return Err(if cleanup {
                GuestThreadTransactionError::Resource(GuestThreadResourceError::InvariantFailure)
            } else {
                GuestThreadTransactionError::RollbackIncomplete
            });
        }

        Ok(GuestCreatedThread {
            thread_id,
            handle,
            processor_slot,
            thread_local_region,
        })
    }

    /// Allocate a bounded, nonzero session-local ID and create its resource
    /// transaction. The ID is consumed before the attempt, matching the native
    /// executor's monotonic nextGuestThreadId_ behavior.
    pub fn create_next_initialized_thread<E: GuestThreadEntropySource + ?Sized>(
        &mut self,
        process: &mut GuestProcessSession,
        creator_thread_id: u64,
        plan: GuestThreadCreatePlan,
        entropy: &mut E,
    ) -> Result<GuestCreatedThread, GuestThreadTransactionError> {
        let mut selected = None;
        for _ in 0..=crate::guest_thread_create::GUEST_PROCESSOR_SLOT_LIMIT {
            let candidate = self.next_thread_id;
            if candidate == 0 {
                break;
            }
            self.next_thread_id = candidate.checked_add(1).unwrap_or(0);
            if !process.contains_thread(candidate) {
                selected = Some(candidate);
                break;
            }
        }
        let thread_id = selected.ok_or(GuestThreadTransactionError::Resource(
            GuestThreadResourceError::OutOfThreadResources
        ))?;
        self.create_initialized_thread(
            process,
            thread_id,
            creator_thread_id,
            plan,
            entropy,
        )
    }

    /// Publish the handle only after all child resources and its typed handle
    /// exist. A failed validation/write attempts a complete unstarted-child rollback.
    pub fn publish_output_handle(
        &mut self,
        process: &mut GuestProcessSession,
        plan: GuestThreadCreatePlan,
        child: GuestCreatedThread,
    ) -> Result<(), GuestThreadTransactionError> {
        self.ensure_process_owner(process)?;
        let valid = process.address_space()
            .map(|memory| plan.validate_output_handle_pointer(memory).is_ok())
            .unwrap_or(false);
        if !valid {
            return self.rollback_after_publish_failure(process, child);
        }
        let write_result = process.address_space_mut()
            .ok_or(GuestThreadTransactionError::Process(GuestProcessError::InvalidState))?
            .write(plan.output_handle_pointer, &child.handle.to_le_bytes());
        if write_result.is_err() {
            return self.rollback_after_publish_failure(process, child);
        }
        Ok(())
    }

    fn rollback_after_publish_failure(
        &mut self,
        process: &mut GuestProcessSession,
        child: GuestCreatedThread,
    ) -> Result<(), GuestThreadTransactionError> {
        if self.discard_unstarted_thread(process, child.thread_id, child.handle).is_ok() {
            Err(GuestThreadTransactionError::Preflight(GuestThreadCreateError::InvalidOutputPointer))
        } else {
            Err(GuestThreadTransactionError::RollbackIncomplete)
        }
    }

    /// Discard a child that has not been started. The typed handle is closed
    /// first; failed TLR release remains indexed for retry while the processor
    /// slot is returned and the Initialized record remains diagnostic.
    pub fn discard_unstarted_thread(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        handle: GuestHandle,
    ) -> Result<(), GuestThreadTransactionError> {
        self.ensure_process_owner(process)?;
        let record = process.thread(thread_id)
            .filter(|record| record.state == GuestThreadState::Initialized)
            .ok_or(GuestThreadTransactionError::Process(GuestProcessError::InvalidThreadState))?;
        let processor_slot = record.processor_slot;
        let tls_address = record.thread_local_region;
        if process.resolve_thread_handle(handle)
            .map_err(GuestThreadTransactionError::Process)? != thread_id
        {
            return Err(GuestThreadTransactionError::Process(GuestProcessError::StaleThreadHandle));
        }
        process.close_handle(handle).map_err(GuestThreadTransactionError::Process)?;

        let tls_released = match tls_address {
            Some(_) if self.thread_local_regions.contains(thread_id) => {
                self.thread_local_regions.release(thread_id, process).is_ok()
            }
            _ => true,
        };
        let slot_released = match processor_slot {
            Some(slot) => self.processor_slots.release(slot).is_ok(),
            None => true,
        };

        let remaining_slot = if slot_released { None } else { processor_slot };
        let remaining_tls = if tls_released { None } else { tls_address };
        process.set_thread_resource_lease(thread_id, remaining_slot, remaining_tls)
            .map_err(GuestThreadTransactionError::Process)?;

        if !tls_released || !slot_released {
            return Err(GuestThreadTransactionError::RollbackIncomplete);
        }
        process.remove_initialized_thread(thread_id)
            .map_err(GuestThreadTransactionError::Process)
    }

    /// Release resources for a thread whose StartThread transition was
    /// rolled back after scheduler queue admission failed. Unlike ordinary
    /// discard, this deliberately retains the Initialized process record:
    /// duplicated handles may still reference it, and the caller will stop
    /// the process immediately after this cleanup boundary.
    pub fn retire_unstarted_thread_after_admission_failure(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        handle: GuestHandle,
    ) -> Result<(), GuestThreadTransactionError> {
        self.ensure_process_owner(process)?;
        let record = process.thread(thread_id)
            .filter(|record| record.state == GuestThreadState::Initialized)
            .ok_or(GuestThreadTransactionError::Process(GuestProcessError::InvalidThreadState))?;
        let processor_slot = record.processor_slot;
        let tls_address = record.thread_local_region;
        if process.resolve_thread_handle(handle)
            .map_err(GuestThreadTransactionError::Process)? != thread_id
        {
            return Err(GuestThreadTransactionError::Process(GuestProcessError::StaleThreadHandle));
        }
        process.close_handle(handle).map_err(GuestThreadTransactionError::Process)?;

        let tls_released = match tls_address {
            Some(_) if self.thread_local_regions.contains(thread_id) => {
                self.thread_local_regions.release(thread_id, process).is_ok()
            }
            _ => true,
        };
        let slot_released = match processor_slot {
            Some(slot) => self.processor_slots.release(slot).is_ok(),
            None => true,
        };

        process.set_thread_resource_lease(
            thread_id,
            if slot_released { None } else { processor_slot },
            if tls_released { None } else { tls_address },
        ).map_err(GuestThreadTransactionError::Process)?;

        if !tls_released || !slot_released {
            return Err(GuestThreadTransactionError::RollbackIncomplete);
        }
        Ok(())
    }

    /// Retire execution resources after a thread is terminal. Call before
    /// remove_exited_thread; aliases must be closed independently beforehand.
    pub fn retire_terminal_thread_resources(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
    ) -> Result<(), GuestThreadTransactionError> {
        self.ensure_process_owner(process)?;
        let record = process.thread(thread_id)
            .filter(|record| matches!(record.state, GuestThreadState::Exited | GuestThreadState::Faulted))
            .ok_or(GuestThreadTransactionError::Process(GuestProcessError::InvalidThreadState))?;
        let processor_slot = record.processor_slot;
        let tls_address = record.thread_local_region;

        let tls_released = match tls_address {
            Some(_) if self.thread_local_regions.contains(thread_id) => {
                self.thread_local_regions.release(thread_id, process).is_ok()
            }
            _ => true,
        };
        let slot_released = match processor_slot {
            Some(slot) => self.processor_slots.release(slot).is_ok(),
            None => true,
        };
        process.set_thread_resource_lease(
            thread_id,
            if slot_released { None } else { processor_slot },
            if tls_released { None } else { tls_address },
        ).map_err(GuestThreadTransactionError::Process)?;

        if !tls_released || !slot_released {
            return Err(GuestThreadTransactionError::RollbackIncomplete);
        }
        Ok(())
    }

    /// Retry only failed TLR releases. Live child regions are not touched.
    pub fn retry_pending_tlrs(
        &mut self,
        process: &mut GuestProcessSession,
    ) -> Result<usize, GuestThreadTransactionError> {
        self.ensure_process_owner(process)?;
        let mut pending_ids = Vec::new();
        pending_ids.try_reserve_exact(self.thread_local_regions.pending_count())
            .map_err(|_| GuestThreadTransactionError::Resource(
                GuestThreadResourceError::AllocationFailure
            ))?;
        pending_ids.extend(self.thread_local_regions.pending_thread_ids());

        let released = self.thread_local_regions.retry_pending(process)
            .map_err(GuestThreadTransactionError::Resource)?;
        // A successful retry removes the ledger entry; clear the corresponding
        // stale diagnostic pointer while preserving any still-leased CPU slot.
        // An unstarted child whose rollback was waiting on this TLR can now be
        // removed because its handle was already closed and its processor slot
        // was returned at the original rollback boundary.
        for id in pending_ids {
            if !self.thread_local_regions.contains(id) {
                let snapshot = process.thread(id).map(|record| (
                    record.state,
                    record.processor_slot,
                    record.thread_local_region,
                ));
                if let Some((state, processor_slot, thread_local_region)) = snapshot {
                    if thread_local_region.is_some() {
                        process.set_thread_resource_lease(id, processor_slot, None)
                            .map_err(GuestThreadTransactionError::Process)?;
                    }
                    if state == GuestThreadState::Initialized
                        && processor_slot.is_none()
                        && process.find_thread_handle(id).is_none()
                    {
                        process.remove_initialized_thread(id)
                            .map_err(GuestThreadTransactionError::Process)?;
                    }
                }
            }
        }
        Ok(released)
    }

    /// Clear retry records and processor IDs only after process address-space
    /// destruction has been confirmed by GuestProcessSession.
    pub fn clear_after_address_space_destroyed(
        &mut self,
        process: &mut GuestProcessSession,
    ) -> Result<(), GuestThreadTransactionError> {
        if process.has_address_space() {
            return Err(GuestThreadTransactionError::Process(GuestProcessError::AddressSpaceStillInUse));
        }
        let owner = self.owner_epoch.ok_or(
            GuestThreadTransactionError::Resource(
                GuestThreadResourceError::InvalidAddressSpace
            )
        )?;
        if process.destroyed_address_space_epoch()
            != Some((owner.identity, owner.generation))
        {
            return Err(GuestThreadTransactionError::Resource(
                GuestThreadResourceError::AddressSpaceMismatch
            ));
        }
        self.thread_local_regions.clear_after_address_space_destroyed();
        self.processor_slots.reset();
        process.clear_thread_resource_leases_after_address_space_destroyed()
            .map_err(GuestThreadTransactionError::Process)?;
        self.owner_epoch = None;
        Ok(())
    }

    pub fn processor_slots_in_use(&self) -> usize {
        self.processor_slots.in_use()
    }

    pub fn thread_local_region_count(&self) -> usize {
        self.thread_local_regions.size()
    }

    pub fn pending_tlr_release_count(&self) -> usize {
        self.thread_local_regions.pending_count()
    }

    pub fn abi_self_check() -> bool {
        GuestProcessorSlotPool::abi_self_check()
            && GuestThreadLocalRegionRegistry::abi_self_check()
            && crate::guest_thread_create::GuestThreadCreatePlan::abi_self_check()
            && crate::guest_process::GuestProcessSession::abi_self_check()
    }

    /// Bind this manager to one concrete guest address-space incarnation
    /// when a process session is created. This reserves ownership before the
    /// first CreateThread SVC so a stale manager can never migrate to another
    /// process merely because it has not allocated a TLR yet.
    pub fn bind_process(
        &mut self,
        process: &impl GuestThreadLocalRegionProvider,
    ) -> Result<(), GuestThreadTransactionError> {
        self.ensure_process_owner(process)
    }

    fn ensure_process_owner(
        &mut self,
        process: &impl GuestThreadLocalRegionProvider,
    ) -> Result<(), GuestThreadTransactionError> {
        let identity = process.lifecycle_identity();
        let generation = process.lifecycle_generation();
        if identity == 0 || generation == 0 {
            return Err(GuestThreadTransactionError::Resource(
                GuestThreadResourceError::InvalidAddressSpace
            ));
        }
        let current = GuestThreadResourceOwnerEpoch { identity, generation };
        match self.owner_epoch {
            None => {
                self.owner_epoch = Some(current);
                Ok(())
            }
            Some(owner) if owner == current => Ok(()),
            Some(_) => Err(GuestThreadTransactionError::Resource(
                GuestThreadResourceError::AddressSpaceMismatch
            )),
        }
    }

    fn release_unregistered_resources(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        processor_slot: usize,
    ) -> bool {
        let tls_released = if self.thread_local_regions.contains(thread_id) {
            self.thread_local_regions.release(thread_id, process).is_ok()
        } else {
            true
        };
        let slot_released = self.processor_slots.release(processor_slot).is_ok();
        tls_released && slot_released
    }

    fn rollback_registered_thread_resources(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        handle: Option<GuestHandle>,
        processor_slot: usize,
        tls_address: u64,
        initial_state: GuestThreadState,
    ) -> bool {
        if let Some(handle) = handle {
            if process.close_handle(handle).is_err() {
                return false;
            }
        }
        let tls_released = if self.thread_local_regions.contains(thread_id) {
            self.thread_local_regions.release(thread_id, process).is_ok()
        } else {
            true
        };
        let slot_released = self.processor_slots.release(processor_slot).is_ok();
        let leases_updated = process
            .set_thread_resource_lease(
                thread_id,
                if slot_released { None } else { Some(processor_slot) },
                if tls_released { None } else { Some(tls_address) },
            )
            .is_ok();
        if !tls_released || !slot_released || !leases_updated {
            return false;
        }
        match initial_state {
            GuestThreadState::Initialized => process.remove_initialized_thread(thread_id).is_ok(),
            GuestThreadState::Ready => process.remove_ready_thread(thread_id).is_ok(),
            _ => false,
        }
    }

    fn rollback_child_resources(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        handle: Option<GuestHandle>,
        processor_slot: usize,
        tls_address: u64,
        thread_added: bool,
    ) -> bool {
        if thread_added {
            self.rollback_registered_thread_resources(
                process,
                thread_id,
                handle,
                processor_slot,
                tls_address,
                GuestThreadState::Initialized,
            )
        } else {
            if let Some(handle) = handle {
                if process.close_handle(handle).is_err() {
                    return false;
                }
            }
            let tls_released = if self.thread_local_regions.contains(thread_id) {
                self.thread_local_regions.release(thread_id, process).is_ok()
            } else {
                true
            };
            let slot_released = self.processor_slots.release(processor_slot).is_ok();
            tls_released && slot_released
        }
    }

    /// Roll back the main thread if scheduler admission fails before it has
    /// executed. The thread handle is closed only after the entry is known to
    /// be unscheduled and no guest code can observe it.
    pub fn rollback_ready_thread(
        &mut self,
        process: &mut GuestProcessSession,
        thread_id: u64,
        handle: GuestHandle,
    ) -> Result<(), GuestThreadTransactionError> {
        self.ensure_process_owner(process)?;
        let (processor_slot, tls_address) = process
            .thread(thread_id)
            .filter(|record| record.state == GuestThreadState::Ready)
            .map(|record| (record.processor_slot, record.thread_local_region))
            .ok_or(GuestThreadTransactionError::Process(
                GuestProcessError::InvalidThreadState,
            ))?;
        let processor_slot = processor_slot.ok_or(
            GuestThreadTransactionError::Resource(
                GuestThreadResourceError::InvalidProcessorSlot,
            ),
        )?;
        let tls_address = tls_address.ok_or(
            GuestThreadTransactionError::Resource(
                GuestThreadResourceError::InvalidAddress,
            ),
        )?;
        if !self.rollback_registered_thread_resources(
            process,
            thread_id,
            Some(handle),
            processor_slot,
            tls_address,
            GuestThreadState::Ready,
        ) {
            return Err(GuestThreadTransactionError::RollbackIncomplete);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{Permissions, PAGE_SIZE};
    use crate::guest_process::{GuestProcessState, GuestThreadState};
    use crate::guest_thread_create::{
        GuestThreadCreatePolicy, GuestThreadCreateRequest,
    };

    struct TestEntropy {
        fail: bool,
    }

    impl GuestThreadEntropySource for TestEntropy {
        fn fill_secure_random(&mut self, output: &mut [u8]) -> Result<(), ()> {
            if self.fail { return Err(()); }
            output.fill(0xA5);
            Ok(())
        }
    }

    fn ready_process(output_pointer: u64) -> (GuestProcessSession, GuestThreadCreatePlan) {
        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, None).unwrap();
        memory.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        let mut creator = A64State::default();
        creator.pc = 0x1000;
        creator.sp = 0x9000;
        creator.fpcr = 0x20;
        creator.fpsr = 0x04;
        process.add_thread(1, creator, GuestThreadState::Ready, 20, 0).unwrap();

        let policy = GuestThreadCreatePolicy {
            minimum_priority: 0,
            maximum_priority: 63,
            ideal_core: 0,
            allowed_core_mask: 0x0F,
            ideal_core_sentinel: u32::MAX,
            virtual_core_count: 4,
        };
        let plan = policy.resolve(GuestThreadCreateRequest {
            output_handle_pointer: output_pointer,
            entry_pc: 0x1000,
            argument: 0x1122,
            stack_top: 0x9000,
            priority: 22,
            requested_core: 0,
        }).unwrap();
        (process, plan)
    }

    #[test]
    fn main_thread_receives_null_and_its_own_handle_as_entry_arguments() {
        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, None).unwrap();
        memory.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();

        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();

        let mut manager = GuestThreadResourceManager::new().unwrap();
        let created = manager.create_main_thread(
            &mut process,
            1,
            A64State { pc: 0x1000, sp: 0x9000, ..A64State::default() },
            20,
            0,
        ).unwrap();

        let main = process.thread(1).unwrap();
        assert_eq!(main.context.x[0], 0);
        assert_eq!(main.context.x[1], u64::from(created.handle));
        assert_eq!(main.context.tpidrro_el0, created.thread_local_region);
        assert_eq!(process.resolve_thread_handle(created.handle), Ok(1));
    }

    #[test]
    fn create_and_publish_child_is_one_resource_transaction() {
        let (mut process, plan) = ready_process(0x8100);
        let mut manager = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestEntropy { fail: false };
        let child = manager.create_initialized_thread(
            &mut process, 2, 1, plan, &mut entropy,
        ).unwrap();

        assert_eq!(manager.processor_slots_in_use(), 1);
        assert_eq!(manager.thread_local_region_count(), 1);
        let record = process.thread(2).unwrap();
        assert_eq!(record.state, GuestThreadState::Initialized);
        assert_eq!(record.processor_slot, Some(child.processor_slot));
        assert_eq!(record.thread_local_region, Some(child.thread_local_region));
        assert_eq!(record.context.x[0], 0x1122);
        assert_eq!(record.context.tpidrro_el0, child.thread_local_region);
        assert_eq!(record.context.fpcr, 0x20);
        assert_eq!(record.context.fpsr, 0x04);
        assert_eq!(record.context.x[18] & 1, 1);

        manager.publish_output_handle(&mut process, plan, child).unwrap();
        let mut bytes = [0u8; 4];
        process.address_space().unwrap().read(0x8100, &mut bytes).unwrap();
        assert_eq!(u32::from_le_bytes(bytes), child.handle);
        assert_eq!(process.resolve_thread_handle(child.handle), Ok(2));
        let mut tls_handle = [0u8; 4];
        process.address_space().unwrap().read(
            child.thread_local_region
                + crate::guest_memory::THREAD_LOCAL_REGION_THREAD_HANDLE_OFFSET as u64,
            &mut tls_handle,
        ).unwrap();
        assert_eq!(u32::from_le_bytes(tls_handle), child.handle);
    }

    #[test]
    fn invalid_late_output_pointer_rolls_back_child_handle_tls_and_slot() {
        let (mut process, plan) = ready_process(0xDEAD_0000);
        let mut manager = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestEntropy { fail: false };
        let child = manager.create_initialized_thread(
            &mut process, 2, 1, plan, &mut entropy,
        ).unwrap();

        assert_eq!(
            manager.publish_output_handle(&mut process, plan, child),
            Err(GuestThreadTransactionError::Preflight(
                GuestThreadCreateError::InvalidOutputPointer
            ))
        );
        assert_eq!(process.thread(2), None);
        assert_eq!(process.handle_count(), 0);
        assert_eq!(manager.processor_slots_in_use(), 0);
        assert_eq!(manager.thread_local_region_count(), 0);
        assert_eq!(process.address_space().unwrap().thread_local_region_count(), 0);
    }

    #[test]
    fn secure_entropy_failure_releases_reserved_tls_and_processor_slot() {
        let (mut process, plan) = ready_process(0x8100);
        let mut manager = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestEntropy { fail: true };
        assert_eq!(
            manager.create_initialized_thread(&mut process, 2, 1, plan, &mut entropy),
            Err(GuestThreadTransactionError::Preflight(GuestThreadCreateError::EntropyUnavailable))
        );
        assert_eq!(process.thread(2), None);
        assert_eq!(manager.processor_slots_in_use(), 0);
        assert_eq!(manager.thread_local_region_count(), 0);
        assert_eq!(process.address_space().unwrap().thread_local_region_count(), 0);
    }

    #[test]
    fn output_write_failure_is_reported_only_after_child_cleanup() {
        let (mut process, plan) = ready_process(0x8100);
        let mut manager = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestEntropy { fail: false };
        let child = manager.create_initialized_thread(
            &mut process, 2, 1, plan, &mut entropy,
        ).unwrap();
        // Revoke guest write access after the initial permission preflight.
        process.address_space_mut().unwrap()
            .protect(0x8000, PAGE_SIZE, Permissions::READ)
            .unwrap();

        assert_eq!(
            manager.publish_output_handle(&mut process, plan, child),
            Err(GuestThreadTransactionError::Preflight(
                GuestThreadCreateError::InvalidOutputPointer
            ))
        );
        assert_eq!(process.thread(2), None);
        assert_eq!(manager.processor_slots_in_use(), 0);
        assert_eq!(manager.thread_local_region_count(), 0);
    }

    #[test]
    fn capacity_and_duplicate_checks_precede_resource_allocation() {
        let (mut process, plan) = ready_process(0x8100);
        let mut manager = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestEntropy { fail: false };
        assert_eq!(
            manager.create_initialized_thread(&mut process, 1, 1, plan, &mut entropy),
            Err(GuestThreadTransactionError::Process(GuestProcessError::DuplicateThreadId))
        );
        assert_eq!(manager.processor_slots_in_use(), 0);
        assert_eq!(manager.thread_local_region_count(), 0);

        let process_handle = process.register_process_handle().unwrap();
        let mut last = process_handle;
        for _ in 1..crate::guest_handles::GUEST_HANDLE_TABLE_CAPACITY {
            last = process.duplicate_handle(last).unwrap();
        }
        assert_eq!(process.handle_count(), crate::guest_handles::GUEST_HANDLE_TABLE_CAPACITY);
        assert_eq!(
            manager.create_initialized_thread(&mut process, 2, 1, plan, &mut entropy),
            Err(GuestThreadTransactionError::Preflight(GuestThreadCreateError::OutOfHandles))
        );
        assert_eq!(manager.processor_slots_in_use(), 0);
        assert_eq!(manager.thread_local_region_count(), 0);
    }

    #[test]
    fn unstarted_child_can_be_explicitly_discarded_and_reclaimed() {
        let (mut process, plan) = ready_process(0x8100);
        let mut manager = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestEntropy { fail: false };
        let child = manager.create_initialized_thread(
            &mut process, 2, 1, plan, &mut entropy,
        ).unwrap();
        manager.discard_unstarted_thread(&mut process, 2, child.handle).unwrap();

        assert_eq!(process.thread(2), None);
        assert_eq!(process.handle_count(), 0);
        assert_eq!(manager.processor_slots_in_use(), 0);
        assert_eq!(manager.thread_local_region_count(), 0);
        assert_eq!(process.address_space().unwrap().thread_local_region_count(), 0);
    }

    #[test]
    fn manager_requires_explicit_confirmation_before_clearing_owned_tls_records() {
        let (mut process, plan) = ready_process(0x8100);
        let mut manager = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestEntropy { fail: false };
        let child = manager.create_initialized_thread(
            &mut process, 2, 1, plan, &mut entropy,
        ).unwrap();

        assert_eq!(
            manager.clear_after_address_space_destroyed(&mut process),
            Err(GuestThreadTransactionError::Process(GuestProcessError::AddressSpaceStillInUse))
        );

        // A terminal process may release the whole address space, invalidating
        // any remaining TLR pages; only after that succeeds may the ledger reset.
        process.request_stop().unwrap();
        process.release_address_space(0x44).unwrap();
        manager.clear_after_address_space_destroyed(&mut process).unwrap();
        assert_eq!(manager.thread_local_region_count(), 0);
        assert_eq!(manager.processor_slots_in_use(), 0);
        assert_eq!(process.thread(child.thread_id).unwrap().thread_local_region, None);
    }

    #[test]
    fn manager_rejects_foreign_process_until_owning_address_space_is_destroyed() {
        let (mut first_process, first_plan) = ready_process(0x8100);
        let (mut second_process, second_plan) = ready_process(0x8100);
        let mut manager = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestEntropy { fail: false };

        let first_child = manager.create_initialized_thread(
            &mut first_process, 2, 1, first_plan, &mut entropy,
        ).unwrap();
        assert_eq!(manager.processor_slots_in_use(), 1);

        assert_eq!(
            manager.create_initialized_thread(
                &mut second_process, 2, 1, second_plan, &mut entropy,
            ),
            Err(GuestThreadTransactionError::Resource(
                GuestThreadResourceError::AddressSpaceMismatch
            ))
        );
        assert_eq!(second_process.thread_count(), 1);
        assert_eq!(manager.processor_slots_in_use(), 1);

        manager.discard_unstarted_thread(
            &mut first_process, first_child.thread_id, first_child.handle,
        ).unwrap();
        first_process.request_stop().unwrap();
        first_process.release_address_space(0x44).unwrap();

        // A same-process-ID but foreign session cannot authorize cleanup.
        let mut foreign_without_space = GuestProcessSession::new();
        foreign_without_space.create(GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap()).unwrap();
        foreign_without_space.bind_address_space_owner(0x44).unwrap();
        foreign_without_space.begin_loading().unwrap();
        foreign_without_space.finish_loading().unwrap();
        foreign_without_space.request_stop().unwrap();
        foreign_without_space.release_address_space(0x44).unwrap();
        assert_eq!(
            manager.clear_after_address_space_destroyed(&mut foreign_without_space),
            Err(GuestThreadTransactionError::Resource(
                GuestThreadResourceError::AddressSpaceMismatch
            ))
        );

        manager.clear_after_address_space_destroyed(&mut first_process).unwrap();
        let second_child = manager.create_initialized_thread(
            &mut second_process, 2, 1, second_plan, &mut entropy,
        ).unwrap();
        assert_eq!(second_child.thread_id, 2);
        assert_eq!(manager.processor_slots_in_use(), 1);
    }

    #[test]
    fn manager_can_clear_resources_after_full_session_reset() {
        let (mut process, plan) = ready_process(0x8100);
        let mut manager = GuestThreadResourceManager::new().unwrap();
        let mut entropy = TestEntropy { fail: false };
        let _child = manager.create_initialized_thread(
            &mut process, 2, 1, plan, &mut entropy,
        ).unwrap();

        // reset drops the owning GuestMemory and records the destroyed epoch.
        process.reset();
        assert!(!process.has_address_space());
        manager.clear_after_address_space_destroyed(&mut process).unwrap();
        assert_eq!(manager.processor_slots_in_use(), 0);
        assert_eq!(manager.thread_local_region_count(), 0);
        assert_eq!(process.thread_count(), 0);
    }

    #[test]
    fn manager_abi_self_check_matches_fixed_native_limits() {
        assert!(GuestThreadResourceManager::abi_self_check());
        assert_eq!(GuestProcessorSlotPool::for_guest_process().unwrap().capacity(), 64);
    }
}
