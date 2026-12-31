//! Bounded process-owned guest handles with Atmosphère-compatible encoding.
//!
//! This table models typed object identity and handle lifetime only. Kernel
//! wait queues, signaling, IPC ownership and pseudo-handles are separate work.

pub const GUEST_HANDLE_TABLE_CAPACITY: usize = 1024;
pub const GUEST_HANDLE_INDEX_MASK: u32 = 0x7FFF;
pub const GUEST_HANDLE_LINEAR_ID_MASK: u32 = 0x7FFF;
pub const GUEST_HANDLE_RESERVED_MASK: u32 = 0xC000_0000;
pub const GUEST_HANDLE_MAX_LINEAR_ID: u16 = GUEST_HANDLE_LINEAR_ID_MASK as u16;
pub type GuestHandle = u32;

use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_GUEST_KERNEL_OBJECT_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate a process-independent identity for a kernel object. Every
/// subsystem that creates transferable kernel objects uses this namespace so
/// process-local object counters cannot alias one another.
pub(crate) fn allocate_guest_kernel_object_id() -> Option<u64> {
    let mut current = NEXT_GUEST_KERNEL_OBJECT_ID.load(Ordering::Relaxed);
    loop {
        let next = current.checked_add(1)?;
        match NEXT_GUEST_KERNEL_OBJECT_ID.compare_exchange_weak(
            current,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) if current != 0 => return Some(current),
            Ok(_) => return None,
            Err(observed) => current = observed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GuestHandleType {
    Event = 0,
    Process = 1,
    Session = 2,
    Thread = 3,
    SharedMemory = 4,
    TransferMemory = 5,
    ServicePort = 6,
}

/// Thread/process incarnations prevent a recycled numeric ID from retargeting
/// an old open handle to a new object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestHandleObject {
    Event { object_id: u64 },
    Process { process_id: u64, process_generation: u64 },
    Session { object_id: u64 },
    Thread { thread_id: u64, thread_incarnation: u64 },
    /// Imported wait-only capability for a thread owned by another process incarnation.
    ThreadWait {
        process_id: u64,
        process_generation: u64,
        thread_id: u64,
        thread_incarnation: u64,
    },
    SharedMemory { object_id: u64 },
    TransferMemory { object_id: u64 },
    ServicePort { object_id: u64 },
}

impl GuestHandleObject {
    pub fn object_type(self) -> GuestHandleType {
        match self {
            Self::Event { .. } => GuestHandleType::Event,
            Self::Process { .. } => GuestHandleType::Process,
            Self::Session { .. } => GuestHandleType::Session,
            Self::Thread { .. } | Self::ThreadWait { .. } => GuestHandleType::Thread,
            Self::SharedMemory { .. } => GuestHandleType::SharedMemory,
            Self::TransferMemory { .. } => GuestHandleType::TransferMemory,
            Self::ServicePort { .. } => GuestHandleType::ServicePort,
        }
    }

    fn is_valid(self) -> bool {
        match self {
            Self::Event { object_id }
            | Self::Session { object_id }
            | Self::SharedMemory { object_id }
            | Self::TransferMemory { object_id }
            | Self::ServicePort { object_id } => object_id != 0,
            Self::Process { process_id, process_generation } => {
                process_id != 0 && process_generation != 0
            }
            Self::Thread { thread_id, thread_incarnation } => {
                thread_id != 0 && thread_incarnation != 0
            }
            Self::ThreadWait {
                process_id,
                process_generation,
                thread_id,
                thread_incarnation,
            } => {
                process_id != 0 && process_generation != 0
                    && thread_id != 0 && thread_incarnation != 0
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestHandleError {
    InvalidHandle,
    InvalidObjectId,
    InvalidType,
    OutOfHandles,
    InvariantFailure,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GuestHandleSlot {
    linear_id: u16,
    object: Option<GuestHandleObject>,
}

/// A single-owner fixed-capacity handle table.
///
/// Bits 0..14 encode the slot index, bits 15..29 encode a nonzero linear ID,
/// and bits 30..31 are reserved zero. Initial allocations descend from slot
/// 1023; removal pushes a slot onto the free-list head (LIFO reuse).
///
/// Linear IDs wrap after the full 15-bit nonzero cycle, matching the native
/// ABI. reset() preserves the next ID as a host-side safety extension; a new
/// table starts at generation one. Reuse after 32767 generations is an ABI
/// limitation and is intentionally not represented as unbounded protection.
pub struct GuestHandleTable {
    slots: [GuestHandleSlot; GUEST_HANDLE_TABLE_CAPACITY],
    free_slots: [u16; GUEST_HANDLE_TABLE_CAPACITY],
    free_count: usize,
    next_linear_id: u16,
}

impl Default for GuestHandleTable {
    fn default() -> Self { Self::new() }
}

impl GuestHandleTable {
    pub fn new() -> Self {
        let mut table = Self {
            slots: [GuestHandleSlot::default(); GUEST_HANDLE_TABLE_CAPACITY],
            free_slots: [0; GUEST_HANDLE_TABLE_CAPACITY],
            free_count: 0,
            next_linear_id: 1,
        };
        table.rebuild_free_list();
        table
    }

    pub fn insert(&mut self, object: GuestHandleObject) -> Result<GuestHandle, GuestHandleError> {
        if !object.is_valid() {
            return Err(GuestHandleError::InvalidObjectId);
        }
        if self.free_count == 0 {
            return Err(GuestHandleError::OutOfHandles);
        }

        let free_position = self.free_count - 1;
        let index = usize::from(self.free_slots[free_position]);
        if index >= GUEST_HANDLE_TABLE_CAPACITY || self.slots[index].object.is_some() {
            return Err(GuestHandleError::InvariantFailure);
        }

        let linear_id = self.allocate_linear_id();
        self.free_count = free_position;
        self.slots[index] = GuestHandleSlot { linear_id, object: Some(object) };
        Ok(encode_handle(index as u16, linear_id))
    }

    pub fn duplicate(&mut self, handle: GuestHandle) -> Result<GuestHandle, GuestHandleError> {
        let object = self.get(handle)?;
        self.insert(object)
    }

    pub fn get(&self, handle: GuestHandle) -> Result<GuestHandleObject, GuestHandleError> {
        self.resolve(handle)?.object.ok_or(GuestHandleError::InvalidHandle)
    }

    pub fn get_thread(&self, handle: GuestHandle) -> Result<(u64, u64), GuestHandleError> {
        match self.get(handle)? {
            GuestHandleObject::Thread { thread_id, thread_incarnation } => {
                Ok((thread_id, thread_incarnation))
            }
            _ => Err(GuestHandleError::InvalidType),
        }
    }

    pub fn get_process(&self, handle: GuestHandle) -> Result<(u64, u64), GuestHandleError> {
        match self.get(handle)? {
            GuestHandleObject::Process { process_id, process_generation } => {
                Ok((process_id, process_generation))
            }
            _ => Err(GuestHandleError::InvalidType),
        }
    }

    /// Return the first alias found by ascending slot index, matching the
    /// repository's native findThreadHandle scan.
    pub fn find_thread_handle(&self, thread_id: u64, incarnation: u64) -> Option<GuestHandle> {
        if thread_id == 0 || incarnation == 0 { return None; }
        self.slots.iter().enumerate().find_map(|(index, slot)| {
            (slot.object == Some(GuestHandleObject::Thread {
                thread_id, thread_incarnation: incarnation,
            })).then_some(encode_handle(index as u16, slot.linear_id))
        })
    }

    pub fn thread_reference_count(&self, thread_id: u64, incarnation: u64) -> usize {
        if thread_id == 0 || incarnation == 0 { return 0; }
        let target = GuestHandleObject::Thread {
            thread_id, thread_incarnation: incarnation,
        };
        self.slots.iter().filter(|slot| slot.object == Some(target)).count()
    }

    /// Count aliases to any exact typed object identity.
    pub fn object_reference_count(&self, object: GuestHandleObject) -> usize {
        if !object.is_valid() {
            return 0;
        }
        self.slots.iter().filter(|slot| slot.object == Some(object)).count()
    }

    pub fn process_reference_count(&self, process_id: u64, generation: u64) -> usize {
        if process_id == 0 || generation == 0 { return 0; }
        let target = GuestHandleObject::Process {
            process_id, process_generation: generation,
        };
        self.slots.iter().filter(|slot| slot.object == Some(target)).count()
    }

    /// Invalidate every alias of one object type during owner-process teardown.
    /// Slot generations are retained, so old numeric handles cannot resolve if
    /// the same slot is subsequently reused.
    pub fn remove_all_of_type(&mut self, object_type: GuestHandleType) -> usize {
        let mut removed = 0usize;
        for index in 0..self.slots.len() {
            if self.slots[index].object.is_some_and(|object| object.object_type() == object_type) {
                self.slots[index].object = None;
                if self.free_count < GUEST_HANDLE_TABLE_CAPACITY {
                    self.free_slots[self.free_count] = index as u16;
                    self.free_count += 1;
                    removed += 1;
                }
            }
        }
        removed
    }

    pub fn remove(&mut self, handle: GuestHandle) -> Result<GuestHandleObject, GuestHandleError> {
        let index = usize::from(decode_index(handle));
        let object = self.get(handle)?;
        if self.free_count >= GUEST_HANDLE_TABLE_CAPACITY {
            return Err(GuestHandleError::InvariantFailure);
        }
        self.slots[index] = GuestHandleSlot::default();
        self.free_slots[self.free_count] = index as u16;
        self.free_count += 1;
        Ok(object)
    }

    /// Remove a set of distinct handle aliases atomically. Every handle is
    /// resolved and output storage is reserved before any slot is released.
    pub fn remove_many(
        &mut self,
        handles: &[GuestHandle],
    ) -> Result<Vec<GuestHandleObject>, GuestHandleError> {
        let free_after = self.free_count.checked_add(handles.len())
            .ok_or(GuestHandleError::InvariantFailure)?;
        if free_after > GUEST_HANDLE_TABLE_CAPACITY {
            return Err(GuestHandleError::InvariantFailure);
        }

        let mut objects = Vec::new();
        objects.try_reserve_exact(handles.len())
            .map_err(|_| GuestHandleError::OutOfHandles)?;
        for (index, handle) in handles.iter().copied().enumerate() {
            if handles[..index].contains(&handle) {
                return Err(GuestHandleError::InvalidHandle);
            }
            objects.push(self.get(handle)?);
        }

        // All operations below are bounded array writes with capacity already
        // proven above. No validation or allocation remains after mutation.
        for handle in handles.iter().copied() {
            let index = usize::from(decode_index(handle));
            self.slots[index] = GuestHandleSlot::default();
            self.free_slots[self.free_count] = index as u16;
            self.free_count += 1;
        }
        Ok(objects)
    }

    pub fn is_valid(&self, handle: GuestHandle) -> bool { self.resolve(handle).is_ok() }
    pub fn count(&self) -> usize { GUEST_HANDLE_TABLE_CAPACITY - self.free_count }
    pub fn capacity(&self) -> usize { GUEST_HANDLE_TABLE_CAPACITY }

    /// Clear open handles and restore free-list order without rewinding the
    /// generation sequence, so handles from the prior session remain stale.
    pub fn reset(&mut self) {
        self.slots = [GuestHandleSlot::default(); GUEST_HANDLE_TABLE_CAPACITY];
        self.rebuild_free_list();
    }

    pub fn next_linear_id(&self) -> u16 { self.next_linear_id }

    pub fn abi_self_check() -> bool {
        GUEST_HANDLE_TABLE_CAPACITY == 1024
            && GUEST_HANDLE_INDEX_MASK == 0x7FFF
            && GUEST_HANDLE_LINEAR_ID_MASK == 0x7FFF
            && GUEST_HANDLE_RESERVED_MASK == 0xC000_0000
            && GUEST_HANDLE_MAX_LINEAR_ID == 0x7FFF
            && GuestHandleType::Thread as u8 == 3
            && GuestHandleType::Process as u8 == 1
            && GuestHandleType::SharedMemory as u8 == 4
            && GuestHandleType::TransferMemory as u8 == 5
            && GuestHandleType::ServicePort as u8 == 6
            && core::mem::size_of::<GuestHandle>() == 4
    }

    fn resolve(&self, handle: GuestHandle) -> Result<&GuestHandleSlot, GuestHandleError> {
        if handle == 0 || (handle & GUEST_HANDLE_RESERVED_MASK) != 0 {
            return Err(GuestHandleError::InvalidHandle);
        }
        let index = (handle & GUEST_HANDLE_INDEX_MASK) as usize;
        let linear_id = ((handle >> 15) & GUEST_HANDLE_LINEAR_ID_MASK) as u16;
        if index >= GUEST_HANDLE_TABLE_CAPACITY || linear_id == 0 {
            return Err(GuestHandleError::InvalidHandle);
        }
        let slot = &self.slots[index];
        if slot.linear_id != linear_id || slot.object.is_none() {
            return Err(GuestHandleError::InvalidHandle);
        }
        Ok(slot)
    }

    fn allocate_linear_id(&mut self) -> u16 {
        let value = self.next_linear_id;
        self.next_linear_id = if value == GUEST_HANDLE_MAX_LINEAR_ID { 1 } else { value + 1 };
        value
    }

    fn rebuild_free_list(&mut self) {
        for index in 0..GUEST_HANDLE_TABLE_CAPACITY {
            self.free_slots[index] = index as u16;
        }
        self.free_count = GUEST_HANDLE_TABLE_CAPACITY;
    }
}

const fn encode_handle(index: u16, linear_id: u16) -> GuestHandle {
    ((linear_id as u32) << 15) | index as u32
}
const fn decode_index(handle: GuestHandle) -> u16 {
    (handle & GUEST_HANDLE_INDEX_MASK) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: u64) -> GuestHandleObject { GuestHandleObject::Event { object_id: id } }
    fn thread(id: u64, incarnation: u64) -> GuestHandleObject {
        GuestHandleObject::Thread { thread_id: id, thread_incarnation: incarnation }
    }

    #[test]
    fn layout_starts_at_highest_slot_with_generation_one() {
        let mut table = GuestHandleTable::new();
        let handle = table.insert(event(1)).unwrap();
        assert_eq!(handle & GUEST_HANDLE_INDEX_MASK, 1023);
        assert_eq!((handle >> 15) & GUEST_HANDLE_LINEAR_ID_MASK, 1);
        assert_eq!(handle & GUEST_HANDLE_RESERVED_MASK, 0);
        assert_eq!(table.get(handle), Ok(event(1)));
    }

    #[test]
    fn initial_free_list_allocates_descending_indices() {
        let mut table = GuestHandleTable::new();
        let handles: Vec<_> = (1..=3).map(|id| table.insert(event(id)).unwrap()).collect();
        assert_eq!(handles[0] & GUEST_HANDLE_INDEX_MASK, 1023);
        assert_eq!(handles[1] & GUEST_HANDLE_INDEX_MASK, 1022);
        assert_eq!(handles[2] & GUEST_HANDLE_INDEX_MASK, 1021);
    }

    #[test]
    fn removal_reuses_last_freed_slot_with_a_new_generation() {
        let mut table = GuestHandleTable::new();
        let first = table.insert(event(1)).unwrap();
        let second = table.insert(event(2)).unwrap();
        assert_eq!(table.remove(first), Ok(event(1)));
        assert_eq!(table.remove(second), Ok(event(2)));
        let replacement = table.insert(event(3)).unwrap();
        assert_eq!(replacement & GUEST_HANDLE_INDEX_MASK, second & GUEST_HANDLE_INDEX_MASK);
        assert_ne!(replacement, second);
        assert!(!table.is_valid(second));
    }

    #[test]
    fn remove_many_validates_the_entire_batch_before_mutating() {
        let mut table = GuestHandleTable::new();
        let first = table.insert(event(11)).unwrap();
        let second = table.insert(event(12)).unwrap();
        let before_count = table.count();

        assert_eq!(
            table.remove_many(&[first, 0x7FFF_FFFF]),
            Err(GuestHandleError::InvalidHandle),
        );
        assert_eq!(table.count(), before_count);
        assert_eq!(table.get(first), Ok(event(11)));
        assert_eq!(table.get(second), Ok(event(12)));

        assert_eq!(
            table.remove_many(&[first, first]),
            Err(GuestHandleError::InvalidHandle),
        );
        assert_eq!(table.count(), before_count);

        assert_eq!(table.remove_many(&[first, second]), Ok(vec![event(11), event(12)]));
        assert_eq!(table.count(), 0);
        assert!(!table.is_valid(first));
        assert!(!table.is_valid(second));
    }

    #[test]
    fn duplicate_aliases_reference_the_same_typed_object() {
        let mut table = GuestHandleTable::new();
        let original = table.insert(thread(22, 9)).unwrap();
        let duplicate = table.duplicate(original).unwrap();
        assert_ne!(original, duplicate);
        assert_eq!(table.get(original), table.get(duplicate));
        assert_eq!(table.thread_reference_count(22, 9), 2);
        assert_eq!(table.remove(duplicate), Ok(thread(22, 9)));
        assert!(table.is_valid(original));
        assert_eq!(table.thread_reference_count(22, 9), 1);
    }

    #[test]
    fn typed_lookups_reject_wrong_type() {
        let mut table = GuestHandleTable::new();
        let event_handle = table.insert(event(5)).unwrap();
        let process_handle = table.insert(GuestHandleObject::Process {
            process_id: 7, process_generation: 3,
        }).unwrap();
        assert_eq!(table.get_thread(event_handle), Err(GuestHandleError::InvalidType));
        assert_eq!(table.get_process(process_handle), Ok((7, 3)));
        assert_eq!(table.count(), 2);
    }

    #[test]
    fn rejects_zero_reserved_bits_zero_generation_and_invalid_index() {
        let mut table = GuestHandleTable::new();
        let handle = table.insert(event(1)).unwrap();
        assert_eq!(table.get(0), Err(GuestHandleError::InvalidHandle));
        assert_eq!(table.get(handle | 0x4000_0000), Err(GuestHandleError::InvalidHandle));
        assert_eq!(table.get(handle | 0x8000_0000), Err(GuestHandleError::InvalidHandle));
        assert_eq!(table.get(1024 | (1 << 15)), Err(GuestHandleError::InvalidHandle));
        assert_eq!(table.get(1023), Err(GuestHandleError::InvalidHandle));
        assert!(!table.is_valid(handle ^ (1 << 15)));
    }

    #[test]
    fn invalid_object_identity_is_rejected() {
        let mut table = GuestHandleTable::new();
        assert_eq!(table.insert(event(0)), Err(GuestHandleError::InvalidObjectId));
        assert_eq!(table.insert(thread(1, 0)), Err(GuestHandleError::InvalidObjectId));
        assert_eq!(table.insert(GuestHandleObject::Process {
            process_id: 1, process_generation: 0,
        }), Err(GuestHandleError::InvalidObjectId));
        assert_eq!(table.count(), 0);
    }

    #[test]
    fn capacity_is_bounded_and_recovers_after_close() {
        let mut table = GuestHandleTable::new();
        let mut handles = Vec::with_capacity(GUEST_HANDLE_TABLE_CAPACITY);
        for id in 1..=GUEST_HANDLE_TABLE_CAPACITY as u64 {
            handles.push(table.insert(event(id)).unwrap());
        }
        assert_eq!(table.count(), GUEST_HANDLE_TABLE_CAPACITY);
        assert_eq!(table.insert(event(2000)), Err(GuestHandleError::OutOfHandles));
        table.remove(handles[7]).unwrap();
        let replacement = table.insert(event(2000)).unwrap();
        assert_eq!(replacement & GUEST_HANDLE_INDEX_MASK, handles[7] & GUEST_HANDLE_INDEX_MASK);
        assert_eq!(table.count(), GUEST_HANDLE_TABLE_CAPACITY);
    }

    #[test]
    fn reset_invalidates_all_handles_but_preserves_generation_sequence() {
        let mut table = GuestHandleTable::new();
        let old = table.insert(event(1)).unwrap();
        table.reset();
        assert_eq!(table.count(), 0);
        assert!(!table.is_valid(old));
        let current = table.insert(event(2)).unwrap();
        assert_eq!(current & GUEST_HANDLE_INDEX_MASK, 1023);
        assert_eq!((current >> 15) & GUEST_HANDLE_LINEAR_ID_MASK, 2);
        assert_ne!(current, old);
    }

    #[test]
    fn linear_id_wrap_occurs_only_after_all_nonzero_ids_are_consumed() {
        let mut table = GuestHandleTable::new();
        let first = table.insert(event(1)).unwrap();
        table.remove(first).unwrap();
        for generation in 2..=GUEST_HANDLE_MAX_LINEAR_ID {
            let handle = table.insert(event(u64::from(generation))).unwrap();
            assert_eq!((handle >> 15) & GUEST_HANDLE_LINEAR_ID_MASK, u32::from(generation));
            assert!(!table.is_valid(first));
            table.remove(handle).unwrap();
        }
        let wrapped = table.insert(event(40_000)).unwrap();
        assert_eq!(wrapped, first);
        assert_eq!(table.get(first), Ok(event(40_000)));
    }

    #[test]
    fn reset_during_generation_cycle_does_not_rewind_or_revive_handles() {
        let mut table = GuestHandleTable::new();
        let first = table.insert(event(1)).unwrap();
        table.remove(first).unwrap();
        for generation in 2..=GUEST_HANDLE_MAX_LINEAR_ID {
            if generation % 257 == 0 {
                table.reset();
                assert!(!table.is_valid(first));
            }
            let handle = table.insert(event(u64::from(generation))).unwrap();
            assert_ne!(handle, first);
            assert!(!table.is_valid(first));
            table.remove(handle).unwrap();
        }
    }

    #[test]
    fn thread_lookup_uses_ascending_slot_order_and_incarnation() {
        let mut table = GuestHandleTable::new();
        let older_slot = table.insert(thread(10, 2)).unwrap();
        let newer_slot = table.insert(thread(10, 2)).unwrap();
        assert_eq!(table.find_thread_handle(10, 2), Some(newer_slot));
        assert_ne!(older_slot & GUEST_HANDLE_INDEX_MASK, newer_slot & GUEST_HANDLE_INDEX_MASK);
        assert_eq!(table.find_thread_handle(10, 1), None);
    }

    #[test]
    fn reference_counts_include_duplicate_aliases() {
        let mut table = GuestHandleTable::new();
        let thread_handle = table.insert(thread(3, 7)).unwrap();
        table.duplicate(thread_handle).unwrap();
        let process = GuestHandleObject::Process { process_id: 4, process_generation: 9 };
        table.insert(process).unwrap();
        let alias_source = table.find_thread_handle(3, 7).unwrap();
        table.duplicate(alias_source).unwrap();
        assert_eq!(table.thread_reference_count(3, 7), 3);
        assert_eq!(table.process_reference_count(4, 9), 1);
    }

    #[test]
    fn abi_layout_and_capacity_are_stable() {
        let table = GuestHandleTable::new();
        assert!(GuestHandleTable::abi_self_check());
        assert_eq!(table.capacity(), 1024);
        assert_eq!(table.count(), 0);
        assert_eq!(table.next_linear_id(), 1);
    }
}
