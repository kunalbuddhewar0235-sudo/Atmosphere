//! Rust-owned event synchronization objects and process-scoped handles.
//!
//! Event read/write handles remain entries in GuestProcessSession's one typed
//! handle table. The endpoint registry gives those handles rights and shared
//! signal-state semantics without creating a duplicate handle namespace.

use crate::guest_handles::{GuestHandle, GuestHandleError, GuestHandleObject, GUEST_HANDLE_TABLE_CAPACITY};
use crate::guest_process::{GuestProcessError, GuestProcessSession, GuestProcessState};
use crate::guest_sync_abi::{GuestSyncSvcResult, GuestSyncSvcAbi, HorizonSyncSvcId};
use crate::horizon_svc::{GuestSvcContext, GuestSvcDisposition, GuestSvcResult};
use crate::guest_thread_resources::GuestThreadLocalRegionProvider;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AddressSpaceEpoch {
    identity: u64,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestEventEndpoint {
    object_id: u64,
    signal_id: u64,
    writable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestEventSignal {
    signal_id: u64,
    signaled: bool,
}

/// Owns event endpoint rights and shared signal state for one process
/// address-space incarnation. All handle identity remains process-owned.
pub struct GuestSyncRuntime {
    owner: Option<AddressSpaceEpoch>,
    next_object_id: u64,
    endpoints: Vec<GuestEventEndpoint>,
    signals: Vec<GuestEventSignal>,
}

impl Default for GuestSyncRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestSyncRuntime {
    pub fn new() -> Self {
        Self {
            owner: None,
            next_object_id: 1,
            endpoints: Vec::new(),
            signals: Vec::new(),
        }
    }

    fn bind_or_validate_owner(
        &mut self,
        process: &GuestProcessSession,
    ) -> Result<(), GuestSyncSvcResult> {
        if process.state() != GuestProcessState::Ready {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        let epoch = AddressSpaceEpoch {
            identity: process.lifecycle_identity(),
            generation: process.lifecycle_generation(),
        };
        if epoch.identity == 0 || epoch.generation == 0 {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        match self.owner {
            None => {
                self.owner = Some(epoch);
                Ok(())
            }
            Some(owner) if owner == epoch => Ok(()),
            Some(_) => Err(GuestSyncSvcResult::InvalidState),
        }
    }

    fn validate_owner(
        &self,
        process: &GuestProcessSession,
    ) -> Result<(), GuestSyncSvcResult> {
        if process.state() != GuestProcessState::Ready {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        let epoch = AddressSpaceEpoch {
            identity: process.lifecycle_identity(),
            generation: process.lifecycle_generation(),
        };
        if epoch.identity == 0 || epoch.generation == 0 || self.owner != Some(epoch) {
            return Err(GuestSyncSvcResult::InvalidState);
        }
        Ok(())
    }

    fn allocate_object_id(&mut self) -> Result<u64, GuestSyncSvcResult> {
        if self.next_object_id == 0 {
            return Err(GuestSyncSvcResult::OutOfResource);
        }
        let id = self.next_object_id;
        self.next_object_id = id.checked_add(1).unwrap_or(0);
        Ok(id)
    }

    fn map_process_error(error: GuestProcessError) -> GuestSyncSvcResult {
        match error {
            GuestProcessError::Handle(GuestHandleError::OutOfHandles) => {
                GuestSyncSvcResult::OutOfHandles
            }
            GuestProcessError::InvalidState => GuestSyncSvcResult::InvalidState,
            GuestProcessError::Handle(
                GuestHandleError::InvalidObjectId
                | GuestHandleError::InvariantFailure,
            ) => GuestSyncSvcResult::OutOfResource,
            GuestProcessError::Handle(_) => GuestSyncSvcResult::InvalidHandle,
            _ => GuestSyncSvcResult::InvalidState,
        }
    }

    fn event_endpoint(
        &self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<GuestEventEndpoint, GuestSyncSvcResult> {
        let object_id = match process.handle_object(handle)
            .map_err(Self::map_process_error)?
        {
            GuestHandleObject::Event { object_id } => object_id,
            _ => return Err(GuestSyncSvcResult::InvalidHandle),
        };
        self.endpoints.iter()
            .find(|endpoint| endpoint.object_id == object_id)
            .copied()
            .ok_or(GuestSyncSvcResult::InvalidHandle)
    }

    fn signal_index(&self, signal_id: u64) -> Option<usize> {
        self.signals.iter().position(|signal| signal.signal_id == signal_id)
    }

    /// Create one writable and one readable endpoint sharing a single signal.
    /// Returns handles in native ABI order: write handle first, read handle second.
    pub fn create_event_pair(
        &mut self,
        process: &mut GuestProcessSession,
        initially_signaled: bool,
    ) -> Result<(GuestHandle, GuestHandle), GuestSyncSvcResult> {
        self.bind_or_validate_owner(process)?;
        if process.handle_count() > GUEST_HANDLE_TABLE_CAPACITY.saturating_sub(2) {
            return Err(GuestSyncSvcResult::OutOfHandles);
        }
        self.endpoints.try_reserve_exact(2)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;
        self.signals.try_reserve(1)
            .map_err(|_| GuestSyncSvcResult::OutOfResource)?;

        let write_object_id = self.allocate_object_id()?;
        let read_object_id = self.allocate_object_id()?;
        if self.endpoints.iter().any(|endpoint| {
            endpoint.object_id == write_object_id || endpoint.object_id == read_object_id
        }) {
            return Err(GuestSyncSvcResult::OutOfResource);
        }

        let write_handle = process.insert_event_handle(write_object_id)
            .map_err(Self::map_process_error)?;
        let read_handle = match process.insert_event_handle(read_object_id) {
            Ok(handle) => handle,
            Err(error) => {
                if process.close_handle(write_handle).is_err() {
                    return Err(GuestSyncSvcResult::OutOfResource);
                }
                return Err(Self::map_process_error(error));
            }
        };

        // Use the write endpoint's unique object ID as the shared signal ID.
        self.signals.push(GuestEventSignal {
            signal_id: write_object_id,
            signaled: initially_signaled,
        });
        self.endpoints.push(GuestEventEndpoint {
            object_id: write_object_id,
            signal_id: write_object_id,
            writable: true,
        });
        self.endpoints.push(GuestEventEndpoint {
            object_id: read_object_id,
            signal_id: write_object_id,
            writable: false,
        });
        Ok((write_handle, read_handle))
    }

    pub fn duplicate_handle(
        &mut self,
        process: &mut GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<GuestHandle, GuestSyncSvcResult> {
        self.validate_owner(process)?;
        match process.handle_object(handle).map_err(Self::map_process_error)? {
            GuestHandleObject::Event { object_id } => {
                if !self.endpoints.iter().any(|endpoint| endpoint.object_id == object_id) {
                    return Err(GuestSyncSvcResult::InvalidHandle);
                }
            }
            _ => {}
        }
        process.duplicate_handle(handle).map_err(Self::map_process_error)
    }

    pub fn signal_event(
        &mut self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> GuestSyncSvcResult {
        if self.validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        let endpoint = match self.event_endpoint(process, handle) {
            Ok(endpoint) => endpoint,
            Err(error) => return error,
        };
        if !endpoint.writable {
            return GuestSyncSvcResult::InvalidHandle;
        }
        let Some(index) = self.signal_index(endpoint.signal_id) else {
            return GuestSyncSvcResult::InvalidHandle;
        };
        self.signals[index].signaled = true;
        GuestSyncSvcResult::Success
    }

    /// ClearEvent is idempotent and accepts either endpoint of an event pair.
    pub fn clear_event(
        &mut self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> GuestSyncSvcResult {
        if self.validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        let endpoint = match self.event_endpoint(process, handle) {
            Ok(endpoint) => endpoint,
            Err(error) => return error,
        };
        let Some(index) = self.signal_index(endpoint.signal_id) else {
            return GuestSyncSvcResult::InvalidHandle;
        };
        self.signals[index].signaled = false;
        GuestSyncSvcResult::Success
    }

    /// ResetSignal is distinct from ClearEvent: only the readable endpoint
    /// may reset, and an already-unsignaled event returns InvalidState.
    pub fn reset_signal(
        &mut self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> GuestSyncSvcResult {
        if self.validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        let endpoint = match self.event_endpoint(process, handle) {
            Ok(endpoint) => endpoint,
            Err(error) => return error,
        };
        if endpoint.writable {
            return GuestSyncSvcResult::InvalidHandle;
        }
        let Some(index) = self.signal_index(endpoint.signal_id) else {
            return GuestSyncSvcResult::InvalidHandle;
        };
        if !self.signals[index].signaled {
            return GuestSyncSvcResult::InvalidState;
        }
        self.signals[index].signaled = false;
        GuestSyncSvcResult::Success
    }

    pub fn is_signaled(
        &self,
        process: &GuestProcessSession,
        handle: GuestHandle,
    ) -> Result<bool, GuestSyncSvcResult> {
        self.validate_owner(process)?;
        let endpoint = self.event_endpoint(process, handle)?;
        let index = self.signal_index(endpoint.signal_id)
            .ok_or(GuestSyncSvcResult::InvalidHandle)?;
        Ok(self.signals[index].signaled)
    }

    /// Close one alias. Endpoint metadata is released only after its final
    /// handle alias closes; shared signal state is released after both endpoints
    /// (and all of their aliases) are gone.
    pub fn close_handle(
        &mut self,
        process: &mut GuestProcessSession,
        handle: GuestHandle,
    ) -> GuestSyncSvcResult {
        if self.validate_owner(process).is_err() {
            return GuestSyncSvcResult::InvalidState;
        }
        let object = match process.handle_object(handle) {
            Ok(object) => object,
            Err(_) => return GuestSyncSvcResult::InvalidHandle,
        };
        if process.close_handle(handle).is_err() {
            return GuestSyncSvcResult::InvalidHandle;
        }
        let GuestHandleObject::Event { object_id } = object else {
            return GuestSyncSvcResult::Success;
        };

        if process.handle_object_reference_count(object) == 0 {
            let Some(position) = self.endpoints.iter()
                .position(|endpoint| endpoint.object_id == object_id)
            else {
                return GuestSyncSvcResult::InvalidHandle;
            };
            let removed = self.endpoints.remove(position);
            if !self.endpoints.iter().any(|endpoint| endpoint.signal_id == removed.signal_id) {
                if let Some(signal) = self.signal_index(removed.signal_id) {
                    self.signals.remove(signal);
                }
            }
        }
        GuestSyncSvcResult::Success
    }

    /// Dispatch event-related Horizon SVCs after the CPU has yielded at an
    /// SVC boundary. Unsupported sync SVCs return None for a later runtime.
    pub fn dispatch_event_svc(
        &mut self,
        process: &mut GuestProcessSession,
        svc_number: u32,
        context: &mut GuestSvcContext,
    ) -> Option<GuestSvcResult> {
        let svc = match svc_number {
            value if value == HorizonSyncSvcId::CreateEvent as u32 => HorizonSyncSvcId::CreateEvent,
            value if value == HorizonSyncSvcId::SignalEvent as u32 => HorizonSyncSvcId::SignalEvent,
            value if value == HorizonSyncSvcId::ClearEvent as u32 => HorizonSyncSvcId::ClearEvent,
            value if value == HorizonSyncSvcId::CloseHandle as u32 => HorizonSyncSvcId::CloseHandle,
            value if value == HorizonSyncSvcId::ResetSignal as u32 => HorizonSyncSvcId::ResetSignal,
            _ => return None,
        };

        let mut disposition = GuestSvcDisposition::Handled;
        let result = match svc {
            HorizonSyncSvcId::CreateEvent => {
                let write_address = context.x[0];
                let read_address = context.x[1];
                let pointers_valid = process.address_space().is_some_and(|memory| {
                    GuestSyncSvcAbi::validate_handle_output_pointers(
                        memory, write_address, read_address,
                    )
                });
                if !pointers_valid {
                    GuestSyncSvcResult::InvalidPointer
                } else {
                    match self.create_event_pair(process, false) {
                        Err(error) => error,
                        Ok((write_handle, read_handle)) => {
                            let write_ok = process.address_space_mut().is_some_and(|memory| {
                                GuestSyncSvcAbi::write_handle(memory, write_address, write_handle)
                            });
                            let read_ok = write_ok && process.address_space_mut().is_some_and(|memory| {
                                GuestSyncSvcAbi::write_handle(memory, read_address, read_handle)
                            });
                            if write_ok && read_ok {
                                GuestSyncSvcResult::Success
                            } else {
                                let write_close = self.close_handle(process, write_handle);
                                let read_close = self.close_handle(process, read_handle);
                                if write_close != GuestSyncSvcResult::Success
                                    || read_close != GuestSyncSvcResult::Success
                                {
                                    disposition = GuestSvcDisposition::ProcessExit;
                                    GuestSyncSvcResult::OutOfResource
                                } else {
                                    GuestSyncSvcResult::InvalidPointer
                                }
                            }
                        }
                    }
                }
            }
            HorizonSyncSvcId::SignalEvent => {
                self.signal_event(process, context.x[0] as u32)
            }
            HorizonSyncSvcId::ClearEvent => {
                self.clear_event(process, context.x[0] as u32)
            }
            HorizonSyncSvcId::CloseHandle => {
                self.close_handle(process, context.x[0] as u32)
            }
            HorizonSyncSvcId::ResetSignal => {
                self.reset_signal(process, context.x[0] as u32)
            }
            _ => return None,
        };
        context.x[0] = result as u32 as u64;
        Some(GuestSvcResult {
            disposition,
            svc_number,
        })
    }

    pub fn endpoint_count(&self) -> usize {
        self.endpoints.len()
    }

    pub fn signal_count(&self) -> usize {
        self.signals.len()
    }

    /// Clear runtime-owned metadata on process teardown. IDs remain monotonic
    /// for the runtime lifetime so stale endpoint identities are never reused.
    pub fn reset(&mut self) {
        self.owner = None;
        self.endpoints.clear();
        self.signals.clear();
    }

    pub fn abi_self_check() -> bool {
        GUEST_HANDLE_TABLE_CAPACITY == 1024
            && GuestSyncSvcResult::Success as u32 == 0
            && GuestSyncSvcResult::InvalidHandle as u32 == 0xE401
            && GuestSyncSvcResult::InvalidState as u32 == 0xFA01
            && core::mem::size_of::<GuestHandle>() == core::mem::size_of::<u32>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{GuestMemory, Permissions, PAGE_SIZE};

    fn ready_process() -> GuestProcessSession {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        let mut process = GuestProcessSession::new();
        process.create(memory).unwrap();
        process.bind_address_space_owner(0x44).unwrap();
        process.begin_loading().unwrap();
        process.finish_loading().unwrap();
        process
    }

    #[test]
    fn event_pair_endpoints_share_signal_but_enforce_distinct_rights() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        assert_ne!(write, read);
        assert_eq!(process.handle_count(), 2);
        assert_eq!(runtime.endpoint_count(), 2);
        assert_eq!(runtime.signal_count(), 1);
        assert!(!runtime.is_signaled(&process, read).unwrap());

        assert_eq!(runtime.signal_event(&process, read), GuestSyncSvcResult::InvalidHandle);
        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::Success);
        assert!(runtime.is_signaled(&process, read).unwrap());
        assert_eq!(runtime.reset_signal(&process, write), GuestSyncSvcResult::InvalidHandle);
        assert_eq!(runtime.reset_signal(&process, read), GuestSyncSvcResult::Success);
        assert!(!runtime.is_signaled(&process, write).unwrap());

        // ClearEvent is allowed through either endpoint and is idempotent.
        assert_eq!(runtime.clear_event(&process, read), GuestSyncSvcResult::Success);
        assert_eq!(runtime.clear_event(&process, read), GuestSyncSvcResult::Success);
    }

    #[test]
    fn duplicated_endpoint_keeps_rights_and_last_alias_controls_lifetime() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, true).unwrap();
        let write_alias = runtime.duplicate_handle(&mut process, write).unwrap();
        assert_eq!(runtime.endpoint_count(), 2);
        assert_eq!(runtime.signal_event(&process, write_alias), GuestSyncSvcResult::Success);

        assert_eq!(runtime.close_handle(&mut process, write), GuestSyncSvcResult::Success);
        assert_eq!(runtime.endpoint_count(), 2);
        assert_eq!(runtime.signal_event(&process, write_alias), GuestSyncSvcResult::Success);
        assert_eq!(runtime.close_handle(&mut process, write_alias), GuestSyncSvcResult::Success);
        assert_eq!(runtime.endpoint_count(), 1);
        assert_eq!(runtime.signal_count(), 1);
        assert_eq!(runtime.is_signaled(&process, read), Ok(true));

        assert_eq!(runtime.close_handle(&mut process, read), GuestSyncSvcResult::Success);
        assert_eq!(runtime.endpoint_count(), 0);
        assert_eq!(runtime.signal_count(), 0);
        assert_eq!(process.handle_count(), 0);
    }

    #[test]
    fn event_runtime_rejects_wrong_object_types_and_cross_process_reuse() {
        let mut process = ready_process();
        let mut other_process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let (write, _) = runtime.create_event_pair(&mut process, false).unwrap();
        let process_handle = process.register_process_handle().unwrap();
        assert_eq!(
            runtime.signal_event(&process, process_handle),
            GuestSyncSvcResult::InvalidHandle,
        );
        assert_eq!(
            runtime.signal_event(&other_process, write),
            GuestSyncSvcResult::InvalidState,
        );
        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::Success);
        runtime.reset();
        assert_eq!(runtime.signal_event(&process, write), GuestSyncSvcResult::InvalidState);
        other_process.reset();
    }

    #[test]
    fn event_object_ids_are_monotonic_and_exhaustion_is_reported() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        runtime.next_object_id = u64::MAX;
        assert_eq!(
            runtime.create_event_pair(&mut process, false),
            Err(GuestSyncSvcResult::OutOfResource),
        );
        assert_eq!(process.handle_count(), 0);
        assert_eq!(runtime.endpoint_count(), 0);
        assert_eq!(runtime.signal_count(), 0);
    }

    #[test]
    fn create_event_svc_rejects_invalid_output_pair_before_allocating_handles() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let mut context = GuestSvcContext {
            x: [0x1000, 0x9000, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };

        let result = runtime.dispatch_event_svc(
            &mut process,
            HorizonSyncSvcId::CreateEvent as u32,
            &mut context,
        ).unwrap();
        assert_eq!(result.disposition, GuestSvcDisposition::Handled);
        assert_eq!(context.x[0], GuestSyncSvcResult::InvalidPointer as u32 as u64);
        assert_eq!(process.handle_count(), 0);
        assert_eq!(runtime.endpoint_count(), 0);
        assert_eq!(runtime.signal_count(), 0);
    }

    #[test]
    fn final_endpoint_close_reclaims_shared_signal_once() {
        let mut process = ready_process();
        let mut runtime = GuestSyncRuntime::new();
        let (write, read) = runtime.create_event_pair(&mut process, false).unwrap();
        let read_alias = runtime.duplicate_handle(&mut process, read).unwrap();
        assert_eq!(runtime.close_handle(&mut process, read), GuestSyncSvcResult::Success);
        assert_eq!(runtime.signal_count(), 1);
        assert_eq!(runtime.close_handle(&mut process, write), GuestSyncSvcResult::Success);
        assert_eq!(runtime.signal_count(), 1);
        assert_eq!(runtime.close_handle(&mut process, read_alias), GuestSyncSvcResult::Success);
        assert_eq!(runtime.signal_count(), 0);
    }
}
