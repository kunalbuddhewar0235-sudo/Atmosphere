//! Generation-safe metadata registry for device-scoped Vulkan resources.
//!
//! This registry owns only resource identities and dependency metadata. Vulkan
//! handles, shared_ptr leases, queue submissions and destruction stay in C++.

use std::alloc::{alloc, Layout};
use std::collections::VecDeque;
use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard};

pub const MAX_RESOURCES: usize = 65_536;
pub const MAX_DEPENDENCIES_PER_RESOURCE: usize = 64;
pub const MIN_RESOURCE_KIND: u32 = 1;
pub const MAX_RESOURCE_KIND: u32 = 7;
pub const MAX_RESOURCES_PER_PIN_OPERATION: usize = 4_096;

pub const PIN_KIND_GPU_MAPPING: u32 = 1;
pub const PIN_KIND_IN_FLIGHT: u32 = 2;

pub const STATUS_OK: i32 = 0;
pub const STATUS_INVALID_ARGUMENT: i32 = -1;
pub const STATUS_STALE_ID: i32 = -2;
pub const STATUS_DUPLICATE_DEPENDENCY: i32 = -3;
pub const STATUS_TOO_MANY_DEPENDENCIES: i32 = -4;
pub const STATUS_DEPENDENCY_IN_USE: i32 = -5;
pub const STATUS_RESOURCE_LIMIT: i32 = -6;
pub const STATUS_DEPENDENCY_COUNT_OVERFLOW: i32 = -7;
pub const STATUS_KIND_MISMATCH: i32 = -8;
pub const STATUS_RESOURCE_PINNED: i32 = -9;
pub const STATUS_PIN_COUNT_OVERFLOW: i32 = -10;
pub const STATUS_PIN_NOT_HELD: i32 = -11;
pub const STATUS_DUPLICATE_RESOURCE: i32 = -12;
pub const STATUS_ALLOCATION_FAILURE: i32 = -13;

fn reserve_vec<T>(values: &mut Vec<T>, additional: usize) -> Result<(), i32> {
    values.try_reserve(additional).map_err(|_| STATUS_ALLOCATION_FAILURE)
}

fn try_heap_value_with<T>(
    value: T,
    allocate: impl FnOnce(Layout) -> *mut u8,
) -> Result<NonNull<T>, T> {
    let layout = Layout::new::<T>();
    let Some(pointer) = NonNull::new(allocate(layout).cast::<T>()) else {
        return Err(value);
    };
    // SAFETY: pointer is a fresh, correctly aligned allocation of Layout::new::<T>().
    unsafe { pointer.as_ptr().write(value) };
    Ok(pointer)
}

fn try_heap_value<T>(value: T) -> Result<NonNull<T>, T> {
    try_heap_value_with(value, |layout| unsafe { alloc(layout) })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ResourceRegistryStats {
    pub active_resources: u64,
    pub allocated_slots: u64,
    pub reusable_slots: u64,
}

#[derive(Clone, Debug)]
struct ResourceRecord {
    kind: u32,
    dependent_count: u32,
    gpu_mapping_pin_count: u32,
    in_flight_pin_count: u32,
    dependencies: Vec<u64>,
}

#[derive(Default)]
struct Slot {
    generation: u32,
    record: Option<ResourceRecord>,
}

#[derive(Default)]
struct State {
    slots: Vec<Slot>,
    free_slots: VecDeque<u32>,
    active_resources: u64,
}

pub struct ResourceRegistry {
    state: Mutex<State>,
}

impl Default for ResourceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceRegistry {
    pub fn new() -> Self {
        Self { state: Mutex::new(State::default()) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn decode(id: u64) -> Result<(usize, u32), i32> {
        let encoded_slot = (id & 0xffff_ffff) as u32;
        let generation = (id >> 32) as u32;
        if encoded_slot == 0 || generation == 0 {
            return Err(STATUS_STALE_ID);
        }
        Ok(((encoded_slot - 1) as usize, generation))
    }

    fn resolve(state: &State, id: u64) -> Result<usize, i32> {
        let (index, generation) = Self::decode(id)?;
        let Some(slot) = state.slots.get(index) else {
            return Err(STATUS_STALE_ID);
        };
        if slot.generation != generation || slot.record.is_none() {
            return Err(STATUS_STALE_ID);
        }
        Ok(index)
    }

    fn encode(index: usize, generation: u32) -> u64 {
        (u64::from(generation) << 32) | (index as u64 + 1)
    }

    /// Register an immutable resource node and its dependency edges.
    /// Edges always point to already registered nodes, so cycles cannot form.
    pub fn register(&self, kind: u32, dependencies: &[u64]) -> Result<u64, i32> {
        if !(MIN_RESOURCE_KIND..=MAX_RESOURCE_KIND).contains(&kind) {
            return Err(STATUS_INVALID_ARGUMENT);
        }
        if dependencies.len() > MAX_DEPENDENCIES_PER_RESOURCE {
            return Err(STATUS_TOO_MANY_DEPENDENCIES);
        }

        let mut state = self.lock();
        // Stage all dependency metadata before changing slot or reference counts.
        // Dependency count is capped at 64, so duplicate validation is
        // allocation-free. Only the immutable edge vector needs staging.
        let mut staged_dependencies = Vec::new();
        reserve_vec(&mut staged_dependencies, dependencies.len())?;
        staged_dependencies.extend_from_slice(dependencies);
        let mut dependency_indices = [0usize; MAX_DEPENDENCIES_PER_RESOURCE];
        for (position, &dependency) in dependencies.iter().enumerate() {
            if dependencies[..position].contains(&dependency) {
                return Err(STATUS_DUPLICATE_DEPENDENCY);
            }
            let index = Self::resolve(&state, dependency)?;
            let record = state.slots.get(index)
                .and_then(|slot| slot.record.as_ref())
                .ok_or(STATUS_STALE_ID)?;
            if record.dependent_count == u32::MAX {
                return Err(STATUS_DEPENDENCY_COUNT_OVERFLOW);
            }
            dependency_indices[position] = index;
        }

        // Reserve both the slot vector and enough free-list capacity for every
        // slot that could eventually be retired. Release then never allocates.
        let reuse_index = state.free_slots.front().copied();
        let future_slot_count = state.slots.len()
            .checked_add(usize::from(reuse_index.is_none()))
            .ok_or(STATUS_RESOURCE_LIMIT)?;
        let additional_free_capacity = future_slot_count.saturating_sub(state.free_slots.len());
        state.free_slots.try_reserve(additional_free_capacity)
            .map_err(|_| STATUS_ALLOCATION_FAILURE)?;
        let index = if let Some(index) = reuse_index {
            index as usize
        } else {
            if state.slots.len() >= MAX_RESOURCES {
                return Err(STATUS_RESOURCE_LIMIT);
            }
            reserve_vec(&mut state.slots, 1)?;
            state.slots.len()
        };
        // New slots have generation 1 and are not in the vector until the
        // allocation-free publish section below. Only reused slots may be read.
        let generation = if reuse_index.is_some() {
            let slot = state.slots.get(index).ok_or(STATUS_STALE_ID)?;
            if slot.generation == 0 || slot.record.is_some() {
                return Err(STATUS_STALE_ID);
            }
            slot.generation
        } else {
            1
        };

        // From here onward every operation is allocation-free. The dependency
        // indices were resolved and capacity-checked above while this same
        // registry lock was held. Still handle a broken invariant explicitly
        // and roll back any increments plus the provisional slot publication.
        if let Some(free_index) = reuse_index {
            let popped = state.free_slots.pop_front();
            debug_assert_eq!(popped, Some(free_index));
        } else {
            state.slots.push(Slot { generation: 1, record: None });
        }
        let mut incremented = 0usize;
        for &dependency_index in &dependency_indices[..dependencies.len()] {
            let Some(record) = state.slots.get_mut(dependency_index)
                .and_then(|slot| slot.record.as_mut())
            else {
                for &previous in &dependency_indices[..incremented] {
                    if let Some(record) = state.slots.get_mut(previous)
                        .and_then(|slot| slot.record.as_mut())
                    {
                        record.dependent_count = record.dependent_count.saturating_sub(1);
                    }
                }
                if let Some(free_index) = reuse_index {
                    state.free_slots.push_front(free_index);
                } else {
                    state.slots.pop();
                }
                return Err(STATUS_STALE_ID);
            };
            record.dependent_count += 1;
            incremented += 1;
        }
        state.slots[index].record = Some(ResourceRecord {
            kind,
            dependent_count: 0,
            gpu_mapping_pin_count: 0,
            in_flight_pin_count: 0,
            dependencies: staged_dependencies,
        });
        state.active_resources += 1;
        Ok(Self::encode(index, generation))
    }

    /// Release a node only after all registered dependants have been released.
    /// Reusing a slot changes its generation, invalidating every stale ID.
    pub fn release(&self, id: u64) -> i32 {
        let mut state = self.lock();
        let index = match Self::resolve(&state, id) {
            Ok(index) => index,
            Err(status) => return status,
        };
        let Some(record) = state.slots[index].record.as_ref() else {
            return STATUS_STALE_ID;
        };
        if record.dependent_count != 0 {
            return STATUS_DEPENDENCY_IN_USE;
        }
        if record.gpu_mapping_pin_count != 0 || record.in_flight_pin_count != 0 {
            return STATUS_RESOURCE_PINNED;
        }
        // Validate and retain every outgoing edge before mutating the graph.
        // The fixed array is bounded by MAX_DEPENDENCIES_PER_RESOURCE, so
        // release remains allocation-free.
        let mut dependency_indices = [0usize; MAX_DEPENDENCIES_PER_RESOURCE];
        let dependency_count = record.dependencies.len();
        for (position, &dependency) in record.dependencies.iter().enumerate() {
            let dependency_index = match Self::resolve(&state, dependency) {
                Ok(index) => index,
                Err(_) => return STATUS_STALE_ID,
            };
            let Some(dependency_record) = state.slots.get(dependency_index)
                .and_then(|slot| slot.record.as_ref())
            else {
                return STATUS_STALE_ID;
            };
            if dependency_record.dependent_count == 0 {
                return STATUS_STALE_ID;
            }
            dependency_indices[position] = dependency_index;
        }

        // All edges were checked under the same lock. If an internal invariant
        // is nevertheless broken, restore any decremented counts before
        // returning so the resource graph remains unchanged.
        let mut decremented = 0usize;
        for &dependency_index in &dependency_indices[..dependency_count] {
            let Some(dependency_record) = state.slots.get_mut(dependency_index)
                .and_then(|slot| slot.record.as_mut())
            else {
                for &previous in &dependency_indices[..decremented] {
                    if let Some(record) = state.slots.get_mut(previous)
                        .and_then(|slot| slot.record.as_mut())
                    {
                        record.dependent_count = record.dependent_count.saturating_add(1);
                    }
                }
                return STATUS_STALE_ID;
            };
            dependency_record.dependent_count -= 1;
            decremented += 1;
        }
        let Some(record) = state.slots[index].record.take() else {
            for &dependency_index in &dependency_indices[..decremented] {
                if let Some(dependency_record) = state.slots.get_mut(dependency_index)
                    .and_then(|slot| slot.record.as_mut())
                {
                    dependency_record.dependent_count =
                        dependency_record.dependent_count.saturating_add(1);
                }
            }
            return STATUS_STALE_ID;
        };
        state.active_resources = state.active_resources.saturating_sub(1);

        // Never wrap a generation. A slot at u32::MAX is retired permanently.
        if state.slots[index].generation != u32::MAX {
            state.slots[index].generation += 1;
            state.free_slots.push_back(index as u32);
        }
        STATUS_OK
    }

    pub fn validate(&self, id: u64, expected_kind: u32) -> i32 {
        let state = self.lock();
        let index = match Self::resolve(&state, id) {
            Ok(index) => index,
            Err(status) => return status,
        };
        let Some(record) = state.slots[index].record.as_ref() else {
            return STATUS_STALE_ID;
        };
        if expected_kind != 0 && record.kind != expected_kind {
            return STATUS_KIND_MISMATCH;
        }
        STATUS_OK
    }

    /// Increment one class of lifetime pin for a batch of resources.
    ///
    /// The operation is atomic: every ID, duplicate and counter is validated
    /// before any count changes. Mapping pins protect guest GPU-VA mappings;
    /// in-flight pins protect resources referenced by accepted Vulkan work.
    pub fn pin_many(&self, resource_ids: &[u64], pin_kind: u32) -> i32 {
        if pin_kind != PIN_KIND_GPU_MAPPING && pin_kind != PIN_KIND_IN_FLIGHT {
            return STATUS_INVALID_ARGUMENT;
        }
        if resource_ids.len() > MAX_RESOURCES_PER_PIN_OPERATION {
            return STATUS_RESOURCE_LIMIT;
        }

        let mut state = self.lock();
        // Validate the complete batch before mutating any pin. The bounded
        // operation size makes duplicate detection without temporary storage
        // preferable to an allocation that could fail during GPU submission.
        for (position, &resource_id) in resource_ids.iter().enumerate() {
            if resource_ids[..position].contains(&resource_id) {
                return STATUS_DUPLICATE_RESOURCE;
            }
            let index = match Self::resolve(&state, resource_id) {
                Ok(index) => index,
                Err(status) => return status,
            };
            let Some(record) = state.slots[index].record.as_ref() else {
                return STATUS_STALE_ID;
            };
            let count = if pin_kind == PIN_KIND_GPU_MAPPING {
                record.gpu_mapping_pin_count
            } else {
                record.in_flight_pin_count
            };
            if count == u32::MAX {
                return STATUS_PIN_COUNT_OVERFLOW;
            }
        }

        for &resource_id in resource_ids {
            let index = match Self::resolve(&state, resource_id) {
                Ok(index) => index,
                Err(status) => return status, // unreachable under the same lock
            };
            if let Some(record) = state.slots[index].record.as_mut() {
                if pin_kind == PIN_KIND_GPU_MAPPING {
                    record.gpu_mapping_pin_count += 1;
                } else {
                    record.in_flight_pin_count += 1;
                }
            }
        }
        STATUS_OK
    }

    pub fn unpin_many(&self, resource_ids: &[u64], pin_kind: u32) -> i32 {
        if pin_kind != PIN_KIND_GPU_MAPPING && pin_kind != PIN_KIND_IN_FLIGHT {
            return STATUS_INVALID_ARGUMENT;
        }
        if resource_ids.len() > MAX_RESOURCES_PER_PIN_OPERATION {
            return STATUS_RESOURCE_LIMIT;
        }

        let mut state = self.lock();
        for (position, &resource_id) in resource_ids.iter().enumerate() {
            if resource_ids[..position].contains(&resource_id) {
                return STATUS_DUPLICATE_RESOURCE;
            }
            let index = match Self::resolve(&state, resource_id) {
                Ok(index) => index,
                Err(status) => return status,
            };
            let Some(record) = state.slots[index].record.as_ref() else {
                return STATUS_STALE_ID;
            };
            let count = if pin_kind == PIN_KIND_GPU_MAPPING {
                record.gpu_mapping_pin_count
            } else {
                record.in_flight_pin_count
            };
            if count == 0 {
                return STATUS_PIN_NOT_HELD;
            }
        }

        for &resource_id in resource_ids {
            let index = match Self::resolve(&state, resource_id) {
                Ok(index) => index,
                Err(status) => return status, // unreachable under the same lock
            };
            if let Some(record) = state.slots[index].record.as_mut() {
                if pin_kind == PIN_KIND_GPU_MAPPING {
                    record.gpu_mapping_pin_count -= 1;
                } else {
                    record.in_flight_pin_count -= 1;
                }
            }
        }
        STATUS_OK
    }

    pub fn stats(&self) -> ResourceRegistryStats {
        let state = self.lock();
        ResourceRegistryStats {
            active_resources: state.active_resources,
            allocated_slots: state.slots.len() as u64,
            reusable_slots: state.free_slots.len() as u64,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ResourceRegistryStatsFfi {
    pub active_resources: u64,
    pub allocated_slots: u64,
    pub reusable_slots: u64,
}

#[repr(C)]
pub struct ResourceRegistryOpaque {
    registry: ResourceRegistry,
}

#[no_mangle]
pub extern "C" fn peanuts_vulkan_resource_registry_create() -> *mut ResourceRegistryOpaque {
    let value = ResourceRegistryOpaque { registry: ResourceRegistry::new() };
    match try_heap_value(value) {
        Ok(pointer) => pointer.as_ptr(),
        Err(_value) => core::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn peanuts_vulkan_resource_registry_destroy(
    registry: *mut ResourceRegistryOpaque,
) {
    if !registry.is_null() {
        drop(unsafe { Box::from_raw(registry) });
    }
}

#[no_mangle]
pub unsafe extern "C" fn peanuts_vulkan_resource_registry_register(
    registry: *mut ResourceRegistryOpaque,
    kind: u32,
    dependencies: *const u64,
    dependency_count: usize,
    out_resource_id: *mut u64,
) -> i32 {
    let Some(registry) = (unsafe { registry.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    if out_resource_id.is_null()
        || dependency_count > MAX_DEPENDENCIES_PER_RESOURCE
        || (dependency_count != 0 && dependencies.is_null())
    {
        return if dependency_count > MAX_DEPENDENCIES_PER_RESOURCE {
            STATUS_TOO_MANY_DEPENDENCIES
        } else {
            STATUS_INVALID_ARGUMENT
        };
    }
    let dependency_slice = if dependency_count == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(dependencies, dependency_count) }
    };
    match registry.registry.register(kind, dependency_slice) {
        Ok(id) => {
            unsafe { *out_resource_id = id; }
            STATUS_OK
        }
        Err(status) => status,
    }
}

#[no_mangle]
pub unsafe extern "C" fn peanuts_vulkan_resource_registry_release(
    registry: *mut ResourceRegistryOpaque,
    resource_id: u64,
) -> i32 {
    let Some(registry) = (unsafe { registry.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    registry.registry.release(resource_id)
}

#[no_mangle]
pub unsafe extern "C" fn peanuts_vulkan_resource_registry_validate(
    registry: *mut ResourceRegistryOpaque,
    resource_id: u64,
    expected_kind: u32,
) -> i32 {
    let Some(registry) = (unsafe { registry.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    registry.registry.validate(resource_id, expected_kind)
}

/// Atomically pin a bounded set of resources. Pin kind 1 is a guest GPU
/// mapping; pin kind 2 is a resource referenced by in-flight Vulkan work.
#[no_mangle]
pub unsafe extern "C" fn peanuts_vulkan_resource_registry_pin_many(
    registry: *mut ResourceRegistryOpaque,
    resource_ids: *const u64,
    resource_count: usize,
    pin_kind: u32,
) -> i32 {
    let Some(registry) = (unsafe { registry.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    if resource_count > MAX_RESOURCES_PER_PIN_OPERATION
        || (resource_count != 0 && resource_ids.is_null())
    {
        return if resource_count > MAX_RESOURCES_PER_PIN_OPERATION {
            STATUS_RESOURCE_LIMIT
        } else {
            STATUS_INVALID_ARGUMENT
        };
    }
    let ids = if resource_count == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(resource_ids, resource_count) }
    };
    registry.registry.pin_many(ids, pin_kind)
}

/// Atomically release a bounded set of mapping or in-flight resource pins.
#[no_mangle]
pub unsafe extern "C" fn peanuts_vulkan_resource_registry_unpin_many(
    registry: *mut ResourceRegistryOpaque,
    resource_ids: *const u64,
    resource_count: usize,
    pin_kind: u32,
) -> i32 {
    let Some(registry) = (unsafe { registry.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    if resource_count > MAX_RESOURCES_PER_PIN_OPERATION
        || (resource_count != 0 && resource_ids.is_null())
    {
        return if resource_count > MAX_RESOURCES_PER_PIN_OPERATION {
            STATUS_RESOURCE_LIMIT
        } else {
            STATUS_INVALID_ARGUMENT
        };
    }
    let ids = if resource_count == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(resource_ids, resource_count) }
    };
    registry.registry.unpin_many(ids, pin_kind)
}

#[no_mangle]
pub unsafe extern "C" fn peanuts_vulkan_resource_registry_get_stats(
    registry: *mut ResourceRegistryOpaque,
    output: *mut ResourceRegistryStatsFfi,
) -> i32 {
    let Some(registry) = (unsafe { registry.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    if output.is_null() {
        return STATUS_INVALID_ARGUMENT;
    }
    let stats = registry.registry.stats();
    unsafe {
        *output = ResourceRegistryStatsFfi {
            active_resources: stats.active_resources,
            allocated_slots: stats.allocated_slots,
            reusable_slots: stats.reusable_slots,
        };
    }
    STATUS_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn release_is_blocked_by_mapping_and_in_flight_pins() {
        let registry = ResourceRegistry::new();
        let buffer = registry.register(1, &[]).unwrap();

        assert_eq!(registry.pin_many(&[buffer], PIN_KIND_GPU_MAPPING), STATUS_OK);
        assert_eq!(registry.pin_many(&[buffer], PIN_KIND_IN_FLIGHT), STATUS_OK);
        assert_eq!(registry.release(buffer), STATUS_RESOURCE_PINNED);

        assert_eq!(registry.unpin_many(&[buffer], PIN_KIND_GPU_MAPPING), STATUS_OK);
        assert_eq!(registry.release(buffer), STATUS_RESOURCE_PINNED);
        assert_eq!(registry.unpin_many(&[buffer], PIN_KIND_IN_FLIGHT), STATUS_OK);
        assert_eq!(registry.release(buffer), STATUS_OK);
    }

    #[test]
    fn pin_batch_validation_is_atomic_for_duplicates_and_stale_ids() {
        let registry = ResourceRegistry::new();
        let first = registry.register(1, &[]).unwrap();
        let second = registry.register(1, &[]).unwrap();
        let stale = second ^ (1u64 << 32);

        assert_eq!(
            registry.pin_many(&[first, first], PIN_KIND_IN_FLIGHT),
            STATUS_DUPLICATE_RESOURCE
        );
        assert_eq!(
            registry.pin_many(&[first, stale], PIN_KIND_IN_FLIGHT),
            STATUS_STALE_ID
        );
        // Neither failed batch may have pinned its valid first element.
        assert_eq!(registry.release(first), STATUS_OK);
        assert_eq!(registry.release(second), STATUS_OK);
    }

    #[test]
    fn unpin_batch_underflow_does_not_partially_release() {
        let registry = ResourceRegistry::new();
        let first = registry.register(1, &[]).unwrap();
        let second = registry.register(1, &[]).unwrap();

        assert_eq!(registry.pin_many(&[first], PIN_KIND_IN_FLIGHT), STATUS_OK);
        assert_eq!(
            registry.unpin_many(&[first, second], PIN_KIND_IN_FLIGHT),
            STATUS_PIN_NOT_HELD
        );
        // The first count is still held because validation failed before mutation.
        assert_eq!(registry.release(first), STATUS_RESOURCE_PINNED);
        assert_eq!(registry.unpin_many(&[first], PIN_KIND_IN_FLIGHT), STATUS_OK);
        assert_eq!(registry.release(first), STATUS_OK);
        assert_eq!(registry.release(second), STATUS_OK);
    }

    #[test]
    fn mapping_and_in_flight_pin_kinds_are_independent() {
        let registry = ResourceRegistry::new();
        let image = registry.register(2, &[]).unwrap();

        assert_eq!(registry.pin_many(&[image], PIN_KIND_GPU_MAPPING), STATUS_OK);
        assert_eq!(registry.pin_many(&[image], PIN_KIND_IN_FLIGHT), STATUS_OK);
        assert_eq!(registry.unpin_many(&[image], PIN_KIND_IN_FLIGHT), STATUS_OK);
        assert_eq!(registry.release(image), STATUS_RESOURCE_PINNED);
        assert_eq!(registry.unpin_many(&[image], PIN_KIND_GPU_MAPPING), STATUS_OK);
        assert_eq!(registry.release(image), STATUS_OK);
    }

    #[test]
    fn pin_counter_overflow_fails_without_mutating_the_record() {
        let registry = ResourceRegistry::new();
        let buffer = registry.register(1, &[]).unwrap();
        let (index, _) = ResourceRegistry::decode(buffer).unwrap();
        {
            let mut state = registry.lock();
            state.slots[index]
                .record
                .as_mut()
                .unwrap()
                .in_flight_pin_count = u32::MAX;
        }

        assert_eq!(
            registry.pin_many(&[buffer], PIN_KIND_IN_FLIGHT),
            STATUS_PIN_COUNT_OVERFLOW
        );
        assert_eq!(registry.release(buffer), STATUS_RESOURCE_PINNED);
        {
            let mut state = registry.lock();
            state.slots[index]
                .record
                .as_mut()
                .unwrap()
                .in_flight_pin_count = 0;
        }
        assert_eq!(registry.release(buffer), STATUS_OK);
    }

    #[test]
    fn invalid_pin_kind_and_oversized_batch_are_rejected() {
        let registry = ResourceRegistry::new();
        let buffer = registry.register(1, &[]).unwrap();
        assert_eq!(registry.pin_many(&[buffer], 0), STATUS_INVALID_ARGUMENT);
        let oversized = vec![buffer; MAX_RESOURCES_PER_PIN_OPERATION + 1];
        assert_eq!(
            registry.pin_many(&oversized, PIN_KIND_IN_FLIGHT),
            STATUS_RESOURCE_LIMIT
        );
        assert_eq!(registry.release(buffer), STATUS_OK);
    }

    #[test]
    fn dependency_must_be_live_and_duplicate_edges_are_rejected() {
        let registry = ResourceRegistry::new();
        let image = registry.register(2, &[]).unwrap();
        assert_eq!(registry.register(3, &[image, image]), Err(STATUS_DUPLICATE_DEPENDENCY));
        assert_eq!(registry.register(3, &[image ^ (1u64 << 32)]), Err(STATUS_STALE_ID));
        assert_eq!(registry.validate(image, 2), STATUS_OK);
        assert_eq!(registry.validate(image, 3), STATUS_KIND_MISMATCH);
    }

    #[test]
    fn dependency_cannot_be_released_until_dependant_is_released() {
        let registry = ResourceRegistry::new();
        let image = registry.register(2, &[]).unwrap();
        let view = registry.register(3, &[image]).unwrap();
        let descriptor = registry.register(7, &[view]).unwrap();

        assert_eq!(registry.release(image), STATUS_DEPENDENCY_IN_USE);
        assert_eq!(registry.release(view), STATUS_DEPENDENCY_IN_USE);
        assert_eq!(registry.release(descriptor), STATUS_OK);
        assert_eq!(registry.release(view), STATUS_OK);
        assert_eq!(registry.release(image), STATUS_OK);
        assert_eq!(registry.stats().active_resources, 0);
    }

    #[test]
    fn released_ids_are_stale_after_slot_reuse() {
        let registry = ResourceRegistry::new();
        let first = registry.register(4, &[]).unwrap();
        assert_eq!(registry.release(first), STATUS_OK);
        let second = registry.register(4, &[]).unwrap();
        assert_ne!(first, second);
        assert_eq!(registry.validate(first, 0), STATUS_STALE_ID);
        assert_eq!(registry.release(first), STATUS_STALE_ID);
        assert_eq!(registry.release(second), STATUS_OK);
    }

    #[test]
    fn dependency_list_bound_is_enforced() {
        let registry = ResourceRegistry::new();
        let mut roots = Vec::new();
        for _ in 0..=MAX_DEPENDENCIES_PER_RESOURCE {
            roots.push(registry.register(1, &[]).unwrap());
        }
        assert_eq!(
            registry.register(7, &roots),
            Err(STATUS_TOO_MANY_DEPENDENCIES)
        );
        for id in roots { assert_eq!(registry.release(id), STATUS_OK); }
    }


    #[test]
    fn registry_resource_capacity_is_hard_bounded() {
        let registry = ResourceRegistry::new();
        let mut ids = Vec::with_capacity(MAX_RESOURCES);
        for _ in 0..MAX_RESOURCES {
            ids.push(registry.register(1, &[]).unwrap());
        }
        assert_eq!(registry.register(1, &[]), Err(STATUS_RESOURCE_LIMIT));
        assert_eq!(registry.stats().active_resources, MAX_RESOURCES as u64);
        for id in ids { assert_eq!(registry.release(id), STATUS_OK); }
        assert_eq!(registry.stats().active_resources, 0);
    }

    #[test]
    fn exhausted_generation_slot_is_retired_instead_of_wrapping() {
        let registry = ResourceRegistry::new();
        let first = registry.register(1, &[]).unwrap();
        let (index, _) = ResourceRegistry::decode(first).unwrap();
        {
            let mut state = registry.lock();
            state.slots[index].generation = u32::MAX;
        }
        let terminal_id = ResourceRegistry::encode(index, u32::MAX);
        assert_eq!(registry.release(terminal_id), STATUS_OK);
        let next = registry.register(1, &[]).unwrap();
        let (next_index, _) = ResourceRegistry::decode(next).unwrap();
        assert_ne!(index, next_index);
        assert_eq!(registry.release(next), STATUS_OK);
    }

    #[test]
    fn concurrent_register_validate_release_is_serialized() {
        let registry = Arc::new(ResourceRegistry::new());
        let mut workers = Vec::new();
        for worker in 0..8u32 {
            let registry = Arc::clone(&registry);
            workers.push(thread::spawn(move || {
                for item in 0..128u32 {
                    let kind = (worker + item) % MAX_RESOURCE_KIND + 1;
                    let id = registry.register(kind, &[]).unwrap();
                    assert_eq!(registry.validate(id, kind), STATUS_OK);
                    assert_eq!(registry.release(id), STATUS_OK);
                }
            }));
        }
        for worker in workers { worker.join().unwrap(); }
        assert_eq!(registry.stats().active_resources, 0);
    }
}

/// Exercise the C-facing registry lifecycle used by the Android adapter.
pub fn abi_self_check() -> bool {
    let registry = ResourceRegistry::new();
    let root = match registry.register(1, &[]) {
        Ok(id) => id,
        Err(_) => return false,
    };
    let child = match registry.register(2, &[root]) {
        Ok(id) => id,
        Err(_) => return false,
    };
    let valid = registry.validate(child, 2) == STATUS_OK
        && registry.release(root) == STATUS_DEPENDENCY_IN_USE;
    let released = registry.release(child) == STATUS_OK
        && registry.release(root) == STATUS_OK;
    valid && released && registry.stats().active_resources == 0
}

#[cfg(test)]
mod allocation_failure_tests {
    use super::*;

    #[test]
    fn fallible_heap_owner_returns_value_on_allocation_failure() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct DropProbe<'a>(&'a AtomicBool);
        impl Drop for DropProbe<'_> {
            fn drop(&mut self) { self.0.store(true, Ordering::SeqCst); }
        }
        let dropped = AtomicBool::new(false);
        let result = try_heap_value_with(DropProbe(&dropped), |_layout| core::ptr::null_mut());
        let value = match result {
            Ok(_) => panic!("injected allocation failure unexpectedly succeeded"),
            Err(value) => value,
        };
        assert!(!dropped.load(Ordering::SeqCst));
        drop(value);
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn fallible_vector_reservation_reports_capacity_failure() {
        let mut values = Vec::<u8>::new();
        assert_eq!(reserve_vec(&mut values, usize::MAX), Err(STATUS_ALLOCATION_FAILURE));
        assert!(values.is_empty());
    }
}
