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
pub const NVHOST_IOCTL_CTRL_EVENT_SIGNAL: u32 = 0xC004_001C;
pub const NVHOST_IOCTL_CTRL_EVENT_WAIT: u32 = 0xC010_001D;
pub const NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC: u32 = 0xC010_001E;
pub const NVHOST_IOCTL_CTRL_EVENT_REGISTER: u32 = 0xC004_001F;
pub const NVHOST_IOCTL_CTRL_EVENT_UNREGISTER: u32 = 0xC004_0020;
pub const NVHOST_IOCTL_CTRL_EVENT_KILL: u32 = 0x4008_0021;
pub const NVHOST_IOCTL_CTRL_GET_MAX_EVENT_FIFO_CHANNEL: u32 = 0xC004_0022;
pub const MAX_NVHOST_USER_EVENTS: usize = 64;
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
    AllocationFailure,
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
    completed_out_of_order: Vec<NvHostFence>,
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
            completed_out_of_order: Vec::new(),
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

    /// Non-blocking zero-timeout wait. Distinguish a threshold that is
    /// currently owned by an in-flight GPU fence (Busy) from a threshold
    /// for which this runtime has no pending producer (Timeout).
    pub fn poll_wait_zero_timeout(
        &self,
        id: u32,
        threshold: u32,
    ) -> Result<u32, NvHostSyncpointError> {
        let current = self.read_min(id)?;
        if syncpoint_value_reached(current, threshold) {
            return Ok(current);
        }
        let has_pending_producer = self.pending.iter().any(|entry| {
            entry.fence.id == id && syncpoint_value_reached(entry.fence.value, threshold)
        }) || self.completed_out_of_order.iter().any(|fence| {
            fence.id == id && syncpoint_value_reached(fence.value, threshold)
        });
        if has_pending_producer {
            Err(NvHostSyncpointError::Busy)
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
        self.pending.len().saturating_add(self.completed_out_of_order.len())
            < MAX_PENDING_SYNCPOINT_FENCES
    }

    /// Reserve one future syncpoint increment for a queued GPU submission.
    /// Only `max_value` advances here; `min_value` remains untouched until
    /// `complete_submission` runs after the real GPU fence signals.
    pub fn reserve_increment(
        &mut self,
        id: u32,
        submission_id: u64,
    ) -> Result<NvHostFence, NvHostSyncpointError> {
        let index = Self::validate_id(id)?;
        if self.pending.len().saturating_add(self.completed_out_of_order.len())
            >= MAX_PENDING_SYNCPOINT_FENCES
        {
            return Err(NvHostSyncpointError::LimitExceeded);
        }
        self.pending.try_reserve(1)
            .map_err(|_| NvHostSyncpointError::AllocationFailure)?;
        let next_max = self.slots[index].max_value.wrapping_add(1);
        self.slots[index].max_value = next_max;
        let fence = NvHostFence {
            id,
            value: next_max,
        };
        self.pending.push(PendingSyncpointFence {
            submission_id,
            fence,
        });
        Ok(fence)
    }

    /// Explicit CPU-side syncpoint increment (`/dev/nvhost-ctrl` `SYNCPT_INCR`).
    /// Refused with `Busy` if queued GPU work still holds pending increments on
    /// this syncpoint so CPU increments cannot falsely retire in-flight GPU work.
    pub fn increment_cpu(&mut self, id: u32) -> Result<u32, NvHostSyncpointError> {
        let index = Self::validate_id(id)?;
        if self.pending.iter().any(|entry| entry.fence.id == id)
            || self.completed_out_of_order.iter().any(|fence| fence.id == id)
        {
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
        // Reserve every output/ledger slot before draining. An allocation
        // failure must leave the exact pending state intact so completion retries.
        let mut completed = Vec::new();
        completed.try_reserve_exact(self.pending.len())
            .map_err(|_| NvHostSyncpointError::AllocationFailure)?;
        let mut remaining = Vec::new();
        remaining.try_reserve_exact(self.pending.len())
            .map_err(|_| NvHostSyncpointError::AllocationFailure)?;
        self.completed_out_of_order.try_reserve(self.pending.len())
            .map_err(|_| NvHostSyncpointError::AllocationFailure)?;
        let mut affected_ids = [false; MAX_NVHOST_SYNCPOINTS];
        let mut matched = false;

        for entry in self.pending.drain(..) {
            if entry.submission_id == submission_id {
                matched = true;
                affected_ids[entry.fence.id as usize] = true;
                completed.push(entry.fence);
                self.completed_out_of_order.push(entry.fence);
            } else {
                remaining.push(entry);
            }
        }
        self.pending = remaining;
        if !matched {
            return Err(NvHostSyncpointError::SubmissionNotFound);
        }

        for (index, &affected) in affected_ids.iter().enumerate() {
            if affected {
                self.advance_contiguous(index);
                self.recompute_max(index);
            }
        }
        Ok(completed)
    }

    /// Cancel one submission. A cancelled middle increment is retained as a
    /// completed gap so the contiguous watermark can pass it after earlier
    /// work completes. A cancelled tail is removed and rewinds max_value.
    pub fn cancel_submission(
        &mut self,
        submission_id: u64,
    ) -> Result<usize, NvHostSyncpointError> {
        let cancelled_count = self.pending.iter()
            .filter(|entry| entry.submission_id == submission_id)
            .count();
        if cancelled_count == 0 {
            return Ok(0);
        }

        // Reserve both the local cancellation list and every possible gap
        // marker before mutating the pending ledger.
        let mut cancelled = Vec::new();
        cancelled.try_reserve_exact(cancelled_count)
            .map_err(|_| NvHostSyncpointError::AllocationFailure)?;
        self.completed_out_of_order.try_reserve(cancelled_count)
            .map_err(|_| NvHostSyncpointError::AllocationFailure)?;

        let mut affected_ids = [false; MAX_NVHOST_SYNCPOINTS];
        self.pending.retain(|entry| {
            if entry.submission_id == submission_id {
                affected_ids[entry.fence.id as usize] = true;
                cancelled.push(entry.fence);
                false
            } else {
                true
            }
        });

        for fence in cancelled {
            let index = fence.id as usize;
            let minimum = self.slots[index].min_value;
            let distance = fence.value.wrapping_sub(minimum);
            let has_later_pending = self.pending.iter().any(|entry| {
                entry.fence.id == fence.id
                    && entry.fence.value.wrapping_sub(minimum) > distance
                    && entry.fence.value.wrapping_sub(minimum) < 0x8000_0000
            });
            let has_later_completed = self.completed_out_of_order.iter().any(|other| {
                other.id == fence.id
                    && other.value.wrapping_sub(minimum) > distance
                    && other.value.wrapping_sub(minimum) < 0x8000_0000
            });
            if has_later_pending || has_later_completed {
                self.completed_out_of_order.push(fence);
            }
        }

        for (index, &affected) in affected_ids.iter().enumerate() {
            if affected {
                self.advance_contiguous(index);
                self.recompute_max(index);
            }
        }
        Ok(cancelled_count)
    }

    fn advance_contiguous(&mut self, index: usize) {
        let syncpoint_id = index as u32;
        loop {
            let next = self.slots[index].min_value.wrapping_add(1);
            let Some(position) = self.completed_out_of_order.iter()
                .position(|fence| fence.id == syncpoint_id && fence.value == next)
            else {
                break;
            };
            self.completed_out_of_order.swap_remove(position);
            self.slots[index].min_value = next;
        }
    }

    fn recompute_max(&mut self, index: usize) {
        let syncpoint_id = index as u32;
        let minimum = self.slots[index].min_value;
        let mut latest_value = minimum;
        let mut latest_distance = 0u32;
        for value in self.pending.iter()
            .filter(|entry| entry.fence.id == syncpoint_id)
            .map(|entry| entry.fence.value)
            .chain(self.completed_out_of_order.iter()
                .filter(|fence| fence.id == syncpoint_id)
                .map(|fence| fence.value))
        {
            let distance = value.wrapping_sub(minimum);
            if distance > latest_distance && distance < 0x8000_0000 {
                latest_distance = distance;
                latest_value = value;
            }
        }
        self.slots[index].max_value = latest_value;
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub fn pending_submission_ids(&self) -> Result<Vec<u64>, NvHostSyncpointError> {
        let mut ids = Vec::new();
        ids.try_reserve_exact(self.pending.len())
            .map_err(|_| NvHostSyncpointError::AllocationFailure)?;
        for entry in &self.pending {
            if !ids.contains(&entry.submission_id) {
                ids.push(entry.submission_id);
            }
        }
        Ok(ids)
    }

    pub fn clear(&mut self) {
        self.slots = [SyncpointSlot::default(); MAX_NVHOST_SYNCPOINTS];
        self.pending.clear();
        self.completed_out_of_order.clear();
        self.next_submission_id = 1;
    }
}

pub const fn abi_self_check() -> bool {
    MAX_NVHOST_SYNCPOINTS == 192
        && NVHOST_IOCTL_CTRL_SYNCPT_READ == 0xC008_0014
        && NVHOST_IOCTL_CTRL_SYNCPT_INCR == 0x4004_0015
        && NVHOST_IOCTL_CTRL_SYNCPT_WAIT == 0xC00C_0016
        && NVHOST_IOCTL_CTRL_EVENT_SIGNAL == 0xC004_001C
        && NVHOST_IOCTL_CTRL_EVENT_WAIT == 0xC010_001D
        && NVHOST_IOCTL_CTRL_EVENT_WAIT_ASYNC == 0xC010_001E
        && NVHOST_IOCTL_CTRL_EVENT_REGISTER == 0xC004_001F
        && NVHOST_IOCTL_CTRL_EVENT_UNREGISTER == 0xC004_0020
        && NVHOST_IOCTL_CTRL_EVENT_KILL == 0x4008_0021
        && NVHOST_IOCTL_CTRL_GET_MAX_EVENT_FIFO_CHANNEL == 0xC004_0022
        && MAX_NVHOST_USER_EVENTS == 64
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
    fn cancelling_tail_fence_rewinds_max_to_remaining_pending_value() {
        let mut table = NvHostSyncpointTable::new();
        let first = table.reserve_increment(3, 10).unwrap();
        let second = table.reserve_increment(3, 11).unwrap();
        assert_eq!(first.value, 1);
        assert_eq!(second.value, 2);
        assert_eq!(table.read_max(3), Ok(2));

        assert_eq!(table.cancel_submission(11), 1);
        assert_eq!(table.read_max(3), Ok(1));
        assert_eq!(table.read_min(3), Ok(0));
        assert_eq!(table.complete_submission(10), Ok(vec![first]));
        assert_eq!(table.read_min(3), Ok(1));
        assert_eq!(table.read_max(3), Ok(1));
        assert!(!table.is_reached(NvHostFence { id: 3, value: 2 }).unwrap());
    }

    #[test]
    fn cancelling_middle_fence_preserves_later_pending_threshold() {
        let mut table = NvHostSyncpointTable::new();
        let first = table.reserve_increment(4, 20).unwrap();
        let middle = table.reserve_increment(4, 21).unwrap();
        let last = table.reserve_increment(4, 22).unwrap();
        assert_eq!(table.cancel_submission(21), 1);
        assert_eq!(table.read_max(4), Ok(last.value));
        assert_eq!(table.complete_submission(20), Ok(vec![first]));
        assert_eq!(table.read_min(4), Ok(middle.value));
        assert_eq!(table.read_max(4), Ok(last.value));
        assert_eq!(table.complete_submission(22), Ok(vec![last]));
        assert_eq!(table.read_min(4), Ok(last.value));
    }

    #[test]
    fn cancelling_tail_fence_rewinds_max_to_remaining_pending_value() {
        let mut table = NvHostSyncpointTable::new();
        let first = table.reserve_increment(3, 10).unwrap();
        let second = table.reserve_increment(3, 11).unwrap();
        assert_eq!((first.value, second.value), (1, 2));
        assert_eq!(table.cancel_submission(11), Ok(1));
        assert_eq!(table.read_max(3), Ok(1));
        assert_eq!(table.read_min(3), Ok(0));
        assert_eq!(table.complete_submission(10), Ok(vec![first]));
        assert_eq!((table.read_min(3), table.read_max(3)), (Ok(1), Ok(1)));
        assert!(!table.is_reached(NvHostFence { id: 3, value: 2 }).unwrap());
    }

    #[test]
    fn cancelling_middle_fence_closes_gap_when_earlier_fence_completes() {
        let mut table = NvHostSyncpointTable::new();
        let first = table.reserve_increment(4, 20).unwrap();
        let middle = table.reserve_increment(4, 21).unwrap();
        let last = table.reserve_increment(4, 22).unwrap();
        assert_eq!(table.cancel_submission(21), Ok(1));
        assert_eq!(table.read_max(4), Ok(last.value));
        assert_eq!(table.complete_submission(20), Ok(vec![first]));
        assert_eq!(table.read_min(4), Ok(middle.value));
        assert_eq!(table.read_max(4), Ok(last.value));
        assert_eq!(table.complete_submission(22), Ok(vec![last]));
        assert_eq!((table.read_min(4), table.read_max(4)), (Ok(last.value), Ok(last.value)));
    }

    #[test]
    fn cancelling_gap_preserves_a_later_fence_that_completed_out_of_order() {
        let mut table = NvHostSyncpointTable::new();
        let first = table.reserve_increment(5, 30).unwrap();
        let middle = table.reserve_increment(5, 31).unwrap();
        let last = table.reserve_increment(5, 32).unwrap();

        assert_eq!(table.complete_submission(32), Ok(vec![last]));
        assert_eq!(table.read_min(5), Ok(0));
        assert_eq!(table.complete_submission(30), Ok(vec![first]));
        assert_eq!(table.read_min(5), Ok(first.value));

        // Cancelling the remaining middle gap must advance through the
        // already-completed later fence instead of rewinding max to min.
        assert_eq!(table.cancel_submission(31), Ok(1));
        assert_eq!((table.read_min(5), table.read_max(5)), (Ok(last.value), Ok(last.value)));
        assert!(table.is_reached(last).unwrap());
        assert_eq!(table.pending_count(), 0);
    }

    #[test]
    fn zero_timeout_wait_distinguishes_pending_gpu_work_from_missing_producer() {
        let mut table = NvHostSyncpointTable::new();
        assert_eq!(table.poll_wait_zero_timeout(0, 1), Err(NvHostSyncpointError::Timeout));
        let submission = table.allocate_submission_id().unwrap();
        let fence = table.reserve_increment(0, submission).unwrap();
        assert_eq!(table.poll_wait_zero_timeout(0, fence.value), Err(NvHostSyncpointError::Busy));
        table.complete_submission(submission).unwrap();
        assert_eq!(table.poll_wait_zero_timeout(0, fence.value), Ok(fence.value));
    }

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
