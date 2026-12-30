//! Rust-owned guest processor-slot and thread-local-region ownership primitives.
//!
//! This ports the bounded processor-ID pool and retryable TLR ownership ledger
//! used by the native guest process executor. It intentionally does not create
//! Dynarmic adapters, guest threads, typed handles, or dispatch CreateThread.
//! The address-space provider is an explicit adapter boundary so host tests can
//! inject allocation, release, and lifecycle-epoch failures deterministically.

pub const MAX_GUEST_PROCESSOR_SLOTS: usize = 64;
pub const GUEST_THREAD_LOCAL_REGION_SIZE: u64 = 0x200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestThreadResourceError {
    InvalidCapacity,
    AllocationFailure,
    ProcessorSlotsExhausted,
    InvalidProcessorSlot,
    InvalidThreadId,
    DuplicateThreadId,
    ReservationNotFound,
    ReservationAlreadyAssigned,
    InvalidAddress,
    InvalidAddressSpace,
    AddressSpaceMismatch,
    OutOfThreadResources,
    ReleaseFailed,
    InvariantFailure,
}

/// Reusable bounded processor IDs. The free list is preallocated in try_new,
/// so returning a slot during rollback cannot itself allocate.
#[derive(Clone, Debug)]
pub struct GuestProcessorSlotPool {
    capacity: usize,
    next: usize,
    free: Vec<usize>,
}

impl GuestProcessorSlotPool {
    pub fn try_new(capacity: usize) -> Result<Self, GuestThreadResourceError> {
        if capacity > MAX_GUEST_PROCESSOR_SLOTS {
            return Err(GuestThreadResourceError::InvalidCapacity);
        }
        let mut free = Vec::new();
        free.try_reserve_exact(capacity)
            .map_err(|_| GuestThreadResourceError::AllocationFailure)?;
        Ok(Self { capacity, next: 0, free })
    }

    pub fn for_guest_process() -> Result<Self, GuestThreadResourceError> {
        Self::try_new(MAX_GUEST_PROCESSOR_SLOTS)
    }

    pub fn acquire(&mut self) -> Result<usize, GuestThreadResourceError> {
        if let Some(id) = self.free.pop() {
            return Ok(id);
        }
        if self.next >= self.capacity {
            return Err(GuestThreadResourceError::ProcessorSlotsExhausted);
        }
        let id = self.next;
        self.next += 1;
        Ok(id)
    }

    pub fn release(&mut self, id: usize) -> Result<(), GuestThreadResourceError> {
        if id >= self.next || self.free.contains(&id) {
            return Err(GuestThreadResourceError::InvalidProcessorSlot);
        }
        // The free list has capacity >= capacity, and at most capacity
        // distinct IDs can be released, so this push cannot grow the vector.
        self.free.push(id);
        Ok(())
    }

    pub fn reset(&mut self) {
        self.next = 0;
        self.free.clear();
    }

    pub fn capacity(&self) -> usize { self.capacity }

    pub fn in_use(&self) -> usize {
        self.next - self.free.len()
    }

    pub fn abi_self_check() -> bool {
        MAX_GUEST_PROCESSOR_SLOTS == 64
            && core::mem::size_of::<usize>() == core::mem::size_of::<u64>()
    }
}

/// Adapter implemented by a process-owned guest address space.
///
/// Identity distinguishes different address-space objects. Generation changes
/// after a destructive clear/reset, so a stale retry record can never release a
/// new TLR that happens to reuse the same guest virtual address.
pub trait GuestThreadLocalRegionProvider {
    fn lifecycle_identity(&self) -> u64;
    fn lifecycle_generation(&self) -> u64;
    fn allocate_thread_local_region(
        &mut self,
    ) -> Result<u64, GuestThreadResourceError>;
    fn release_thread_local_region(&mut self, address: u64) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AddressSpaceEpoch {
    identity: u64,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThreadLocalRegionEntry {
    thread_id: u64,
    address: Option<u64>,
    epoch: AddressSpaceEpoch,
    pending: bool,
}

/// Tracks every TLR reservation until release is confirmed or its whole
/// address space is destroyed. Failed releases remain indexed for retry.
#[derive(Clone, Debug, Default)]
pub struct GuestThreadLocalRegionRegistry {
    entries: Vec<ThreadLocalRegionEntry>,
    pending_count: usize,
    epoch: Option<AddressSpaceEpoch>,
}

impl GuestThreadLocalRegionRegistry {
    pub fn new() -> Self { Self::default() }

    /// Reserve host bookkeeping before allocating guest TLS memory. This avoids
    /// a host allocation failure after the address space has committed a TLR.
    pub fn reserve(
        &mut self,
        thread_id: u64,
        memory: &impl GuestThreadLocalRegionProvider,
    ) -> Result<(), GuestThreadResourceError> {
        if thread_id == 0 {
            return Err(GuestThreadResourceError::InvalidThreadId);
        }
        let epoch = self.reconcile_epoch(memory)?;
        if self.entries.iter().any(|entry| entry.thread_id == thread_id) {
            return Err(GuestThreadResourceError::DuplicateThreadId);
        }
        self.entries.try_reserve(1)
            .map_err(|_| GuestThreadResourceError::AllocationFailure)?;
        self.entries.push(ThreadLocalRegionEntry {
            thread_id,
            address: None,
            epoch,
            pending: false,
        });
        Ok(())
    }

    pub fn set_address(
        &mut self,
        thread_id: u64,
        address: u64,
        memory: &impl GuestThreadLocalRegionProvider,
    ) -> Result<(), GuestThreadResourceError> {
        if address == 0 {
            return Err(GuestThreadResourceError::InvalidAddress);
        }
        let epoch = self.reconcile_epoch(memory)?;
        let entry = self.entries.iter_mut()
            .find(|entry| entry.thread_id == thread_id)
            .ok_or(GuestThreadResourceError::ReservationNotFound)?;
        if entry.epoch != epoch {
            return Err(GuestThreadResourceError::AddressSpaceMismatch);
        }
        if entry.address.is_some() {
            return Err(GuestThreadResourceError::ReservationAlreadyAssigned);
        }
        entry.address = Some(address);
        Ok(())
    }

    /// Retry old failed releases, reserve tracking storage, then allocate a TLR.
    pub fn allocate_for_thread(
        &mut self,
        thread_id: u64,
        memory: &mut impl GuestThreadLocalRegionProvider,
    ) -> Result<u64, GuestThreadResourceError> {
        let _ = self.retry_pending(memory)?;
        self.allocate_for_thread_after_pending_retry(thread_id, memory)
    }

    /// Allocate after the caller has synchronized pending ownership records.
    /// This avoids a second hidden retry that could release a TLR without
    /// allowing its process-thread diagnostic lease to be cleared.
    pub(crate) fn allocate_for_thread_after_pending_retry(
        &mut self,
        thread_id: u64,
        memory: &mut impl GuestThreadLocalRegionProvider,
    ) -> Result<u64, GuestThreadResourceError> {
        self.reserve(thread_id, memory)?;

        let address = match memory.allocate_thread_local_region() {
            Ok(address) if address != 0 => address,
            Ok(_) => {
                let _ = self.cancel_reservation(thread_id);
                return Err(GuestThreadResourceError::InvalidAddress);
            }
            Err(error) => {
                let _ = self.cancel_reservation(thread_id);
                return Err(error);
            }
        };

        match self.set_address(thread_id, address, memory) {
            Ok(()) => Ok(address),
            Err(_) => {
                // An unexpected epoch/invariant change must not silently orphan
                // a region. Rebind a current-epoch reservation when safe, then
                // either release now or retain a pending retry record.
                let epoch = AddressSpaceEpoch {
                    identity: memory.lifecycle_identity(),
                    generation: memory.lifecycle_generation(),
                };
                let tracked = if epoch.identity != 0 && epoch.generation != 0 {
                    if self.epoch == Some(epoch) {
                        if let Some(entry) = self.entries.iter_mut()
                            .find(|entry| entry.thread_id == thread_id)
                        {
                            if entry.epoch == epoch && entry.address.is_none() {
                                entry.address = Some(address);
                                true
                            } else {
                                false
                            }
                        } else if self.reserve(thread_id, memory).is_ok() {
                            if let Some(entry) = self.entries.iter_mut()
                                .find(|entry| entry.thread_id == thread_id)
                            {
                                entry.address = Some(address);
                                true
                            } else { false }
                        } else { false }
                    } else { false }
                } else { false };

                if tracked {
                    if memory.release_thread_local_region(address) {
                        self.remove_entry(thread_id);
                    } else if let Some(entry) = self.entries.iter_mut()
                        .find(|entry| entry.thread_id == thread_id)
                    {
                        if !entry.pending {
                            entry.pending = true;
                            self.pending_count += 1;
                        }
                    }
                } else {
                    // The returned provider is the only safe owner that may
                    // attempt immediate cleanup when this registry cannot bind.
                    let _ = memory.release_thread_local_region(address);
                }
                Err(GuestThreadResourceError::InvariantFailure)
            }
        }
    }

    /// Cancel only an unassigned reservation; assigned regions must be released.
    pub fn cancel_reservation(
        &mut self,
        thread_id: u64,
    ) -> Result<(), GuestThreadResourceError> {
        let index = self.entries.iter()
            .position(|entry| entry.thread_id == thread_id)
            .ok_or(GuestThreadResourceError::ReservationNotFound)?;
        if self.entries[index].address.is_some() || self.entries[index].pending {
            return Err(GuestThreadResourceError::ReservationAlreadyAssigned);
        }
        self.entries.remove(index);
        Ok(())
    }

    pub fn track(
        &mut self,
        thread_id: u64,
        address: u64,
        memory: &impl GuestThreadLocalRegionProvider,
    ) -> Result<(), GuestThreadResourceError> {
        self.reserve(thread_id, memory)?;
        if let Err(error) = self.set_address(thread_id, address, memory) {
            let _ = self.cancel_reservation(thread_id);
            return Err(error);
        }
        Ok(())
    }

    pub fn contains(&self, thread_id: u64) -> bool {
        self.entries.iter().any(|entry| entry.thread_id == thread_id)
    }

    pub fn release(
        &mut self,
        thread_id: u64,
        memory: &mut impl GuestThreadLocalRegionProvider,
    ) -> Result<(), GuestThreadResourceError> {
        let epoch = self.reconcile_epoch(memory)?;
        let index = self.entries.iter()
            .position(|entry| entry.thread_id == thread_id)
            .ok_or(GuestThreadResourceError::ReservationNotFound)?;
        let entry = self.entries[index];
        if entry.epoch != epoch {
            return Err(GuestThreadResourceError::AddressSpaceMismatch);
        }
        let address = entry.address.ok_or(GuestThreadResourceError::ReservationNotFound)?;
        if memory.release_thread_local_region(address) {
            self.remove_entry_at(index);
            Ok(())
        } else {
            if !self.entries[index].pending {
                self.entries[index].pending = true;
                self.pending_count += 1;
            }
            Err(GuestThreadResourceError::ReleaseFailed)
        }
    }

    /// Retry failed releases only; non-pending live TLRs are never touched.
    pub fn retry_pending(
        &mut self,
        memory: &mut impl GuestThreadLocalRegionProvider,
    ) -> Result<usize, GuestThreadResourceError> {
        let epoch = self.reconcile_epoch(memory)?;
        if self.pending_count == 0 {
            return Ok(0);
        }
        let mut released = 0usize;
        let mut index = 0usize;
        while index < self.entries.len() {
            let entry = self.entries[index];
            if !entry.pending {
                index += 1;
                continue;
            }
            let Some(address) = entry.address else {
                index += 1;
                continue;
            };
            if entry.epoch != epoch {
                return Err(GuestThreadResourceError::AddressSpaceMismatch);
            }
            if memory.release_thread_local_region(address) {
                self.remove_entry_at(index);
                released += 1;
            } else {
                index += 1;
            }
        }
        Ok(released)
    }

    /// Terminal cleanup attempts every TLR. Failures stay indexed for retry.
    pub fn release_all(
        &mut self,
        memory: &mut impl GuestThreadLocalRegionProvider,
    ) -> Result<bool, GuestThreadResourceError> {
        let epoch = self.reconcile_epoch(memory)?;
        let mut all_released = true;
        let mut index = 0usize;
        while index < self.entries.len() {
            let entry = self.entries[index];
            let Some(address) = entry.address else {
                all_released = false;
                index += 1;
                continue;
            };
            if entry.epoch != epoch {
                return Err(GuestThreadResourceError::AddressSpaceMismatch);
            }
            if memory.release_thread_local_region(address) {
                self.remove_entry_at(index);
            } else {
                if !self.entries[index].pending {
                    self.entries[index].pending = true;
                    self.pending_count += 1;
                }
                all_released = false;
                index += 1;
            }
        }
        Ok(all_released)
    }

    /// Call only after the entire owning address space has been destroyed.
    pub fn clear_after_address_space_destroyed(&mut self) {
        self.entries.clear();
        self.pending_count = 0;
        self.epoch = None;
    }

    pub fn size(&self) -> usize { self.entries.len() }
    pub fn pending_count(&self) -> usize { self.pending_count }

    /// Iterate the thread IDs whose TLR release is awaiting a successful retry.
    pub fn pending_thread_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.entries.iter()
            .filter(|entry| entry.pending)
            .map(|entry| entry.thread_id)
    }

    pub fn abi_self_check() -> bool {
        GUEST_THREAD_LOCAL_REGION_SIZE == 0x200
            && core::mem::size_of::<AddressSpaceEpoch>() == 16
            && core::mem::size_of::<ThreadLocalRegionEntry>() >= 40
    }

    fn reconcile_epoch(
        &mut self,
        memory: &impl GuestThreadLocalRegionProvider,
    ) -> Result<AddressSpaceEpoch, GuestThreadResourceError> {
        let identity = memory.lifecycle_identity();
        let generation = memory.lifecycle_generation();
        if identity == 0 || generation == 0 {
            return Err(GuestThreadResourceError::InvalidAddressSpace);
        }
        let current = AddressSpaceEpoch { identity, generation };
        match self.epoch {
            None => self.epoch = Some(current),
            Some(previous) if previous.identity != identity => {
                if !self.entries.is_empty() {
                    // A different provider does not prove the old address
                    // space was destroyed. Keep its cleanup records until the
                    // owner explicitly confirms whole-space destruction.
                    return Err(GuestThreadResourceError::AddressSpaceMismatch);
                }
                self.epoch = Some(current);
            }
            Some(previous) if previous.generation != generation => {
                // A destructive clear already invalidated every old TLR.
                self.entries.clear();
                self.pending_count = 0;
                self.epoch = Some(current);
            }
            Some(_) => {}
        }
        Ok(current)
    }

    fn remove_entry(&mut self, thread_id: u64) {
        if let Some(index) = self.entries.iter()
            .position(|entry| entry.thread_id == thread_id)
        {
            self.remove_entry_at(index);
        }
    }

    fn remove_entry_at(&mut self, index: usize) {
        if self.entries[index].pending {
            self.pending_count = self.pending_count.saturating_sub(1);
        }
        self.entries.remove(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct FakeTlsAddressSpace {
        identity: u64,
        generation: u64,
        next_address: u64,
        allocated: Vec<u64>,
        failing_address: u64,
        failures_remaining: usize,
        release_attempts: usize,
        allocation_attempts: usize,
        allocation_should_fail: bool,
    }

    impl FakeTlsAddressSpace {
        fn new(identity: u64) -> Self {
            Self {
                identity,
                generation: 1,
                next_address: 0x0000_0070_0000_0000,
                allocated: Vec::new(),
                failing_address: 0,
                failures_remaining: 0,
                release_attempts: 0,
                allocation_attempts: 0,
                allocation_should_fail: false,
            }
        }

        fn fail_address(&mut self, address: u64, attempts: usize) {
            self.failing_address = address;
            self.failures_remaining = attempts;
        }

        fn is_allocated(&self, address: u64) -> bool {
            self.allocated.contains(&address)
        }

        fn clear(&mut self) {
            self.allocated.clear();
            self.generation = self.generation.saturating_add(1);
        }
    }

    impl GuestThreadLocalRegionProvider for FakeTlsAddressSpace {
        fn lifecycle_identity(&self) -> u64 { self.identity }
        fn lifecycle_generation(&self) -> u64 { self.generation }

        fn allocate_thread_local_region(
            &mut self,
        ) -> Result<u64, GuestThreadResourceError> {
            self.allocation_attempts += 1;
            if self.allocation_should_fail {
                return Err(GuestThreadResourceError::OutOfThreadResources);
            }
            let address = self.next_address;
            self.next_address = self.next_address
                .checked_add(GUEST_THREAD_LOCAL_REGION_SIZE)
                .ok_or(GuestThreadResourceError::OutOfThreadResources)?;
            self.allocated.push(address);
            Ok(address)
        }

        fn release_thread_local_region(&mut self, address: u64) -> bool {
            self.release_attempts += 1;
            if address == self.failing_address && self.failures_remaining != 0 {
                self.failures_remaining -= 1;
                return false;
            }
            if let Some(index) = self.allocated.iter().position(|candidate| *candidate == address) {
                self.allocated.remove(index);
                true
            } else {
                false
            }
        }
    }

    #[test]
    fn processor_slot_pool_reuses_released_ids_after_exhaustion() {
        let mut pool = GuestProcessorSlotPool::try_new(4).unwrap();
        let ids: Vec<usize> = (0..4).map(|_| pool.acquire().unwrap()).collect();
        assert_eq!(ids, vec![0, 1, 2, 3]);
        assert_eq!(pool.in_use(), 4);
        assert_eq!(pool.acquire(), Err(GuestThreadResourceError::ProcessorSlotsExhausted));
        pool.release(1).unwrap();
        assert_eq!(pool.in_use(), 3);
        assert_eq!(pool.release(1), Err(GuestThreadResourceError::InvalidProcessorSlot));
        assert_eq!(pool.acquire(), Ok(1));
        assert_eq!(pool.in_use(), 4);
        assert_eq!(pool.acquire(), Err(GuestThreadResourceError::ProcessorSlotsExhausted));
        pool.release(3).unwrap();
        pool.release(0).unwrap();
        pool.release(2).unwrap();
        pool.release(1).unwrap();
        assert_eq!(pool.in_use(), 0);
        pool.reset();
        assert_eq!(pool.acquire(), Ok(0));
    }

    #[test]
    fn processor_slot_pool_handles_zero_capacity_and_invalid_ids() {
        assert!(matches!(
            GuestProcessorSlotPool::try_new(MAX_GUEST_PROCESSOR_SLOTS + 1),
            Err(GuestThreadResourceError::InvalidCapacity)
        ));
        let mut pool = GuestProcessorSlotPool::try_new(0).unwrap();
        assert_eq!(pool.capacity(), 0);
        assert_eq!(pool.acquire(), Err(GuestThreadResourceError::ProcessorSlotsExhausted));
        assert_eq!(pool.release(0), Err(GuestThreadResourceError::InvalidProcessorSlot));
    }

    #[test]
    fn registry_reserves_before_allocation_and_cancels_failed_allocations() {
        let mut memory = FakeTlsAddressSpace::new(7);
        let mut registry = GuestThreadLocalRegionRegistry::new();
        memory.allocation_should_fail = true;
        assert_eq!(
            registry.allocate_for_thread(1, &mut memory),
            Err(GuestThreadResourceError::OutOfThreadResources)
        );
        assert_eq!(registry.size(), 0);
        assert_eq!(registry.pending_count(), 0);
        memory.allocation_should_fail = false;
        let address = registry.allocate_for_thread(1, &mut memory).unwrap();
        assert_ne!(address, 0);
        assert!(registry.contains(1));
        assert_eq!(registry.size(), 1);
        assert_eq!(registry.pending_count(), 0);
        assert!(memory.is_allocated(address));
    }

    #[test]
    fn duplicate_thread_reservation_never_allocates_a_second_tls_region() {
        let mut memory = FakeTlsAddressSpace::new(8);
        let mut registry = GuestThreadLocalRegionRegistry::new();
        let first = registry.allocate_for_thread(1, &mut memory).unwrap();
        assert_eq!(memory.allocation_attempts, 1);
        assert_eq!(
            registry.allocate_for_thread(1, &mut memory),
            Err(GuestThreadResourceError::DuplicateThreadId)
        );
        assert_eq!(memory.allocation_attempts, 1);
        assert_eq!(memory.allocated, vec![first]);
        assert_eq!(registry.size(), 1);
    }

    #[test]
    fn registry_rejects_duplicate_thread_ids_and_unassigned_release() {
        let memory = FakeTlsAddressSpace::new(9);
        let mut registry = GuestThreadLocalRegionRegistry::new();
        registry.reserve(1, &memory).unwrap();
        assert_eq!(
            registry.reserve(1, &memory),
            Err(GuestThreadResourceError::DuplicateThreadId)
        );
        assert_eq!(
            registry.release(1, &mut FakeTlsAddressSpace::new(9)),
            Err(GuestThreadResourceError::ReservationNotFound)
        );
        registry.cancel_reservation(1).unwrap();
        assert_eq!(registry.size(), 0);
    }

    #[test]
    fn failed_release_remains_indexed_and_retry_does_not_touch_live_siblings() {
        let mut memory = FakeTlsAddressSpace::new(11);
        let mut registry = GuestThreadLocalRegionRegistry::new();
        let address_a = registry.allocate_for_thread(1, &mut memory).unwrap();
        let address_b = registry.allocate_for_thread(2, &mut memory).unwrap();
        assert_ne!(address_a, address_b);
        memory.fail_address(address_a, 1);
        assert_eq!(registry.release(1, &mut memory), Err(GuestThreadResourceError::ReleaseFailed));
        assert!(registry.contains(1));
        assert!(registry.contains(2));
        assert_eq!(registry.size(), 2);
        assert_eq!(registry.pending_count(), 1);
        assert!(memory.is_allocated(address_a));
        let attempts_before = memory.release_attempts;
        assert_eq!(registry.retry_pending(&mut memory), Ok(1));
        assert_eq!(memory.release_attempts - attempts_before, 1);
        assert!(!registry.contains(1));
        assert!(registry.contains(2));
        assert_eq!(registry.size(), 1);
        assert_eq!(registry.pending_count(), 0);
        assert!(!memory.is_allocated(address_a));
        assert!(memory.is_allocated(address_b));
    }

    #[test]
    fn release_all_keeps_failures_for_a_later_terminal_retry() {
        let mut memory = FakeTlsAddressSpace::new(13);
        let mut registry = GuestThreadLocalRegionRegistry::new();
        let address_a = registry.allocate_for_thread(1, &mut memory).unwrap();
        let _address_b = registry.allocate_for_thread(2, &mut memory).unwrap();
        memory.fail_address(address_a, 1);
        assert_eq!(registry.release_all(&mut memory), Ok(false));
        assert_eq!(registry.size(), 1);
        assert_eq!(registry.pending_count(), 1);
        assert_eq!(registry.retry_pending(&mut memory), Ok(1));
        assert_eq!(registry.size(), 0);
        assert_eq!(registry.pending_count(), 0);
        assert_eq!(memory.allocated.len(), 0);
    }

    #[test]
    fn address_space_generation_change_discards_invalidated_retry_records() {
        let mut memory = FakeTlsAddressSpace::new(17);
        let mut registry = GuestThreadLocalRegionRegistry::new();
        let address = registry.allocate_for_thread(1, &mut memory).unwrap();
        memory.fail_address(address, 5);
        assert_eq!(registry.release(1, &mut memory), Err(GuestThreadResourceError::ReleaseFailed));
        assert_eq!(registry.pending_count(), 1);
        memory.clear();
        let attempts = memory.release_attempts;
        assert_eq!(registry.retry_pending(&mut memory), Ok(0));
        assert_eq!(registry.size(), 0);
        assert_eq!(registry.pending_count(), 0);
        assert_eq!(memory.release_attempts, attempts);
    }

    #[test]
    fn address_space_identity_change_cannot_release_old_epoch_regions() {
        let mut first = FakeTlsAddressSpace::new(19);
        let mut registry = GuestThreadLocalRegionRegistry::new();
        let address = registry.allocate_for_thread(1, &mut first).unwrap();
        let mut other = FakeTlsAddressSpace::new(23);
        other.generation = 2; // Different identity and generation still do not prove teardown.
        assert_eq!(
            registry.release(1, &mut other),
            Err(GuestThreadResourceError::AddressSpaceMismatch)
        );
        assert!(first.is_allocated(address));
        assert!(registry.contains(1));
        registry.release(1, &mut first).unwrap();
        assert_eq!(registry.size(), 0);
        assert_eq!(registry.retry_pending(&mut other), Ok(0));
        assert_eq!(registry.size(), 0);
    }

    #[test]
    fn unassigned_reservation_blocks_terminal_release_and_address_space_teardown_clears_it() {
        let memory = FakeTlsAddressSpace::new(29);
        let mut registry = GuestThreadLocalRegionRegistry::new();
        registry.reserve(1, &memory).unwrap();
        assert_eq!(registry.release_all(&mut FakeTlsAddressSpace::new(29)), Ok(false));
        assert!(registry.contains(1));
        registry.clear_after_address_space_destroyed();
        assert_eq!(registry.size(), 0);
        assert_eq!(registry.pending_count(), 0);
        assert_eq!(registry.epoch, None);
    }

    #[test]
    fn transient_release_failures_remain_bounded_and_recoverable() {
        let mut memory = FakeTlsAddressSpace::new(31);
        let mut registry = GuestThreadLocalRegionRegistry::new();
        for cycle in 0..256u64 {
            let address = registry.allocate_for_thread(1000 + cycle, &mut memory).unwrap();
            memory.fail_address(address, 1);
            assert_eq!(
                registry.release(1000 + cycle, &mut memory),
                Err(GuestThreadResourceError::ReleaseFailed)
            );
            assert_eq!(registry.size(), 1);
            assert_eq!(registry.pending_count(), 1);
            assert_eq!(registry.retry_pending(&mut memory), Ok(1));
            assert_eq!(registry.size(), 0);
            assert_eq!(registry.pending_count(), 0);
            assert!(memory.allocated.is_empty());
        }
    }

    #[test]
    fn registry_abi_invariants_match_native_resource_limits() {
        assert!(GuestProcessorSlotPool::abi_self_check());
        assert!(GuestThreadLocalRegionRegistry::abi_self_check());
        assert_eq!(MAX_GUEST_PROCESSOR_SLOTS, 64);
        assert_eq!(GUEST_THREAD_LOCAL_REGION_SIZE, 0x200);
    }
}
