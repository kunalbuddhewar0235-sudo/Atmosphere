//! Rust-owned coordination for Vulkan resource lifetime, memory accounting and submissions.
//!
//! This layer combines the existing generation-safe resource registry, VRAM
//! budget/LRU ledger and submission completion tracker. It owns metadata only:
//! Vulkan handles and actual destruction remain with the Android Vulkan owner.
//!
//! A resource becomes destroyable only after:
//! - destruction has been requested (new uses are then rejected),
//! - all explicit host pins have been released,
//! - every submission that used it is covered by the contiguous completion
//!   watermark, and
//! - every dependent resource has already been destroyed.
//!
//! The caller receives destroy candidates, destroys the corresponding Vk
//! object, then confirms destruction. No Rust bookkeeping operation pretends
//! that a Vulkan object has been destroyed.

use crate::memory::{MemoryStats, VramManager};
use crate::resource_registry::{
    ResourceRegistry, MAX_RESOURCES as MAX_REGISTERED_RESOURCES,
};
use crate::submission_tracker::{SubmissionTracker, SubmissionTrackerStats, STATUS_OK as SUBMISSION_OK};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

pub const STATUS_INVALID_ARGUMENT: i32 = -100;
pub const STATUS_RESOURCE_NOT_FOUND: i32 = -101;
pub const STATUS_RESOURCE_RETIRING: i32 = -102;
pub const STATUS_DUPLICATE_DEPENDENCY: i32 = -103;
pub const STATUS_DEPENDENCY_OVERFLOW: i32 = -104;
pub const STATUS_PIN_OVERFLOW: i32 = -105;
pub const STATUS_PIN_UNDERFLOW: i32 = -106;
pub const STATUS_INVALID_SUBMISSION: i32 = -107;
pub const STATUS_DESTROY_NOT_READY: i32 = -108;
pub const STATUS_ACCOUNTING_INVARIANT: i32 = -109;
pub const STATUS_HOST_ALLOCATION_FAILED: i32 = -110;
pub const STATUS_RESOURCE_CAPACITY: i32 = -111;
pub const STATUS_MEMORY_REJECTED: i32 = -112;
pub const STATUS_REGISTRY_REJECTED: i32 = -113;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GpuResourceRuntimeStats {
    pub memory: MemoryStats,
    pub submissions: SubmissionTrackerStats,
    pub active_resources: u64,
    pub pinned_resources: u64,
    pub pending_destroy_resources: u64,
    pub issued_destroy_candidates: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DestroyBatch {
    pub candidate_count: u64,
}

#[derive(Clone, Debug)]
struct ResourceMeta {
    memory_id: u64,
    bytes: u64,
    last_use_serial: u64,
    pin_count: u32,
    dependent_count: u32,
    dependencies: Vec<u64>,
    destroy_requested: bool,
    candidate_issued: bool,
}

#[derive(Default)]
struct State {
    resources: BTreeMap<u64, ResourceMeta>,
}

/// Coordinates metadata for resources owned by one Vulkan device.
///
/// This type deliberately does not own VkDevice, VkImage, VkBuffer, VkFence or
/// VkSemaphore values. The caller must serialize Vulkan destruction with
/// candidate issuance/confirmation and must only confirm after destruction.
pub struct GpuResourceRuntime {
    registry: ResourceRegistry,
    memory: VramManager,
    submissions: SubmissionTracker,
    state: Mutex<State>,
}

impl GpuResourceRuntime {
    /// Create a device-scoped coordinator with an explicit byte budget and
    /// soft-pressure watermark. The budget must be selected by the Android
    /// runtime; it is not inferred from total physical RAM.
    pub fn new(budget_bytes: u64, soft_limit_percent: u32) -> Option<Self> {
        Some(Self {
            registry: ResourceRegistry::new(),
            memory: VramManager::new(budget_bytes, soft_limit_percent)?,
            submissions: SubmissionTracker::new(),
            state: Mutex::new(State::default()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Register a resource after validating its live dependencies and
    /// admitting its backing size to the existing VRAM budget ledger.
    ///
    /// Resource IDs come from ResourceRegistry and encode a non-wrapping
    /// generation. The separate memory allocation ID never escapes this type.
    pub fn register_resource(
        &self,
        kind: u32,
        dependencies: &[u64],
        bytes: u64,
        initially_pinned: bool,
    ) -> Result<u64, i32> {
        if bytes == 0 {
            return Err(STATUS_INVALID_ARGUMENT);
        }

        let mut state = self.lock();
        if state.resources.len() >= MAX_REGISTERED_RESOURCES {
            return Err(STATUS_RESOURCE_CAPACITY);
        }

        let mut unique = BTreeSet::new();
        for dependency in dependencies {
            if !unique.insert(*dependency) {
                return Err(STATUS_DUPLICATE_DEPENDENCY);
            }
            let Some(parent) = state.resources.get(dependency) else {
                return Err(STATUS_RESOURCE_NOT_FOUND);
            };
            if parent.destroy_requested {
                return Err(STATUS_RESOURCE_RETIRING);
            }
            if parent.dependent_count == u32::MAX {
                return Err(STATUS_DEPENDENCY_OVERFLOW);
            }
        }

        let memory_id = self.memory.allocate_id();
        if memory_id == 0 {
            return Err(STATUS_RESOURCE_CAPACITY);
        }
        if self.memory.track(memory_id, bytes, 0, initially_pinned) != crate::memory::STATUS_OK {
            return Err(STATUS_MEMORY_REJECTED);
        }

        let resource_id = match self.registry.register(kind, dependencies) {
            Ok(id) => id,
            Err(_) => {
                // No Vulkan object has been published yet. This rollback only
                // removes the metadata budget reservation made above.
                if self.memory.forget(memory_id) != crate::memory::STATUS_OK {
                    return Err(STATUS_ACCOUNTING_INVARIANT);
                }
                return Err(STATUS_REGISTRY_REJECTED);
            }
        };

        for dependency in dependencies {
            let Some(parent) = state.resources.get_mut(dependency) else {
                // The outer lock makes this unreachable; retain the allocation
                // rather than guessing how to repair a corrupted dependency graph.
                return Err(STATUS_ACCOUNTING_INVARIANT);
            };
            parent.dependent_count += 1;
        }

        state.resources.insert(
            resource_id,
            ResourceMeta {
                memory_id,
                bytes,
                last_use_serial: 0,
                pin_count: u32::from(initially_pinned),
                dependent_count: 0,
                dependencies: dependencies.to_vec(),
                destroy_requested: false,
                candidate_issued: false,
            },
        );
        Ok(resource_id)
    }

    /// Prepare a serial before calling vkQueueSubmit.
    pub fn prepare_submission(&self, serial: u64) -> i32 {
        self.submissions.prepare(serial)
    }

    /// Commit a serial only after vkQueueSubmit accepts the work.
    pub fn commit_submission(&self, serial: u64) -> i32 {
        self.submissions.commit(serial)
    }

    /// Cancel a reservation when queue submission fails.
    pub fn cancel_submission(&self, serial: u64) -> Result<u64, i32> {
        self.submissions.cancel(serial)
    }

    /// Record exact fence completion. A later fence does not advance the
    /// contiguous watermark past earlier unfinished work.
    pub fn complete_submission(&self, serial: u64) -> Result<u64, i32> {
        self.submissions.complete(serial)
    }

    /// Treat vkDeviceWaitIdle as the stronger completion proof. The tracker
    /// refuses this operation while a host-side submission is still prepared.
    pub fn complete_all_after_device_idle(&self) -> Result<u64, i32> {
        self.submissions.complete_all_after_device_idle()
    }

    /// Mark a resource as referenced by an already accepted, still-outstanding
    /// submission. Prepared, unsubmitted and completed serials are rejected.
    pub fn mark_resource_used(&self, resource_id: u64, serial: u64) -> i32 {
        let mut state = self.lock();
        let Some(resource) = state.resources.get(&resource_id) else {
            return STATUS_RESOURCE_NOT_FOUND;
        };
        if resource.destroy_requested {
            return STATUS_RESOURCE_RETIRING;
        }

        let submission_stats = self.submissions.stats();
        if serial == 0
            || serial > submission_stats.last_submitted_serial
            || serial <= submission_stats.completed_serial
        {
            return STATUS_INVALID_SUBMISSION;
        }
        if self.submissions.mark_used(serial) != SUBMISSION_OK {
            return STATUS_INVALID_SUBMISSION;
        }

        let memory_id = resource.memory_id;
        if self.memory.touch(memory_id, serial) != crate::memory::STATUS_OK {
            return STATUS_ACCOUNTING_INVARIANT;
        }
        let Some(resource) = state.resources.get_mut(&resource_id) else {
            return STATUS_ACCOUNTING_INVARIANT;
        };
        resource.last_use_serial = resource.last_use_serial.max(serial);
        STATUS_OK
    }

    /// Retain a host-side lease. A pinned resource cannot be returned as a
    /// destroy candidate even after all GPU submissions have completed.
    pub fn pin_resource(&self, resource_id: u64) -> i32 {
        let mut state = self.lock();
        let Some(resource) = state.resources.get_mut(&resource_id) else {
            return STATUS_RESOURCE_NOT_FOUND;
        };
        if resource.destroy_requested {
            return STATUS_RESOURCE_RETIRING;
        }
        let Some(next_count) = resource.pin_count.checked_add(1) else {
            return STATUS_PIN_OVERFLOW;
        };
        if self.memory.set_pinned(resource.memory_id, true) != crate::memory::STATUS_OK {
            return STATUS_ACCOUNTING_INVARIANT;
        }
        resource.pin_count = next_count;
        STATUS_OK
    }

    /// Release one host-side lease. Memory becomes evictable only when the
    /// final pin is gone and the GPU completion watermark also permits it.
    pub fn unpin_resource(&self, resource_id: u64) -> i32 {
        let mut state = self.lock();
        let Some(resource) = state.resources.get_mut(&resource_id) else {
            return STATUS_RESOURCE_NOT_FOUND;
        };
        if resource.pin_count == 0 {
            return STATUS_PIN_UNDERFLOW;
        }
        let next_count = resource.pin_count - 1;
        if self.memory.set_pinned(resource.memory_id, next_count != 0)
            != crate::memory::STATUS_OK
        {
            return STATUS_ACCOUNTING_INVARIANT;
        }
        resource.pin_count = next_count;
        STATUS_OK
    }

    /// Prevent new uses and request destruction. Actual destruction is deferred
    /// until pins, submissions and dependent resources have all drained.
    pub fn request_destroy(&self, resource_id: u64) -> i32 {
        let mut state = self.lock();
        let Some(resource) = state.resources.get_mut(&resource_id) else {
            return STATUS_RESOURCE_NOT_FOUND;
        };
        resource.destroy_requested = true;
        STATUS_OK
    }

    /// Return each currently destroyable resource at most once. The caller
    /// must destroy the actual Vulkan object, then call confirm_destroyed.
    /// A failed Vulkan destruction must be followed by cancel_destroy_candidate.
    pub fn drain_destroy_candidates(&self) -> Result<Vec<u64>, i32> {
        let mut state = self.lock();
        let completed_serial = self.submissions.stats().completed_serial;
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(state.resources.len())
            .map_err(|_| STATUS_HOST_ALLOCATION_FAILED)?;

        for (&resource_id, resource) in state.resources.iter_mut() {
            if resource.destroy_requested
                && !resource.candidate_issued
                && resource.pin_count == 0
                && resource.dependent_count == 0
                && resource.last_use_serial <= completed_serial
            {
                resource.candidate_issued = true;
                candidates.push(resource_id);
            }
        }
        Ok(candidates)
    }

    /// Return a candidate to the queue when the Vulkan owner could not destroy
    /// its object. Its budget and registry records remain live.
    pub fn cancel_destroy_candidate(&self, resource_id: u64) -> i32 {
        let mut state = self.lock();
        let Some(resource) = state.resources.get_mut(&resource_id) else {
            return STATUS_RESOURCE_NOT_FOUND;
        };
        if !resource.destroy_requested || !resource.candidate_issued {
            return STATUS_DESTROY_NOT_READY;
        }
        resource.candidate_issued = false;
        STATUS_OK
    }

    /// Confirm that the Vulkan owner has already destroyed the object. This
    /// releases registry dependencies and memory accounting only afterwards.
    pub fn confirm_destroyed(&self, resource_id: u64) -> i32 {
        let mut state = self.lock();
        let Some(resource) = state.resources.get(&resource_id) else {
            return STATUS_RESOURCE_NOT_FOUND;
        };
        let completed_serial = self.submissions.stats().completed_serial;
        if !resource.destroy_requested
            || !resource.candidate_issued
            || resource.pin_count != 0
            || resource.dependent_count != 0
            || resource.last_use_serial > completed_serial
        {
            return STATUS_DESTROY_NOT_READY;
        }

        let memory_id = resource.memory_id;
        let dependencies = resource.dependencies.clone();
        if self.registry.release(resource_id) != crate::resource_registry::STATUS_OK {
            return STATUS_ACCOUNTING_INVARIANT;
        }
        if self.memory.forget(memory_id) != crate::memory::STATUS_OK {
            return STATUS_ACCOUNTING_INVARIANT;
        }

        state.resources.remove(&resource_id);
        for dependency in dependencies {
            let Some(parent) = state.resources.get_mut(&dependency) else {
                return STATUS_ACCOUNTING_INVARIANT;
            };
            if parent.dependent_count == 0 {
                return STATUS_ACCOUNTING_INVARIANT;
            }
            parent.dependent_count -= 1;
        }
        STATUS_OK
    }

    pub fn stats(&self) -> GpuResourceRuntimeStats {
        let state = self.lock();
        let memory = self.memory.stats();
        let submissions = self.submissions.stats();
        GpuResourceRuntimeStats {
            memory,
            submissions,
            active_resources: state.resources.len() as u64,
            pinned_resources: state.resources.values().filter(|r| r.pin_count != 0).count() as u64,
            pending_destroy_resources: state
                .resources
                .values()
                .filter(|r| r.destroy_requested)
                .count() as u64,
            issued_destroy_candidates: state
                .resources
                .values()
                .filter(|r| r.candidate_issued)
                .count() as u64,
        }
    }

    /// Small self-check included in the Android core ABI gate.
    pub fn abi_self_check() -> bool {
        let Some(runtime) = Self::new(4096, 80) else {
            return false;
        };
        let root = match runtime.register_resource(1, &[], 512, false) {
            Ok(id) => id,
            Err(_) => return false,
        };
        let view = match runtime.register_resource(2, &[root], 256, false) {
            Ok(id) => id,
            Err(_) => return false,
        };
        if runtime.prepare_submission(1) != SUBMISSION_OK
            || runtime.commit_submission(1) != SUBMISSION_OK
            || runtime.mark_resource_used(view, 1) != STATUS_OK
            || runtime.request_destroy(root) != STATUS_OK
            || runtime.request_destroy(view) != STATUS_OK
            || !runtime.drain_destroy_candidates().unwrap_or_default().is_empty()
            || runtime.complete_submission(1).is_err()
        {
            return false;
        }
        let ready = runtime.drain_destroy_candidates().unwrap_or_default();
        if ready.as_slice() != [view] || runtime.confirm_destroyed(view) != STATUS_OK {
            return false;
        }
        let ready = runtime.drain_destroy_candidates().unwrap_or_default();
        ready.as_slice() == [root]
            && runtime.confirm_destroyed(root) == STATUS_OK
            && runtime.stats().active_resources == 0
            && runtime.stats().memory.used_bytes == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime(budget: u64) -> GpuResourceRuntime {
        GpuResourceRuntime::new(budget, 80).unwrap()
    }

    fn submit(runtime: &GpuResourceRuntime, serial: u64) {
        assert_eq!(runtime.prepare_submission(serial), SUBMISSION_OK);
        assert_eq!(runtime.commit_submission(serial), SUBMISSION_OK);
    }

    #[test]
    fn allocation_uses_existing_hard_budget_and_rolls_back_bad_registry_nodes() {
        let runtime = runtime(1024);
        let first = runtime.register_resource(1, &[], 768, false).unwrap();
        assert_eq!(
            runtime.register_resource(1, &[], 257, false),
            Err(STATUS_MEMORY_REJECTED)
        );
        assert_eq!(
            runtime.register_resource(99, &[], 64, false),
            Err(STATUS_REGISTRY_REJECTED)
        );
        let stats = runtime.stats();
        assert_eq!(stats.memory.used_bytes, 768);
        assert_eq!(stats.active_resources, 1);
        assert_eq!(runtime.request_destroy(first), STATUS_OK);
        let candidates = runtime.drain_destroy_candidates().unwrap();
        assert_eq!(candidates, [first]);
        assert_eq!(runtime.confirm_destroyed(first), STATUS_OK);
        assert_eq!(runtime.stats().memory.used_bytes, 0);
    }

    #[test]
    fn submitted_work_delays_destruction_until_its_exact_completion() {
        let runtime = runtime(4096);
        let buffer = runtime.register_resource(1, &[], 128, false).unwrap();
        submit(&runtime, 1);
        assert_eq!(runtime.mark_resource_used(buffer, 1), STATUS_OK);
        assert_eq!(runtime.request_destroy(buffer), STATUS_OK);
        assert!(runtime.drain_destroy_candidates().unwrap().is_empty());
        assert_eq!(runtime.complete_submission(1), Ok(1));
        assert_eq!(runtime.drain_destroy_candidates().unwrap(), [buffer]);
        assert_eq!(runtime.confirm_destroyed(buffer), STATUS_OK);
    }

    #[test]
    fn later_fence_does_not_release_resources_before_contiguous_watermark() {
        let runtime = runtime(4096);
        let texture = runtime.register_resource(2, &[], 128, false).unwrap();
        submit(&runtime, 1);
        submit(&runtime, 2);
        assert_eq!(runtime.mark_resource_used(texture, 2), STATUS_OK);
        assert_eq!(runtime.request_destroy(texture), STATUS_OK);
        assert_eq!(runtime.complete_submission(2), Ok(0));
        assert!(runtime.drain_destroy_candidates().unwrap().is_empty());
        assert_eq!(runtime.complete_submission(1), Ok(2));
        assert_eq!(runtime.drain_destroy_candidates().unwrap(), [texture]);
    }

    #[test]
    fn host_pins_and_dependent_resources_both_block_destruction() {
        let runtime = runtime(4096);
        let image = runtime.register_resource(2, &[], 256, true).unwrap();
        let view = runtime.register_resource(3, &[image], 128, false).unwrap();
        assert_eq!(runtime.request_destroy(image), STATUS_OK);
        assert!(runtime.drain_destroy_candidates().unwrap().is_empty());
        assert_eq!(runtime.unpin_resource(image), STATUS_OK);
        assert_eq!(runtime.request_destroy(view), STATUS_OK);
        assert_eq!(runtime.drain_destroy_candidates().unwrap(), [view]);
        assert_eq!(runtime.confirm_destroyed(view), STATUS_OK);
        assert_eq!(runtime.drain_destroy_candidates().unwrap(), [image]);
        assert_eq!(runtime.confirm_destroyed(image), STATUS_OK);
        assert_eq!(runtime.stats().memory.used_bytes, 0);
    }

    #[test]
    fn retiring_resources_reject_new_dependencies_and_new_gpu_uses() {
        let runtime = runtime(4096);
        let buffer = runtime.register_resource(1, &[], 128, false).unwrap();
        assert_eq!(runtime.request_destroy(buffer), STATUS_OK);
        assert_eq!(
            runtime.register_resource(2, &[buffer], 64, false),
            Err(STATUS_RESOURCE_RETIRING)
        );
        submit(&runtime, 1);
        assert_eq!(runtime.mark_resource_used(buffer, 1), STATUS_RESOURCE_RETIRING);
    }

    #[test]
    fn unsubmitted_and_completed_serials_cannot_be_attached_to_resources() {
        let runtime = runtime(4096);
        let buffer = runtime.register_resource(1, &[], 128, false).unwrap();
        assert_eq!(runtime.mark_resource_used(buffer, 1), STATUS_INVALID_SUBMISSION);
        submit(&runtime, 1);
        assert_eq!(runtime.mark_resource_used(buffer, 1), STATUS_OK);
        assert_eq!(runtime.complete_submission(1), Ok(1));
        assert_eq!(runtime.mark_resource_used(buffer, 1), STATUS_INVALID_SUBMISSION);
    }

    #[test]
    fn failed_destroy_can_be_requeued_without_losing_memory_accounting() {
        let runtime = runtime(4096);
        let buffer = runtime.register_resource(1, &[], 128, false).unwrap();
        assert_eq!(runtime.request_destroy(buffer), STATUS_OK);
        assert_eq!(runtime.drain_destroy_candidates().unwrap(), [buffer]);
        assert_eq!(runtime.cancel_destroy_candidate(buffer), STATUS_OK);
        assert_eq!(runtime.stats().memory.used_bytes, 128);
        assert_eq!(runtime.drain_destroy_candidates().unwrap(), [buffer]);
        assert_eq!(runtime.confirm_destroyed(buffer), STATUS_OK);
    }

    #[test]
    fn missing_duplicate_and_cyclic_dependencies_are_rejected() {
        let runtime = runtime(4096);
        let root = runtime.register_resource(1, &[], 128, false).unwrap();
        assert_eq!(
            runtime.register_resource(2, &[root, root], 64, false),
            Err(STATUS_DUPLICATE_DEPENDENCY)
        );
        assert_eq!(
            runtime.register_resource(2, &[root ^ (1u64 << 32)], 64, false),
            Err(STATUS_RESOURCE_NOT_FOUND)
        );
        let child = runtime.register_resource(2, &[root], 64, false).unwrap();
        assert_eq!(
            runtime.register_resource(3, &[child, root], 64, false),
            Ok(runtime.register_resource(3, &[], 64, false).unwrap())
        );
        let stats = runtime.stats();
        assert_eq!(stats.active_resources, 4);
    }

    #[test]
    fn explicit_device_idle_completes_all_accepted_work_but_not_prepared_work() {
        let runtime = runtime(4096);
        let buffer = runtime.register_resource(1, &[], 128, false).unwrap();
        assert_eq!(runtime.prepare_submission(1), SUBMISSION_OK);
        assert!(runtime.complete_all_after_device_idle().is_err());
        assert_eq!(runtime.cancel_submission(1), Ok(0));
        submit(&runtime, 1);
        assert_eq!(runtime.mark_resource_used(buffer, 1), STATUS_OK);
        assert_eq!(runtime.request_destroy(buffer), STATUS_OK);
        assert_eq!(runtime.complete_all_after_device_idle(), Ok(1));
        assert_eq!(runtime.drain_destroy_candidates().unwrap(), [buffer]);
    }

    #[test]
    fn reports_consistent_memory_resource_and_submission_ledgers() {
        let runtime = runtime(2048);
        let texture = runtime.register_resource(2, &[], 512, true).unwrap();
        submit(&runtime, 4);
        assert_eq!(runtime.mark_resource_used(texture, 4), STATUS_OK);
        let stats = runtime.stats();
        assert_eq!(stats.memory.budget_bytes, 2048);
        assert_eq!(stats.memory.used_bytes, 512);
        assert_eq!(stats.active_resources, 1);
        assert_eq!(stats.pinned_resources, 1);
        assert_eq!(stats.submissions.last_submitted_serial, 4);
        assert_eq!(stats.submissions.outstanding_count, 1);
    }

    #[test]
    fn resource_budget_rejects_zero_and_never_exceeds_hard_cap() {
        assert!(GpuResourceRuntime::new(0, 80).is_none());
        assert!(GpuResourceRuntime::new(1024, 0).is_none());
        assert!(GpuResourceRuntime::new(1024, 101).is_none());
        let runtime = runtime(1000);
        assert_eq!(
            runtime.register_resource(1, &[], 1001, false),
            Err(STATUS_MEMORY_REJECTED)
        );
        assert_eq!(runtime.stats().memory.used_bytes, 0);
    }

    #[test]
    fn abi_check_covers_the_full_retirement_sequence() {
        assert!(GpuResourceRuntime::abi_self_check());
    }
}
