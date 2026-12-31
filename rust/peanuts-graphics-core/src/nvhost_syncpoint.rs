//! Bounded Rust implementation of Switch nvhost syncpoints and fence tracking.
//!
//! Switch (Tegra X1 / GM20B) exposes 192 hardware syncpoints. This module
//! enforces strict separation between submitted work (`max_value`) and
//! GPU-completed work (`min_value`):
//! - Submitting a GPFIFO2 batch with `FENCE_GET` increments `max_value` and
//!   records a pending fence bound to a monotonic `submission_id`.
//! - `min_value` advances ONLY when the real Vulkan executor confirms that
//!   `submission_id`'s fence has signaled (or an explicit CPU `SYNCPT_INCR`
//!   occurs with no pending GPU work ahead of it).
//! - Un-executed CPU-decoded submissions never fabricate completed fences.

pub const MAX_NVHOST_SYNCPOINTS: usize = 192;
pub const MAX_PENDING_SYNCPOINT_FENCES: usize = 4_096;
pub const DEFAULT_GRAPHICS_CHANNEL_SYNCPOINT_ID: u32 = 0;

/// Verified Switchbrew `/dev/nvhost-ctrl` ioctl numbers.
pub const NVHOST_IOCTL_CTRL_SYNCPT_READ: u32 = 0xC008_0014;
pub const NVHOST_IOCTL_CTRL_SYNCPT_INCR: u32 = 0x4004_0015;
pub const NVHOST_IOCTL_CTRL_SYNCPT_WAIT: u32 = 0xC00C_0016;
pub const NVHOST_IOCTL_CTRL_SYNCPT_WAITEX: u32 = 0xC010_0019;
pub const NVHOST_IOCTL_CTRL_SYNCPT_READ_MAX: u32 = 0xC008_001A;

/// Verified NVIDIA `nvgpu.h` `SUBMIT_GPFIFO2` flags.
pub const NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_WAIT: u32 = 1 << 0;
pub const NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET: u32 = 1 << 1;
pub const NVGPU_SUBMIT_GPFIFO_FLAGS_HW_FORMAT: u32 = 1 << 2;
pub const NVGPU_SUBMIT_GPFIFO_FLAGS_SYNC_FENCE: u32 = 1 << 3;
pub const NVGPU_SUBMIT_GPFIFO_FLAGS_SUPPRESS_WFI: u32 = 1 << 4;
pub const NVGPU_SUBMIT_GPFIFO_SUPPORTED_FLAGS: u32 = NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_WAIT
    | NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET
    | NVGPU_SUBMIT_GPFIFO_FLAGS_SUPPRESS_WFI;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NvHostFence {
    pub id: u32,
    pub value: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NvHostSyncpointError {
    InvalidSyncpointId,
    LimitExceeded,
    Busy,
    Timeout,
    SubmissionNotFound,
}

#[derive(Clone, Copy, Debug, Default)]
struct SyncpointSlot {
    min_value: u32,
    max_value: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingSyncpointFence {
    pub submission_id: u64,
    pub fence: NvHostFence,
}

/// Tegra wraparound-safe threshold check: returns true iff `current` has
/// reached or passed `threshold` in modular 32-bit arithmetic.
pub const fn syncpoint_value_reached(current: u32, threshold: u32) -> bool {
    (current.wrapping_sub(threshold) as i32) >= 0
}

#[derive(Clone, Debug)]
pub struct NvHostSyncpointTable {
    slots: [SyncpointSlot; MAX_NVHOST_SYNCPOINTS],
    pending: Vec<PendingSyncpointFence>,
    next_submission_id: u64,
}

impl Default for NvHostSyncpointTable {
    fn default() -> Self {
        Self::new()
    }
}

impl NvHostSyncpointTable {
    pub fn new() -> Self {
        Self {
            slots: [SyncpointSlot::default(); MAX_NVHOST_SYNCPOINTS],
            pending: Vec::new(),
            next_submission_id: 1,
        }
    }

    pub fn validate_id(id: u32) -> Result<usize, NvHostSyncpointError> {
        let index = id as usize;
        if index >= MAX_NVHOST_SYNCPOINTS {
            return Err(NvHostSyncpointError::InvalidSyncpointId);
        }
        Ok(index)
    }

    pub fn read_min(&self, id: u32) -> Result<u32, NvHostSyncpointError> {
        Ok(self.slots[Self::validate_id(id)?].min_value)
    }

    pub fn read_max(&self, id: u32) -> Result<u32, NvHostSyncpointError> {
        Ok(self.slots[Self::validate_id(id)?].max_value)
    }

    pub fn is_reached(&self, fence: NvHostFence) -> Result<bool, NvHostSyncpointError> {
        let current = self.read_min(fence.id)?;
        Ok(syncpoint_value_reached(current, fence.value))
    }

    /// Non-blocking syncpoint check for `/dev/nvhost-ctrl` WAIT / WAITEX.
    /// Returns the observed `min_value` when reached, or `Timeout` when the
    /// GPU has not yet completed that threshold.
    pub fn poll_wait(&self, id: u32, threshold: u32) -> Result<u32, NvHostSyncpointError> {
        let current = self.read_min(id)?;
        if syncpoint_value_reached(current, threshold) {
            Ok(current)
        } else {
            Err(NvHostSyncpointError::Timeout)
        }
    }

    pub fn can_allocate_submission_id(&self) -> bool {
        self.next_submission_id.checked_add(1).is_some()
    }

    /// Allocate a monotonic submission id without touching any syncpoint value.
    pub fn allocate_submission_id(&mut self) -> Result<u64, NvHostSyncpointError> {
        let id = self.next_submission_id;
        let next = id.checked_add(1).ok_or(NvHostSyncpointError::LimitExceeded)?;
        self.next_submission_id = next;
        Ok(id)
    }

    pub fn can_reserve_increment(&self) -> bool {
        self.can_reserve_increments(1)
    }

    pub fn can_reserve_increments(&self, count: u32) -> bool {
        let count = count as usize;
        count <= MAX_PENDING_SYNCPOINT_FENCES.saturating_sub(self.pending.len())
    }

    /// Ensure the pending vector can hold this reservation before a caller
    /// executes or publishes command work. The later reserve call will then
    /// be allocation-free absent concurrent mutation.
    pub fn prepare_increments(
        &mut self,
        id: u32,
        count: u32,
    ) -> Result<(), NvHostSyncpointError> {
        Self::validate_id(id)?;
        let count = usize::try_from(count).map_err(|_| NvHostSyncpointError::LimitExceeded)?;
        if count == 0
            || count > MAX_PENDING_SYNCPOINT_FENCES.saturating_sub(self.pending.len())
            || self.pending.try_reserve_exact(count).is_err()
        {
            return Err(NvHostSyncpointError::LimitExceeded);
        }
        Ok(())
    }

    /// Reserve one or more future increments for a single queued GPU submission.
    /// Allocation is reserved before the syncpoint maximum is changed, so failure
    /// leaves both the pending queue and max_value unchanged.
    pub fn reserve_increments(
        &mut self,
        id: u32,
        submission_id: u64,
        count: u32,
    ) -> Result<NvHostFence, NvHostSyncpointError> {
        let index = Self::validate_id(id)?;
        let count = usize::try_from(count).map_err(|_| NvHostSyncpointError::LimitExceeded)?;
        if count == 0
            || count > MAX_PENDING_SYNCPOINT_FENCES.saturating_sub(self.pending.len())
            || self.pending.try_reserve_exact(count).is_err()
        {
            return Err(NvHostSyncpointError::LimitExceeded);
        }

        let initial_max = self.slots[index].max_value;
        let final_value = initial_max.wrapping_add(count as u32);
        for increment in 1..=count {
            self.pending.push(PendingSyncpointFence {
                submission_id,
                fence: NvHostFence {
                    id,
                    value: initial_max.wrapping_add(increment as u32),
                },
            });
        }
        self.slots[index].max_value = final_value;
        Ok(NvHostFence { id, value: final_value })
    }

    /// Compatibility helper for callers that reserve exactly one increment.
    pub fn reserve_increment(
        &mut self,
        id: u32,
        submission_id: u64,
    ) -> Result<NvHostFence, NvHostSyncpointError> {
        self.reserve_increments(id, submission_id, 1)
    }

    /// Explicit CPU-side syncpoint increment (`/dev/nvhost-ctrl` `SYNCPT_INCR`).
    /// Refused with `Busy` if queued GPU work still holds pending increments on
    /// this syncpoint so CPU increments cannot falsely retire in-flight GPU work.
    pub fn increment_cpu(&mut self, id: u32) -> Result<u32, NvHostSyncpointError> {
        let index = Self::validate_id(id)?;
        if self.pending.iter().any(|entry| entry.fence.id == id) {
            return Err(NvHostSyncpointError::Busy);
        }
        let next = self.slots[index].max_value.wrapping_add(1);
        self.slots[index].max_value = next;
        self.slots[index].min_value = next;
        Ok(next)
    }

    /// Record real GPU completion for `submission_id`. Advances `min_value`
    /// only across the contiguous completed prefix of each affected syncpoint.
    pub fn complete_submission(
        &mut self,
        submission_id: u64,
    ) -> Result<Vec<NvHostFence>, NvHostSyncpointError> {
        let mut completed = Vec::new();
        let mut remaining = Vec::with_capacity(self.pending.len());
        let mut affected_ids = [false; MAX_NVHOST_SYNCPOINTS];
        let mut matched = false;

        for entry in self.pending.drain(..) {
            if entry.submission_id == submission_id {
                matched = true;
                affected_ids[entry.fence.id as usize] = true;
                completed.push(entry.fence);
            } else {
                remaining.push(entry);
            }
        }
        self.pending = remaining;
        if !matched {
            return Err(NvHostSyncpointError::SubmissionNotFound);
        }

        // Advance each affected syncpoint up to the value just before its
        // oldest still-pending increment, or to max_value if none remain.
        for (index, &affected) in affected_ids.iter().enumerate() {
            if !affected {
                continue;
            }
            let syncpt_id = index as u32;
            let oldest_pending = self
                .pending
                .iter()
                .find(|entry| entry.fence.id == syncpt_id)
                .map(|entry| entry.fence.value.wrapping_sub(1));
            self.slots[index].min_value = oldest_pending.unwrap_or(self.slots[index].max_value);
        }
        Ok(completed)
    }

    /// Drop pending fences for a failed/cancelled submission without advancing
    /// `min_value`. Rewinds `max_value` only when removing the tail entry.
    pub fn cancel_submission(&mut self, submission_id: u64) -> usize {
        let before = self.pending.len();
        let mut affected_ids = [false; MAX_NVHOST_SYNCPOINTS];
        self.pending.retain(|entry| {
            if entry.submission_id == submission_id {
                affected_ids[entry.fence.id as usize] = true;
                false
            } else {
                true
            }
        });
        for (index, &affected) in affected_ids.iter().enumerate() {
            if !affected {
                continue;
            }
            let syncpt_id = index as u32;
            let has_pending = self.pending.iter().any(|entry| entry.fence.id == syncpt_id);
            if !has_pending {
                self.slots[index].max_value = self.slots[index].min_value;
            }
        }
        before - self.pending.len()
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub fn pending_submission_ids(&self) -> Vec<u64> {
        let mut ids = Vec::with_capacity(self.pending.len());
        for entry in &self.pending {
            if !ids.contains(&entry.submission_id) {
                ids.push(entry.submission_id);
            }
        }
        ids
    }

    pub fn clear(&mut self) {
        self.slots = [SyncpointSlot::default(); MAX_NVHOST_SYNCPOINTS];
        self.pending.clear();
        self.next_submission_id = 1;
    }
}

pub const fn abi_self_check() -> bool {
    MAX_NVHOST_SYNCPOINTS == 192
        && NVHOST_IOCTL_CTRL_SYNCPT_READ == 0xC008_0014
        && NVHOST_IOCTL_CTRL_SYNCPT_INCR == 0x4004_0015
        && NVHOST_IOCTL_CTRL_SYNCPT_WAIT == 0xC00C_0016
        && NVHOST_IOCTL_CTRL_SYNCPT_WAITEX == 0xC010_0019
        && NVHOST_IOCTL_CTRL_SYNCPT_READ_MAX == 0xC008_001A
        && NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_WAIT == 1
        && NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET == 2
        && syncpoint_value_reached(5, 5)
        && syncpoint_value_reached(0, u32::MAX)
        && !syncpoint_value_reached(u32::MAX, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserving_increment_does_not_fabricate_completion() {
        let mut table = NvHostSyncpointTable::new();
        let sub = table.allocate_submission_id().unwrap();
        let fence = table.reserve_increment(0, sub).unwrap();
        assert_eq!(fence, NvHostFence { id: 0, value: 1 });
        assert_eq!(table.read_max(0), Ok(1));
        assert_eq!(table.read_min(0), Ok(0));
        assert_eq!(table.is_reached(fence), Ok(false));
        assert_eq!(table.poll_wait(0, 1), Err(NvHostSyncpointError::Timeout));
        assert_eq!(table.increment_cpu(0), Err(NvHostSyncpointError::Busy));

        let done = table.complete_submission(sub).unwrap();
        assert_eq!(done, vec![fence]);
        assert_eq!(table.read_min(0), Ok(1));
        assert_eq!(table.is_reached(fence), Ok(true));
        assert_eq!(table.poll_wait(0, 1), Ok(1));
    }

    #[test]
    fn reserve_multiple_increments_binds_every_threshold_to_one_submission() {
        let mut table = NvHostSyncpointTable::new();
        let submission = table.allocate_submission_id().unwrap();
        let final_fence = table.reserve_increments(0, submission, 3).unwrap();
        assert_eq!(final_fence, NvHostFence { id: 0, value: 3 });
        assert_eq!(table.read_max(0), Ok(3));
        assert_eq!(table.read_min(0), Ok(0));
        assert_eq!(table.pending_count(), 3);
        let completed = table.complete_submission(submission).unwrap();
        assert_eq!(completed.len(), 3);
        assert_eq!(completed[0].value, 1);
        assert_eq!(completed[1].value, 2);
        assert_eq!(completed[2].value, 3);
        assert_eq!(table.read_min(0), Ok(3));
    }

    #[test]
    fn multiple_increment_reservation_rejects_capacity_without_mutation() {
        let mut table = NvHostSyncpointTable::new();
        let submission = table.allocate_submission_id().unwrap();
        assert_eq!(
            table.reserve_increments(0, submission, (MAX_PENDING_SYNCPOINT_FENCES + 1) as u32),
            Err(NvHostSyncpointError::LimitExceeded)
        );
        assert_eq!(table.pending_count(), 0);
        assert_eq!(table.read_max(0), Ok(0));
    }

    #[test]
    fn out_of_order_completion_advances_contiguous_prefix_only() {
        let mut table = NvHostSyncpointTable::new();
        let s1 = table.allocate_submission_id().unwrap();
        let s2 = table.allocate_submission_id().unwrap();
        let f1 = table.reserve_increment(3, s1).unwrap();
        let f2 = table.reserve_increment(3, s2).unwrap();
        assert_eq!((f1.value, f2.value), (1, 2));

        // Completing s2 first leaves min_value at 0 because s1 is still in flight.
        table.complete_submission(s2).unwrap();
        assert_eq!(table.read_min(3), Ok(0));
        assert_eq!(table.read_max(3), Ok(2));

        // Completing s1 retires the entire contiguous range up to max_value (2).
        table.complete_submission(s1).unwrap();
        assert_eq!(table.read_min(3), Ok(2));
        assert_eq!(table.pending_count(), 0);
    }

    #[test]
    fn cancel_rewinds_idle_tail_without_advancing_min() {
        let mut table = NvHostSyncpointTable::new();
        let s1 = table.allocate_submission_id().unwrap();
        table.reserve_increment(7, s1).unwrap();
        assert_eq!(table.cancel_submission(s1), 1);
        assert_eq!(table.read_min(7), Ok(0));
        assert_eq!(table.read_max(7), Ok(0));
    }

    #[test]
    fn rejects_out_of_range_syncpoint_ids_and_handles_wraparound() {
        let table = NvHostSyncpointTable::new();
        assert_eq!(
            table.read_min(MAX_NVHOST_SYNCPOINTS as u32),
            Err(NvHostSyncpointError::InvalidSyncpointId)
        );
        assert!(syncpoint_value_reached(0, u32::MAX));
        assert!(!syncpoint_value_reached(u32::MAX, 0));
        assert!(abi_self_check());
    }

    #[test]
    fn enforces_pending_fence_capacity_bound() {
        let mut table = NvHostSyncpointTable::new();
        for _ in 0..MAX_PENDING_SYNCPOINT_FENCES {
            assert!(table.can_reserve_increment());
            assert!(table.can_allocate_submission_id());
            let sub = table.allocate_submission_id().unwrap();
            table.reserve_increment(DEFAULT_GRAPHICS_CHANNEL_SYNCPOINT_ID, sub).unwrap();
        }
        assert!(!table.can_reserve_increment());
        let extra = table.allocate_submission_id().unwrap();
        assert_eq!(
            table.reserve_increment(DEFAULT_GRAPHICS_CHANNEL_SYNCPOINT_ID, extra),
            Err(NvHostSyncpointError::LimitExceeded)
        );
    }
}
