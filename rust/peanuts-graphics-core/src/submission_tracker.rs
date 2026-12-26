//! Thread-safe fence/submission lifecycle state for the Vulkan resource manager.
//!
//! Rust owns serial reservations and completion-watermark decisions. The C++
//! Vulkan layer continues to own Vk handles and the leases retained by each
//! accepted submission; it asks this tracker when those leases may be released.

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};

pub const STATUS_OK: i32 = 0;
pub const STATUS_INVALID_ARGUMENT: i32 = -1;
pub const STATUS_SERIAL_OUT_OF_RANGE: i32 = -2;
pub const STATUS_SERIAL_ALREADY_RESERVED: i32 = -3;
pub const STATUS_RESERVATION_NOT_FOUND: i32 = -4;
pub const STATUS_COMPLETION_FOR_PREPARED: i32 = -5;
pub const STATUS_COMPLETION_OUT_OF_RANGE: i32 = -6;
pub const STATUS_COMPLETION_FOR_UNSUBMITTED: i32 = -7;
pub const STATUS_PREPARED_SUBMISSIONS_REMAIN: i32 = -8;
pub const STATUS_NOT_IDLE: i32 = -9;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SubmissionTrackerStats {
    pub last_submitted_serial: u64,
    pub completed_serial: u64,
    pub outstanding_count: u64,
    pub prepared_count: u64,
    pub completed_out_of_order_count: u64,
}

#[derive(Default)]
struct State {
    last_submitted_serial: u64,
    completed_serial: u64,
    outstanding: BTreeSet<u64>,
    prepared: BTreeSet<u64>,
    completed_out_of_order: BTreeSet<u64>,
}

pub struct SubmissionTracker {
    state: Mutex<State>,
}

impl Default for SubmissionTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl SubmissionTracker {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn advance_watermark(state: &mut State) {
        while state.completed_serial != u64::MAX {
            let next = state.completed_serial + 1;
            if !state.completed_out_of_order.remove(&next) {
                break;
            }
            state.completed_serial = next;
        }
    }

    /// Reserve a serial and retain its host-side resources before queue submit.
    pub fn prepare(&self, serial: u64) -> i32 {
        let mut state = self.lock();
        if serial == 0
            || serial <= state.completed_serial
            || state.completed_out_of_order.contains(&serial)
        {
            return STATUS_SERIAL_OUT_OF_RANGE;
        }
        if state.outstanding.contains(&serial) {
            return STATUS_SERIAL_ALREADY_RESERVED;
        }
        state.outstanding.insert(serial);
        state.prepared.insert(serial);
        STATUS_OK
    }

    /// Mark a prepared reservation as accepted by vkQueueSubmit.
    pub fn commit(&self, serial: u64) -> i32 {
        let mut state = self.lock();
        if !state.prepared.contains(&serial) || !state.outstanding.contains(&serial) {
            return STATUS_RESERVATION_NOT_FOUND;
        }
        state.prepared.remove(&serial);
        state.last_submitted_serial = state.last_submitted_serial.max(serial);
        STATUS_OK
    }

    /// Cancel a prepared submission. If a later serial was already accepted,
    /// retire this cancelled serial as a completed gap so the watermark advances.
    pub fn cancel(&self, serial: u64) -> Result<u64, i32> {
        let mut state = self.lock();
        if !state.prepared.contains(&serial) {
            return Err(STATUS_RESERVATION_NOT_FOUND);
        }
        if serial <= state.last_submitted_serial {
            state.completed_out_of_order.insert(serial);
        }
        state.prepared.remove(&serial);
        state.outstanding.remove(&serial);
        Self::advance_watermark(&mut state);
        Ok(state.completed_serial)
    }

    /// Register a submission whose draw resources were marked after submission.
    /// Repeated marking of an already committed serial is idempotent.
    pub fn mark_used(&self, serial: u64) -> i32 {
        let mut state = self.lock();
        let already_committed =
            serial != 0 && state.outstanding.contains(&serial) && !state.prepared.contains(&serial);
        if serial == 0
            || serial <= state.completed_serial
            || state.prepared.contains(&serial)
            || (serial <= state.last_submitted_serial && !already_committed)
        {
            return STATUS_SERIAL_OUT_OF_RANGE;
        }
        if !already_committed {
            state.outstanding.insert(serial);
        }
        state.last_submitted_serial = state.last_submitted_serial.max(serial);
        STATUS_OK
    }

    /// Record the exact fence completion. A later fence never completes an
    /// earlier submission; only the contiguous watermark advances cache eviction.
    pub fn complete(&self, serial: u64) -> Result<u64, i32> {
        let mut state = self.lock();
        if state.prepared.contains(&serial) {
            return Err(STATUS_COMPLETION_FOR_PREPARED);
        }
        if serial < state.completed_serial || serial > state.last_submitted_serial {
            return Err(STATUS_COMPLETION_OUT_OF_RANGE);
        }
        if serial == state.completed_serial || state.completed_out_of_order.contains(&serial) {
            return Ok(state.completed_serial);
        }
        if !state.outstanding.contains(&serial) {
            return Err(STATUS_COMPLETION_FOR_UNSUBMITTED);
        }
        state.completed_out_of_order.insert(serial);
        state.outstanding.remove(&serial);
        Self::advance_watermark(&mut state);
        Ok(state.completed_serial)
    }

    pub fn has_prepared(&self) -> bool {
        !self.lock().prepared.is_empty()
    }

    pub fn stats(&self) -> SubmissionTrackerStats {
        let state = self.lock();
        SubmissionTrackerStats {
            last_submitted_serial: state.last_submitted_serial,
            completed_serial: state.completed_serial,
            outstanding_count: state.outstanding.len() as u64,
            prepared_count: state.prepared.len() as u64,
            completed_out_of_order_count: state.completed_out_of_order.len() as u64,
        }
    }

    /// vkDeviceWaitIdle is a stronger completion proof than an individual fence.
    /// It is invalid while a host-side prepared reservation has not reached submit.
    pub fn complete_all_after_device_idle(&self) -> Result<u64, i32> {
        let mut state = self.lock();
        if !state.prepared.is_empty() {
            return Err(STATUS_PREPARED_SUBMISSIONS_REMAIN);
        }
        state.outstanding.clear();
        state.completed_out_of_order.clear();
        state.completed_serial = state.last_submitted_serial;
        Ok(state.completed_serial)
    }

    /// Start a fresh manager epoch after device-idle cleanup has released all leases.
    pub fn reset(&self) -> i32 {
        let mut state = self.lock();
        if !state.prepared.is_empty()
            || !state.outstanding.is_empty()
            || !state.completed_out_of_order.is_empty()
        {
            return STATUS_NOT_IDLE;
        }
        *state = State::default();
        STATUS_OK
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SubmissionTrackerStatsFfi {
    pub last_submitted_serial: u64,
    pub completed_serial: u64,
    pub outstanding_count: u64,
    pub prepared_count: u64,
    pub completed_out_of_order_count: u64,
}

#[repr(C)]
pub struct SubmissionTrackerOpaque {
    tracker: SubmissionTracker,
}

#[no_mangle]
pub extern "C" fn peanuts_vulkan_submission_tracker_create() -> *mut SubmissionTrackerOpaque {
    Box::into_raw(Box::new(SubmissionTrackerOpaque {
        tracker: SubmissionTracker::new(),
    }))
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_destroy(
    tracker: *mut SubmissionTrackerOpaque,
) {
    if !tracker.is_null() {
        drop(unsafe { Box::from_raw(tracker) });
    }
}

#[no_mangle]
pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_prepare(
    tracker: *mut SubmissionTrackerOpaque,
    serial: u64,
) -> i32 {
    let Some(tracker) = (unsafe { tracker.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    tracker.tracker.prepare(serial)
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_commit(
    tracker: *mut SubmissionTrackerOpaque,
    serial: u64,
) -> i32 {
    let Some(tracker) = (unsafe { tracker.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    tracker.tracker.commit(serial)
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_cancel(
    tracker: *mut SubmissionTrackerOpaque,
    serial: u64,
    completed_serial: *mut u64,
) -> i32 {
    let Some(tracker) = (unsafe { tracker.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    if completed_serial.is_null() {
        return STATUS_INVALID_ARGUMENT;
    }
    match tracker.tracker.cancel(serial) {
        Ok(value) => {
            unsafe { *completed_serial = value };
            STATUS_OK
        }
        Err(status) => status,
    }
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_mark_used(
    tracker: *mut SubmissionTrackerOpaque,
    serial: u64,
) -> i32 {
    let Some(tracker) = (unsafe { tracker.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    tracker.tracker.mark_used(serial)
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_complete(
    tracker: *mut SubmissionTrackerOpaque,
    serial: u64,
    completed_serial: *mut u64,
) -> i32 {
    let Some(tracker) = (unsafe { tracker.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    if completed_serial.is_null() {
        return STATUS_INVALID_ARGUMENT;
    }
    match tracker.tracker.complete(serial) {
        Ok(value) => {
            unsafe { *completed_serial = value };
            STATUS_OK
        }
        Err(status) => status,
    }
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_has_prepared(
    tracker: *mut SubmissionTrackerOpaque,
) -> u32 {
    let Some(tracker) = (unsafe { tracker.as_ref() }) else {
        return 1;
    };
    if tracker.tracker.has_prepared() { 1 } else { 0 }
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_complete_all_after_device_idle(
    tracker: *mut SubmissionTrackerOpaque,
    completed_serial: *mut u64,
) -> i32 {
    let Some(tracker) = (unsafe { tracker.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    if completed_serial.is_null() {
        return STATUS_INVALID_ARGUMENT;
    }
    match tracker.tracker.complete_all_after_device_idle() {
        Ok(value) => {
            unsafe { *completed_serial = value };
            STATUS_OK
        }
        Err(status) => status,
    }
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_reset(
    tracker: *mut SubmissionTrackerOpaque,
) -> i32 {
    let Some(tracker) = (unsafe { tracker.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    tracker.tracker.reset()
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.

pub unsafe extern "C" fn peanuts_vulkan_submission_tracker_get_stats(
    tracker: *mut SubmissionTrackerOpaque,
    output: *mut SubmissionTrackerStatsFfi,
) -> i32 {
    let Some(tracker) = (unsafe { tracker.as_ref() }) else {
        return STATUS_INVALID_ARGUMENT;
    };
    if output.is_null() {
        return STATUS_INVALID_ARGUMENT;
    }
    let stats = tracker.tracker.stats();
    unsafe {
        core::ptr::write_unaligned(
            output,
            SubmissionTrackerStatsFfi {
                last_submitted_serial: stats.last_submitted_serial,
                completed_serial: stats.completed_serial,
                outstanding_count: stats.outstanding_count,
                prepared_count: stats.prepared_count,
                completed_out_of_order_count: stats.completed_out_of_order_count,
            },
        );
    }
    STATUS_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    fn prepare_and_commit(tracker: &SubmissionTracker, serial: u64) {
        assert_eq!(tracker.prepare(serial), STATUS_OK);
        assert_eq!(tracker.commit(serial), STATUS_OK);
    }

    #[test]
    fn commits_and_completes_a_submission() {
        let tracker = SubmissionTracker::new();
        assert_eq!(tracker.prepare(1), STATUS_OK);
        assert_eq!(tracker.prepare(1), STATUS_SERIAL_ALREADY_RESERVED);
        assert!(tracker.has_prepared());
        assert_eq!(tracker.commit(1), STATUS_OK);
        assert!(!tracker.has_prepared());
        assert_eq!(tracker.complete(1), Ok(1));
        assert_eq!(tracker.stats().last_submitted_serial, 1);
        assert_eq!(tracker.stats().completed_serial, 1);
    }

    #[test]
    fn out_of_order_fences_advance_only_the_contiguous_watermark() {
        let tracker = SubmissionTracker::new();
        prepare_and_commit(&tracker, 1);
        prepare_and_commit(&tracker, 2);
        prepare_and_commit(&tracker, 3);
        assert_eq!(tracker.complete(3), Ok(0));
        assert_eq!(tracker.complete(1), Ok(1));
        assert_eq!(tracker.complete(2), Ok(3));
        assert_eq!(tracker.stats().outstanding_count, 0);
    }

    #[test]
    fn cancelling_a_gap_closes_it_after_a_later_submit_was_accepted() {
        let tracker = SubmissionTracker::new();
        assert_eq!(tracker.prepare(1), STATUS_OK);
        prepare_and_commit(&tracker, 2);
        assert_eq!(tracker.cancel(1), Ok(1));
        assert_eq!(tracker.complete(2), Ok(2));
    }

    #[test]
    fn cancelled_unsubmitted_tail_serial_can_be_reused() {
        let tracker = SubmissionTracker::new();
        assert_eq!(tracker.prepare(7), STATUS_OK);
        assert_eq!(tracker.cancel(7), Ok(0));
        assert_eq!(tracker.prepare(7), STATUS_OK);
        assert_eq!(tracker.commit(7), STATUS_OK);
        assert_eq!(tracker.complete(7), Ok(0));
        assert_eq!(tracker.complete_all_after_device_idle(), Ok(7));
    }

    #[test]
    fn prepared_submissions_cannot_be_completed_or_reset() {
        let tracker = SubmissionTracker::new();
        assert_eq!(tracker.prepare(1), STATUS_OK);
        assert_eq!(tracker.complete(1), Err(STATUS_COMPLETION_FOR_PREPARED));
        assert_eq!(
            tracker.complete_all_after_device_idle(),
            Err(STATUS_PREPARED_SUBMISSIONS_REMAIN)
        );
        assert_eq!(tracker.reset(), STATUS_NOT_IDLE);
        assert_eq!(tracker.cancel(1), Ok(0));
        assert_eq!(tracker.reset(), STATUS_OK);
    }

    #[test]
    fn duplicate_and_unsubmitted_completions_are_rejected_or_idempotent() {
        let tracker = SubmissionTracker::new();
        assert_eq!(tracker.complete(1), Err(STATUS_COMPLETION_OUT_OF_RANGE));
        prepare_and_commit(&tracker, 1);
        assert_eq!(tracker.complete(1), Ok(1));
        assert_eq!(tracker.complete(1), Ok(1));
        assert_eq!(tracker.prepare(1), STATUS_SERIAL_OUT_OF_RANGE);
    }

    #[test]
    fn mark_used_accepts_only_new_or_already_committed_serials() {
        let tracker = SubmissionTracker::new();
        assert_eq!(tracker.mark_used(0), STATUS_SERIAL_OUT_OF_RANGE);
        assert_eq!(tracker.mark_used(2), STATUS_OK);
        assert_eq!(tracker.mark_used(2), STATUS_OK);
        assert_eq!(tracker.mark_used(1), STATUS_SERIAL_OUT_OF_RANGE);
        assert_eq!(tracker.complete(2), Ok(0));
        assert_eq!(tracker.complete_all_after_device_idle(), Ok(2));
    }

    #[test]
    fn device_idle_completes_gaps_and_reset_starts_a_new_epoch() {
        let tracker = SubmissionTracker::new();
        prepare_and_commit(&tracker, 2);
        assert_eq!(tracker.complete_all_after_device_idle(), Ok(2));
        assert_eq!(tracker.reset(), STATUS_OK);
        assert_eq!(tracker.stats(), SubmissionTrackerStats::default());
        prepare_and_commit(&tracker, 1);
        assert_eq!(tracker.complete(1), Ok(1));
    }

    #[test]
    fn concurrent_reservations_and_out_of_order_completions_are_serialized() {
        let tracker = Arc::new(SubmissionTracker::new());
        let mut workers = Vec::new();
        for serial in 1..=8 {
            let tracker = Arc::clone(&tracker);
            workers.push(thread::spawn(move || {
                assert_eq!(tracker.prepare(serial), STATUS_OK);
                assert_eq!(tracker.commit(serial), STATUS_OK);
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(tracker.stats().last_submitted_serial, 8);

        let mut workers = Vec::new();
        for serial in (1..=8).rev() {
            let tracker = Arc::clone(&tracker);
            workers.push(thread::spawn(move || {
                tracker.complete(serial).unwrap();
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(tracker.stats().completed_serial, 8);
        assert_eq!(tracker.stats().outstanding_count, 0);
    }
}
